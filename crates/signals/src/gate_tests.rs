use crate::prelude::*;
use crate::test_support::{apply_book, apply_book_from_levels};
use crate::{SignalGraph, SignalNotification, SignalValue};
use monte_core::{Side, SignalId};
use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};
use proptest::prelude::*;
use serde_json::{Value as Json, json};

const SECOND: u64 = 1_000_000_000;

#[derive(Io)]
struct ProbeIo<'a> {
    input: Input<'a, f64>,
    clock: Option<Input<'a, f64>>,
    calls: Output<'a, f64>,
    seen: Output<'a, f64>,
}

/// Counts its calls and folds every input it sees into one number.
#[derive(Default)]
struct Gated {
    calls: f64,
    seen: f64,
}

impl Gated {
    fn call(&mut self, io: ProbeIo<'_>) {
        self.calls += 1.0;
        self.seen = self.seen / 2.0 + io.input.get().unwrap_or(-1.0);
        io.calls.write(self.calls);
        io.seen.write_noeq(self.seen);
    }
}

#[signal(name = "Gated")]
impl Gated {
    #[on(change, ignore_cleanup, gate = clock)]
    fn sample(&mut self, io: ProbeIo<'_>) {
        self.call(io);
    }
}

/// The same signal, checking its own clock.
#[derive(Default)]
struct Checked(Gated);

#[signal(name = "Checked")]
impl Checked {
    #[on(change, ignore_cleanup)]
    fn sample(&mut self, io: ProbeIo<'_>) {
        if io.clock.is_none_or(|clock| clock.active()) {
            self.0.call(io);
        }
    }
}

/// The same pair, but also called when inputs reset at the end of a packet.
#[derive(Default)]
struct GatedCleanup(Gated);

#[signal(name = "GatedCleanup")]
impl GatedCleanup {
    #[on(startup, change, cleanup, gate = clock)]
    fn sample(&mut self, io: ProbeIo<'_>) {
        self.0.call(io);
    }
}

#[derive(Default)]
struct CheckedCleanup(Gated);

#[signal(name = "CheckedCleanup")]
impl CheckedCleanup {
    #[on(startup, change, cleanup)]
    fn sample(&mut self, io: ProbeIo<'_>) {
        if io.clock.is_none_or(|clock| clock.active()) {
            self.0.call(io);
        }
    }
}

fn graph(configs: Vec<Json>) -> SignalGraph {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Gated>();
    registry.register_signal::<Checked>();
    registry.register_signal::<GatedCleanup>();
    registry.register_signal::<CheckedCleanup>();
    let configs: Vec<SignalConfig> = serde_json::from_value(configs.into()).unwrap();
    SignalGraph::from_configs(&configs, &registry).unwrap()
}

fn midpoint() -> Json {
    json!({"id": "a", "type": "Midpoint", "instrument": "EX.A"})
}

fn formula(id: &str, expression: &str, signals: &[&str]) -> Json {
    json!({"id": id, "type": "Expression", "expression": expression, "signals": signals})
}

fn probe(id: &str, kind: &str, input: &str, clock: &str) -> Json {
    json!({"id": id, "type": kind, "input": input, "clock": clock})
}

fn number(graph: &SignalGraph, id: &str) -> Option<f64> {
    graph.signal_value(&id.into()).and_then(|v| v.as_f64())
}

fn book(graph: &mut SignalGraph, mid: f64) {
    apply_book(graph, "EX.A", mid - 1.0, mid + 1.0);
}

fn trade(graph: &mut SignalGraph, price: f64, quantity: f64) -> Vec<SignalNotification> {
    let mut feed = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut feed);
    let update = TradeUpdate::new(0, Side::Buy, price, quantity);
    graph.on_trade_update(&FeedTradeUpdate::new(&feed, update))
}

#[test]
fn a_tick_opens_the_gate_until_its_cleanup() {
    let mut g = graph(vec![
        midpoint(),
        json!({"id": "clock", "type": "TimeClock", "interval_seconds": 1.0}),
        probe("p", "Gated", "a", "clock"),
    ]);
    book(&mut g, 10.0);
    book(&mut g, 11.0);
    assert_eq!(number(&g, "p.calls"), None);

    // One call, which sees the current input.
    g.on_time_clock(SECOND, &[SECOND]);
    assert_eq!(number(&g, "p.calls"), Some(1.0));
    assert_eq!(number(&g, "p.seen"), Some(11.0));
    // An input that moves before the tick is cleaned up is another sample.
    book(&mut g, 12.0);
    assert_eq!(number(&g, "p.calls"), Some(2.0));

    // Neither turning the clock off nor a later input calls it.
    g.on_after_packet();
    book(&mut g, 13.0);
    g.on_after_packet();
    assert_eq!(number(&g, "p.calls"), Some(2.0));

    g.on_time_clock(2 * SECOND, &[SECOND]);
    assert_eq!(number(&g, "p.calls"), Some(3.0));
}

#[test]
fn a_clock_that_turns_on_partway_through_an_event_gives_one_call_with_both_new_values() {
    let mut g = graph(vec![
        json!({"id": "quantity", "type": "TradeAttrImpulse", "instrument": "EX.A", "attr": "quantity"}),
        json!({"id": "print", "type": "TradeAttrImpulse", "instrument": "EX.A", "attr": "price"}),
        formula("big", "s0 * (s0 > 100)", &["quantity"]),
        probe("p", "Gated", "print", "big"),
    ]);
    trade(&mut g, 10.0, 5.0);
    assert_eq!(number(&g, "p.calls"), None);
    trade(&mut g, 20.0, 300.0);
    assert_eq!(number(&g, "p.calls"), Some(1.0));
    assert_eq!(number(&g, "p.seen"), Some(20.0));
    // Still on, at another value.
    trade(&mut g, 20.0, 400.0);
    assert_eq!(number(&g, "p.calls"), Some(2.0));
    // The price moves in the same event that turns the clock off.
    trade(&mut g, 30.0, 5.0);
    assert_eq!(number(&g, "p.calls"), Some(2.0));
    // The clock also turns off when the trade resets at the end of the packet.
    trade(&mut g, 30.0, 500.0);
    g.on_after_packet();
    assert_eq!(number(&g, "p.calls"), Some(3.0));
    trade(&mut g, 31.0, 5.0);
    assert_eq!(number(&g, "p.calls"), Some(3.0));
}

#[test]
fn constant_missing_and_invalid_clocks() {
    let mut g = graph(vec![
        midpoint(),
        json!({"id": "on", "type": "Constant", "value": 1.0}),
        json!({"id": "negative", "type": "Constant", "value": -1.0}),
        json!({"id": "zero", "type": "Constant", "value": 0.0}),
        json!({"id": "invalid", "type": "Invalid"}),
        probe("p_on", "Gated", "a", "on"),
        probe("p_negative", "Gated", "a", "negative"),
        probe("p_zero", "Gated", "a", "zero"),
        probe("p_invalid", "Gated", "a", "invalid"),
        json!({"id": "p_none", "type": "Gated", "input": "a"}),
    ]);
    let calls = |g: &SignalGraph| {
        ["on", "negative", "none", "zero", "invalid"].map(|id| number(g, &format!("p_{id}.calls")))
    };
    let start = calls(&g);
    assert_eq!(start, [Some(1.0), Some(1.0), None, None, None]);
    book(&mut g, 10.0);
    assert_eq!(calls(&g), [Some(2.0), Some(2.0), Some(1.0), None, None]);
}

#[test]
fn one_clock_gates_readers_in_every_word() {
    let mut configs = vec![
        midpoint(),
        json!({"id": "clock", "type": "TimeClock", "interval_seconds": 1.0}),
    ];
    configs.extend((0..200).map(|i| probe(&format!("p{i:03}"), "Gated", "a", "clock")));
    let mut g = graph(configs);
    let calls = |g: &SignalGraph| {
        (0..200)
            .map(|i| number(g, &format!("p{i:03}.calls")).unwrap_or(0.0))
            .collect::<Vec<_>>()
    };
    book(&mut g, 10.0);
    assert_eq!(calls(&g), [0.0; 200]);
    g.on_time_clock(SECOND, &[SECOND]);
    assert_eq!(calls(&g), [1.0; 200]);
    g.on_after_packet();
    book(&mut g, 11.0);
    assert_eq!(calls(&g), [1.0; 200]);
}

#[test]
fn a_signals_callbacks_share_a_word() {
    // Three callbacks each, so a word boundary would fall inside a signal.
    let mut configs = vec![midpoint()];
    configs.extend((0..100).map(
        |i| json!({"id": format!("stats{i:03}"), "type": "Aggregate", "input_signal": "a", "mode": "count"}),
    ));
    let mut g = graph(configs);
    let mut used = 0;
    for subs in &g.subscriptions {
        let words: Vec<_> = subs.callbacks.iter().map(|&(i, _)| i / 64).collect();
        assert!(words.iter().all(|&word| word == words[0]), "{words:?}");
        used += words.len();
    }
    assert!(used > 192 && used < g.engine.pending.len() * 64);

    book(&mut g, 10.0);
    g.on_before_end_of_packet();
    for i in 0..100 {
        assert_eq!(number(&g, &format!("stats{i:03}")), Some(1.0), "{i}");
    }
}

const CLOCKS: [&str; 8] = [
    "time", "always", "never", "validity", "impulse", "packet", "price", "chained",
];

/// Each probe on every kind of clock, over three kinds of input.
fn every_clock() -> Vec<Json> {
    let mut configs = vec![
        midpoint(),
        json!({"id": "b", "type": "Midpoint", "instrument": "EX.B"}),
        json!({"id": "quantity", "type": "TradeAttrImpulse", "instrument": "EX.A", "attr": "quantity"}),
        json!({"id": "print", "type": "TradeAttrImpulse", "instrument": "EX.A", "attr": "price"}),
        json!({"id": "one", "type": "Constant", "value": 1.0}),
        json!({"id": "off", "type": "Invalid"}),
        // Updates at the end of the packet.
        json!({"id": "mean", "type": "Aggregate", "input_signal": "a", "mode": "mean"}),
        json!({"id": "count", "type": "Aggregate", "input_signal": "a", "mode": "count"}),
        json!({"id": "time", "type": "TimeClock", "interval_seconds": 1.0}),
        json!({"id": "always", "type": "Constant", "value": 1.0}),
        json!({"id": "never", "type": "Constant", "value": 0.0}),
        // Turns on by becoming valid, always at the same value.
        json!({"id": "validity", "type": "Cond", "condition": "quantity",
               "signal_if_true": "one", "signal_if_false": "off"}),
        formula("impulse", "s0", &["quantity"]),
        formula("packet", "mod(s0, 2) == 0", &["count"]),
        // Moves with the input, and is invalid while either book is empty.
        formula("price", "s0 > s1", &["a", "b"]),
        // Turned on by a gated signal, so one event crosses two gates.
        json!({"id": "length", "type": "Constant", "value": 3.0}),
        json!({"id": "ema", "type": "EMA", "input": "a", "clock": "time", "length": "length"}),
        formula("chained", "s0 > 11", &["ema"]),
    ];
    for clock in CLOCKS {
        for (name, input) in [
            ("a", "a"),
            ("qty", "quantity"),
            ("mean", "mean"),
            ("self", clock),
        ] {
            for kind in ["Gated", "Checked", "GatedCleanup", "CheckedCleanup"] {
                configs.push(probe(&format!("{kind}_{clock}_{name}"), kind, input, clock));
            }
        }
    }
    configs
}

#[derive(Clone, Debug)]
enum Update {
    Book(&'static str, Option<f64>),
    Trade(f64),
}

/// One packet's updates, or a tick of the one-second clock.
#[derive(Clone, Debug)]
enum Step {
    Packet(Vec<Update>),
    Tick,
}

fn step() -> impl Strategy<Value = Step> {
    let mid = || prop_oneof![1 => Just(None), 6 => (8u8..14).prop_map(|mid| Some(f64::from(mid)))];
    let update = prop_oneof![
        3 => mid().prop_map(|mid| Update::Book("EX.A", mid)),
        2 => mid().prop_map(|mid| Update::Book("EX.B", mid)),
        2 => (0u8..4).prop_map(|quantity| Update::Trade(f64::from(quantity))),
    ];
    prop_oneof![
        4 => prop::collection::vec(update, 1..4).prop_map(Step::Packet),
        1 => Just(Step::Tick),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// A gate changes nothing a caller can see: the same calls, inputs and values.
    #[test]
    fn a_gate_matches_a_signal_that_checks_its_own_clock(steps in prop::collection::vec(step(), 1..40)) {
        let mut g = graph(every_clock());
        let check = |g: &SignalGraph, notes: &[SignalNotification]| {
            for clock in CLOCKS {
                for input in ["a", "qty", "mean", "self"] {
                    for suffix in ["", "Cleanup"] {
                        for output in ["calls", "seen"] {
                            let id = |kind| format!("{kind}{suffix}_{clock}_{input}.{output}").into();
                            let (gated, checked) = (id("Gated"), id("Checked"));
                            let value = |id| g.signal_value(id).map(|v: SignalValue| v.as_f64());
                            prop_assert_eq!(value(&gated), value(&checked), "{}", gated);
                            let told = |id: &SignalId| notes.iter().filter(|n| n.id == *id).count();
                            prop_assert_eq!(told(&gated), told(&checked), "{}", gated);
                        }
                    }
                }
            }
            Ok(())
        };
        check(&g, &[])?;
        for (i, step) in steps.iter().enumerate() {
            let now = (i as u64 + 1) * SECOND / 2;
            let notes = match step {
                Step::Packet(_) => g.set_now_ns(now),
                Step::Tick => g.on_time_clock(now, &[SECOND]),
            };
            check(&g, &notes)?;
            if let Step::Packet(updates) = step {
                for update in updates {
                    let notes = match *update {
                        Update::Book(id, Some(mid)) => apply_book(&mut g, id, mid - 1.0, mid + 1.0),
                        Update::Book(id, None) => apply_book_from_levels(&mut g, id, vec![], vec![]),
                        Update::Trade(quantity) => trade(&mut g, 10.0, quantity),
                    };
                    check(&g, &notes)?;
                }
            }
            let notes = g.on_before_end_of_packet();
            check(&g, &notes)?;
            let notes = g.on_after_packet();
            check(&g, &notes)?;
        }
    }
}

#[cfg(feature = "profiling")]
#[test]
fn profiles_do_not_count_the_gate_as_a_call_of_its_clock() {
    let mut graph = graph(vec![
        midpoint(),
        json!({"id": "clock", "type": "TimeClock", "interval_seconds": 1.0}),
        probe("probe", "Gated", "a", "clock"),
    ]);
    graph.set_profiling_enabled(true);
    let _ = graph.on_time_clock(SECOND, &[SECOND]);
    let updates = |id: &str| {
        graph.profile().signals[&SignalId::from(id)]
            .signal_updates
            .count
    };
    assert_eq!((updates("clock"), updates("probe")), (0, 1));
}
