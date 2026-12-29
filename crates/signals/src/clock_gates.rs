use crate::prelude::*;
use crate::test_support::{apply_book, apply_book_from_levels, signal_config};
use crate::{SignalGraph, SignalNotification};
use monte_core::{Side, SignalId};
use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};
use proptest::prelude::*;
use serde_json::{Value, json};

const SECOND: u64 = 1_000_000_000;

fn config(id: &str, signal_type: &str, params: Value) -> SignalConfig {
    let Value::Object(params) = params else {
        panic!("params must be an object")
    };
    let params = params
        .iter()
        .map(|(key, value)| (key.as_str(), value.clone()));
    signal_config(id, signal_type, params.collect())
}

/// Every clocked signal on every kind of clock, over three kinds of input.
fn configs() -> Vec<SignalConfig> {
    let expression = |id: &str, expression: &str, signals: &[&str]| {
        config(
            id,
            "Expression",
            json!({"expression": expression, "signals": signals}),
        )
    };
    let mut configs = vec![
        config("a", "Midpoint", json!({"instrument": "EX.A"})),
        config("b", "Midpoint", json!({"instrument": "EX.B"})),
        config("qty", "Trade", json!({"instrument": "EX.A"})),
        config("one", "Constant", json!({"value": 1.0})),
        config("length", "Constant", json!({"value": 3.0})),
        config("off", "Invalid", json!({})),
        // These two update in the end-of-packet step, `mean` always first.
        config("mean", "RunningStats", json!({"input_signal": "a"})),
        config(
            "packets",
            "RunningStats",
            json!({"input_signal": "mean.mean"}),
        ),
        config("clock_time", "TimeClock", json!({"interval_seconds": 1.0})),
        config("clock_always", "Constant", json!({"value": 1.0})),
        config("clock_never", "Constant", json!({"value": 0.0})),
        // Turns on by becoming valid, always at the same value.
        config(
            "clock_validity",
            "Cond",
            json!({"condition": "qty.quantity", "signal_if_true": "one", "signal_if_false": "off"}),
        ),
        config("clock_impulse_node", "Trade", json!({"instrument": "EX.A"})),
        expression("clock_packet", "mod(s0, 2) == 0", &["packets.count"]),
        // Moves with the input, and is invalid while either book is empty.
        expression("clock_price", "s0 > s1", &["a", "b"]),
        // Turned on by a clocked signal, so one propagation crosses two clocks.
        expression("clock_chained", "s0 > 11", &["ema_clock_time_a"]),
    ];
    let tree = json!([{
        "split_indices": [0, 0, 0],
        "split_conditions": [11.0, 1.0, 2.0],
        "left_children": [1, -1, -1],
        "right_children": [2, -1, -1],
        "default_left": [true, false, false],
    }]);
    for clock in [
        "clock_time",
        "clock_always",
        "clock_never",
        "clock_validity",
        "clock_impulse_node.quantity",
        "clock_packet",
        "clock_price",
        "clock_chained",
    ] {
        for input in ["a", "qty.quantity", "mean.mean"] {
            let mut add = |name: &str, signal_type: &str, params: Value| {
                configs.push(config(
                    &format!("{name}_{clock}_{input}"),
                    signal_type,
                    params,
                ));
            };
            add(
                "ema",
                "EMA",
                json!({"input": input, "clock": clock, "length": "length"}),
            );
            // A length that changes, which reaches the signal like any input.
            add(
                "ema_b",
                "EMA",
                json!({"input": input, "clock": clock, "length": "b"}),
            );
            add(
                "wema",
                "WeightedEMA",
                json!({"input": input, "weight": "b", "clock": clock, "length": "length"}),
            );
            add(
                "window",
                "RollingWindow",
                json!({"input": input, "clock": clock, "window": 4}),
            );
            let window = format!("window_{clock}_{input}");
            for (name, min_periods) in [("early", 2), ("full", 4)] {
                let settings = json!({"window": window, "min_periods": min_periods});
                add(&format!("med_{name}"), "WindowMedian", settings.clone());
                add(&format!("rank_{name}"), "WindowRank", settings);
            }
            add(
                "moments",
                "EWMoments",
                json!({
                    "x": input, "y": "b", "clock": clock, "half_life_s": 2.0,
                }),
            );
            let moments = format!("moments_{clock}_{input}");
            add(
                "cov",
                "EWCov",
                json!({"moments": moments, "min_samples": 2}),
            );
            add(
                "res",
                "EWResidual",
                json!({"moments": moments, "min_samples": 3}),
            );
            add(
                "tree",
                "TreeEnsemble",
                json!({"signals": [input], "trees": tree.clone(), "clock": clock}),
            );
            // Clocked signals that must still run while the clock is idle.
            add(
                "band",
                "BollingerBands",
                json!({
                    "input": input, "clock": clock, "length": "length",
                    "num_std": "b",
                }),
            );
            add(
                "sum",
                "RunningStats",
                json!({"input_signal": input, "sample_signal": clock}),
            );
        }
        // The clock itself as the input.
        configs.push(config(
            &format!("self_{clock}"),
            "EMA",
            json!({"input": clock, "clock": clock, "length": "length"}),
        ));
    }
    configs.push(config(
        "tree_unclocked",
        "TreeEnsemble",
        json!({"signals": ["qty.quantity"], "trees": tree}),
    ));
    configs
}

#[derive(Clone, Debug)]
enum Update {
    Book(&'static str, Option<f64>),
    Trade(f64),
}

/// One packet's updates, or a tick of the one-second clock.
#[derive(Clone, Debug)]
enum Event {
    Packet(Vec<Update>),
    Tick,
}

fn event() -> impl Strategy<Value = Event> {
    let mid = || prop_oneof![1 => Just(None), 6 => (8u8..14).prop_map(|mid| Some(f64::from(mid)))];
    let update = prop_oneof![
        3 => mid().prop_map(|mid| Update::Book("EX.A", mid)),
        2 => mid().prop_map(|mid| Update::Book("EX.B", mid)),
        2 => (1u8..4).prop_map(|quantity| Update::Trade(f64::from(quantity))),
    ];
    prop_oneof![
        4 => prop::collection::vec(update, 1..4).prop_map(Event::Packet),
        1 => Just(Event::Tick),
    ]
}

/// Apply one event as the engine does. Returns each step's notifications.
fn apply(graph: &mut SignalGraph, now_ns: u64, event: &Event) -> Vec<Vec<SignalNotification>> {
    match event {
        Event::Packet(updates) => {
            let mut steps = vec![graph.set_now_ns(now_ns)];
            for update in updates {
                steps.push(match *update {
                    Update::Book(instrument, Some(mid)) => {
                        apply_book(graph, instrument, mid - 1.0, mid + 1.0)
                    }
                    Update::Book(instrument, None) => {
                        apply_book_from_levels(graph, instrument, vec![], vec![])
                    }
                    Update::Trade(quantity) => {
                        let mut feed = Feed::new("EX.A");
                        graph.apply_feed_subscriptions(&mut feed);
                        let trade = TradeUpdate::new(now_ns, Side::Buy, 10.0, quantity);
                        graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade))
                    }
                });
            }
            steps.push(graph.on_before_end_of_packet());
            steps.push(graph.on_after_packet());
            steps
        }
        Event::Tick => vec![
            graph.on_time_clock(now_ns, &[SECOND]),
            graph.on_before_end_of_packet(),
            graph.on_after_packet(),
        ],
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Skipping signals whose clock is idle changes nothing a caller can see:
    /// the same notifications in the same order, and the same values.
    #[test]
    fn matches_waking_every_dependent(events in prop::collection::vec(event(), 1..40)) {
        let configs = configs();
        let registry = SignalRegistry::with_builtins();
        let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
        let mut reference = SignalGraph::build_graph::<false>(&configs, &registry).unwrap();

        for (i, event) in events.iter().enumerate() {
            let now_ns = (i as u64 + 1) * SECOND / 2;
            prop_assert_eq!(
                apply(&mut graph, now_ns, event),
                apply(&mut reference, now_ns, event),
                "event {}", i
            );
            for (index, id) in reference.engine.outputs.iter().enumerate() {
                if graph.signal_value_type_by_index(index).is_none() {
                    prop_assert_eq!(graph.is_valid(id), reference.is_valid(id), "{} after event {}", id, i);
                    continue;
                }
                prop_assert_eq!(
                    graph.signal_by_index(index),
                    reference.signal_by_index(index),
                    "{} after event {}", id, i
                );
            }
        }
    }
}

/// Counts how often the graph wakes it.
#[derive(Default)]
struct Probe {
    calls: u32,
}

#[derive(Io)]
struct ProbeIo<'a> {
    input: Input<'a, f64>,
    clock: Input<'a, f64>,
    calls: Output<'a, f64>,
}

#[signal(name = "Probe")]
impl Probe {
    #[on(startup)]
    fn start(&mut self, io: ProbeIo<'_>) {
        io.calls.write(0.0);
    }
    #[on(change, while_active(clock))]
    fn tick(&mut self, io: ProbeIo<'_>) {
        assert!(io.clock.active());
        assert!(io.input.is_valid());
        self.calls += 1;
        io.calls.write(self.calls.into());
    }
}

fn probe_registry() -> SignalRegistry {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Probe>();
    registry
}

#[test]
fn an_already_woken_reader_sees_the_clock_fall() {
    #[derive(Default)]
    struct Observe;
    #[signal(name = "Observe")]
    impl Observe {
        #[on(change, while_active(clock))]
        fn see(&mut self, io: ProbeIo<'_>) {
            io.calls.write(if io.clock.active() { 1.0 } else { 0.0 });
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Observe>();
    let configs = [
        config("mid", "Midpoint", json!({"instrument":"EX.A"})),
        config(
            "clock",
            "Expression",
            json!({"signals":["mid"], "expression":"2 - s0"}),
        ),
        config("seen", "Observe", json!({"input":"mid", "clock":"clock"})),
    ];
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    apply_book(&mut graph, "EX.A", 0.5, 1.5);
    assert_eq!(graph.signal_value(&"seen".into()), Some(1.0.into()));
    // The midpoint wakes both readers while the old clock is still active.
    apply_book(&mut graph, "EX.A", 1.5, 2.5);
    assert_eq!(graph.signal_value(&"seen".into()), Some(0.0.into()));
}

#[test]
fn rejects_a_gating_clock_that_is_not_a_dependency() {
    #[derive(Default)]
    struct Broken;
    #[signal(name = "Broken")]
    impl Broken {
        #[on(change, while_active(missing))]
        fn tick(&mut self, io: ProbeIo<'_>) {
            io.calls.write(0.0);
        }
    }
    let mut registry = probe_registry();
    registry.register_signal::<Broken>();
    let config = config("broken", "Broken", json!({"input": "a", "clock": "clock"}));
    let error = SignalGraph::from_configs(&[config], &registry).unwrap_err();
    assert_eq!(
        error.to_string(),
        "signal broken invalid field missing: gating clock must be a numeric input"
    );
}

#[test]
fn wakes_a_gated_signal_only_while_its_clock_is_active() {
    let configs = [
        config("a", "Midpoint", json!({"instrument": "EX.A"})),
        config("clock", "TimeClock", json!({"interval_seconds": 1.0})),
        config("probe", "Probe", json!({"input": "a", "clock": "clock"})),
    ];
    let mut graph = SignalGraph::from_configs(&configs, &probe_registry()).unwrap();
    let calls = |graph: &SignalGraph| graph.signal_value(&SignalId::from("probe"));

    apply_book(&mut graph, "EX.A", 9.0, 11.0);
    apply_book(&mut graph, "EX.A", 10.0, 12.0);
    assert_eq!(calls(&graph), Some(SignalValue::Number(0.0)));

    graph.on_time_clock(SECOND, &[SECOND]);
    assert_eq!(calls(&graph), Some(SignalValue::Number(1.0)));
    // An input that moves before the tick is cleaned up still wakes it.
    apply_book(&mut graph, "EX.A", 11.0, 13.0);
    assert_eq!(calls(&graph), Some(SignalValue::Number(2.0)));

    // Turning the clock off does not.
    graph.on_after_packet();
    apply_book(&mut graph, "EX.A", 12.0, 14.0);
    assert_eq!(calls(&graph), Some(SignalValue::Number(2.0)));
}
