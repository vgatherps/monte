#![forbid(unsafe_code)]

use monte_core::{Side, SignalId};
use monte_feed::{Feed, FeedBookLevel, TradeUpdate};
use monte_signals::{SignalGraph, prelude::*};
use serde_json::json;

struct Pulse { instrument: InstrumentId }

#[derive(Io)]
struct PulseIo<'a> {
    value: Output<'a, f64>,
}

#[signal(name = "Pulse")]
impl Pulse {
    #[init]
    fn init(config: &SignalConfig) -> Result<Self, BuildError> {
        Ok(Self {
            instrument: required_string_param(config, "instrument")?.into(),
        })
    }

    #[on(book(instrument))]
    fn spread(&mut self, io: PulseIo<'_>, event: &FeedBookUpdate<'_>) {
        match (event.feed.best_bid(), event.feed.best_ask()) {
            (Some(bid), Some(ask)) if bid.price > 0.0 && ask.price >= bid.price => {
                io.value.set((ask.price - bid.price) / (0.5 * (bid.price + ask.price)) * 10_000.0);
            }
            _ => io.value.invalidate(),
        }
    }

    #[on(trade(instrument))]
    fn fire(&mut self, io: PulseIo<'_>, event: &FeedTradeUpdate<'_>) {
        io.value.emit(event.update.size);
    }

    #[on(startup, after_packet)]
    fn reset(&mut self, io: PulseIo<'_>) {
        io.value.set(0.0);
    }
}

#[derive(Default)]
struct Total;

#[derive(Io)]
struct TotalIo<'a> {
    #[cfg(any())]
    optional_feature: Input<'a, DisabledType>,
    extra: Option<Input<'a, f64>>,
    terms: Inputs<'a, f64>,
    sum: Output<'a, f64>,
}

#[signal(name = "Total")]
impl Total {
    #[on(change, cleanup)]
    fn total(&mut self, io: TotalIo<'_>) {
        let extra = io.extra.and_then(Input::get).unwrap_or(0.0);
        let total = io.terms.iter().try_fold(extra, |sum, n| Some(sum + n?));
        io.sum.set_or_invalidate(total);
    }

    #[on(after_packet)]
    fn finish(&mut self, io: TotalIo<'_>) {
        io.sum.set(-1.0);
    }
}

#[test]
fn packet_changes_cross_both_signal_interfaces() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Pulse>();
    registry.register_signal::<Total>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"pulse", "type":"Pulse", "instrument":"EX.A"},
        {"id":"double", "type":"LinearCombination", "weights":[2.0], "signals":["pulse"]},
        {"id":"sum", "type":"Total", "extra":"double", "terms":["pulse", "pulse"]},
        {"id":"bare", "type":"Total", "terms":["double"]},
        {"id":"previous", "type":"PreviousPacket", "input_signal":"pulse"},
        {"id":"last", "type":"Expression", "expression":"2*s0", "signals":["previous"]}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99.0, 1.0)],
        vec![FeedBookLevel::aggregate(101.0, 1.0)],
    );
    graph.apply_feed_subscriptions(&mut feed);
    let value = |graph: &SignalGraph, name: &str| {
        let snapshot = graph.signal_snapshot(&SignalId::from(name)).unwrap();
        assert!(snapshot.is_valid);
        snapshot.value.as_f64().unwrap()
    };
    assert_eq!(value(&graph, "bare"), 0.0);
    graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
    assert_eq!(value(&graph, "sum"), 800.0);
    for time in [2, 3] {
        let trade = TradeUpdate::new(time, Side::Buy, 101.0, 3.0);
        let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        assert_eq!(notes[0].id, SignalId::from("pulse"));
        assert!(notes[0].update.value_dirty);
        assert_eq!(value(&graph, "sum"), 12.0);
    }
    graph.on_after_packet();
    assert_eq!(value(&graph, "last"), 6.0);
    assert_eq!(value(&graph, "sum"), 0.0);
    assert!(graph.on_after_packet().is_empty());
    assert_eq!(value(&graph, "sum"), 0.0);
}

struct Pair { instrument: InstrumentId }

#[derive(Io)]
struct PairIo<'a> {
    first: Output<'a, f64>,
    second: Output<'a, f64>,
}

#[signal(name = "Pair")]
impl Pair {
    #[init]
    fn init(_: &SignalConfig) -> Result<Self, BuildError> {
        Ok(Self { instrument: "EX.A".into() })
    }

    #[on(startup)]
    fn start(&mut self, io: PairIo<'_>) { io.second.set(0.0); }

    #[on(trade(instrument))]
    fn trade(&mut self, io: PairIo<'_>, _: &FeedTradeUpdate<'_>) {
        if io.second.is_used() { io.second.set(0.0); }
    }

    #[on(after_packet)]
    fn reset(&mut self, io: PairIo<'_>) {
        io.first.invalidate();
        io.first.set(0.0);
        io.second.emit(0.0);
        io.second.set(0.0);
    }
}

#[test]
fn cleanup_runs_even_when_the_handler_skips_every_write() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Pair>();
    registry.register_signal::<Pulse>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"a", "type":"Pair", "output":"first"},
        {"id":"b", "type":"Pulse", "instrument":"EX.A"},
        {"id":"c", "type":"Pair", "output":"second"}
    ]))
    .unwrap();
    for n in [3, 2] {
        let mut graph = SignalGraph::from_configs(&configs[..n], &registry).unwrap();
        let mut feed = Feed::new("EX.A");
        graph.apply_feed_subscriptions(&mut feed);
        for ts in [1, 2] {
            let trade = TradeUpdate::new(ts, Side::Buy, 101., 2.);
            graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
            let notes = graph.on_after_packet();
            let mut ids = notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>();
            ids.sort_unstable();
            let expected = if ts == 1 { &["a", "b", "c"][..n] } else { &["b", "c"][..n - 1] };
            assert_eq!(ids, expected);
            assert!(graph.on_after_packet().is_empty());
        }
    }
}

#[test]
fn only_the_final_write_changes_the_snapshot() {
    #[derive(Default)]
    struct Writes;

    #[derive(Io)]
    struct WritesIo<'a> {
        initial: Output<'a, f64>,
        number: Output<'a, f64>,
        value: Output<'a, SignalValue>,
    }

    #[signal(name = "Writes")]
    impl Writes {
        #[on(before_end_of_packet)]
        fn write(&mut self, io: WritesIo<'_>) {
            io.initial.set(9.0);
            io.initial.invalidate();
            io.number.set(7.0);
            io.number.set(1.0);
            io.value.set(42.0.into());
            io.value.emit(SignalValue::Number(f64::INFINITY));
        }
    }

    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Writes>();
    let configs: Vec<_> = ["initial", "number", "value"].map(|key| serde_json::from_value(
        json!({"type":"Writes", "id":key, "output":key})
    ).unwrap()).into();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let notes = graph.on_before_end_of_packet();
    assert_eq!(notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["number"]);
    assert!(graph.on_before_end_of_packet().is_empty());
    for id in ["initial", "value"] {
        let snapshot = graph.signal_snapshot(&id.into()).unwrap();
        assert!(!snapshot.is_valid);
        assert_eq!(snapshot.value, SignalValue::Number(0.0));
    }
}
