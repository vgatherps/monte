#![forbid(unsafe_code)]

use monte_core::{Side, SignalId};
use monte_feed::{Feed, FeedBookLevel, TradeUpdate};
use monte_signals::{SignalGraph, prelude::*};
use monte_signals::prelude::Inputs as Terms;
use serde_json::json;

#[signal]
struct Pulse {
    #[output(initial = 0.0)]
    value: Output<f64>,
    instrument: InstrumentId,
}

#[signal(name = "Pulse")]
impl Pulse {
    #[init]
    fn init(config: &SignalConfig) -> Result<PulseFields, BuildError> {
        Ok(PulseFields {
            instrument: required_string_param(config, "instrument")?.into(),
        })
    }

    #[on(book(instrument))]
    fn spread(&mut self, event: &FeedBookUpdate<'_>) {
        match (event.feed.best_bid(), event.feed.best_ask()) {
            (Some(bid), Some(ask)) if bid.price > 0.0 && ask.price >= bid.price => {
                self.value.set((ask.price - bid.price) / (0.5 * (bid.price + ask.price)) * 10_000.0);
            }
            _ => self.value.invalidate(),
        }
    }

    #[on(trade(instrument))]
    fn fire(&mut self, event: &FeedTradeUpdate<'_>) {
        self.value.emit(event.update.size);
    }

    #[on(after_packet(updated))]
    fn reset(&mut self) {
        self.value.set(0.0);
    }
}

#[signal]
struct Total {
    #[cfg(any())]
    #[input]
    optional_feature: Input<DisabledType>,
    #[input(optional)]
    extra: Input<f64>,
    #[input]
    terms: Inputs<f64>,
    #[output]
    sum: Output<f64>,
}

#[signal(name = "Total")]
impl Total {
    #[on(change, cleanup)]
    fn total(&mut self) {
        let extra = self.extra.get().unwrap_or(0.0);
        let total = self.terms.iter().try_fold(extra, |sum, n| Some(sum + n?));
        self.sum.set_or_invalidate(total);
    }

    #[on(after_packet)]
    fn finish(&mut self) {
        self.sum.set(-1.0);
    }
}

#[test]
fn outputs_publish_when_feed_subscriptions_come_from_another_graph() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"a_touch", "type":"Quotes", "output":"touch"},
        {"id":"mid", "type":"Quotes", "output":"mid"},
        {"id":"double", "type":"LinearCombination", "signals":["mid"], "weights":[2.0]}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert!(graph.is_valid(&"double".into()));
    assert!(!graph.is_valid(&"a_touch".into()));

    // The foreign graph subscribes only to the non-lead output.
    let foreign = SignalGraph::from_configs(&configs[1..], &registry).unwrap();
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99.0, 1.0)],
        vec![FeedBookLevel::aggregate(101.0, 1.0)],
    );
    graph.apply_feed_subscriptions(&mut feed);
    let ids = [SignalId::from("a_touch"), SignalId::from("mid")];
    assert_eq!(feed.subscriptions().book_update_subscribers(), ids);
    assert_eq!(feed.subscriptions().trade_update_subscribers(), ids);
    foreign.apply_feed_subscriptions(&mut feed);
    let notes = graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
    let mut ids = notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, ["a_touch", "double", "mid"]);
    assert_eq!(graph.signal_value(&"double".into()), Some(200.0.into()));
    assert!(graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 2)).is_empty());

    // The same handler emits on every trade, including equal ones.
    for extra in [false, true] {
        if extra {
            feed.subscriptions_mut().subscribe_trade_updates("a_touch");
        }
        let trade = TradeUpdate::new(3, Side::Buy, 101., 1.);
        let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        assert_eq!(notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["a_touch"]);
    }
}

#[test]
fn foreign_feed_runs_each_signal_in_subscription_order() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Pulse>();
    registry.register_signal::<Quotes>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"a", "type":"Quotes", "output":"touch"},
        {"id":"m", "type":"Quotes", "output":"mid"},
        {"id":"z", "type":"Pulse", "instrument":"EX.A"}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99.0, 1.0)],
        vec![FeedBookLevel::aggregate(101.0, 1.0)],
    );
    for id in ["z", "m", "a"] { feed.subscriptions_mut().subscribe_trade_updates(id); }
    let trade = TradeUpdate::new(1, Side::Buy, 101., 1.);
    let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
    assert_eq!(notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["z", "a"]);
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
        {"id":"bare", "type":"Total", "terms":["double"]}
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
    assert_eq!(value(&graph, "sum"), 0.0);
    graph.on_after_packet();
    assert_eq!(value(&graph, "sum"), -1.0);
}

#[signal]
struct Pair {
    instrument: InstrumentId,
    #[output]
    first: Output<f64>,
    #[output(initial = 0.0)]
    second: Output<f64>,
}

#[signal(name = "Pair")]
impl Pair {
    #[init]
    fn init(_: &SignalConfig) -> Result<PairFields, BuildError> {
        Ok(PairFields { instrument: "EX.A".into() })
    }

    #[on(trade(instrument))]
    fn trade(&mut self, _: &FeedTradeUpdate<'_>) {
        self.second.set(0.0);
    }

    #[on(after_packet(updated))]
    fn reset(&mut self) {
        self.first.invalidate();
        self.first.set(0.0);
        self.second.emit(0.0);
        self.second.set(0.0);
    }
}

#[test]
fn cleanup_follows_writes_and_notifies_all_outputs() {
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
            assert_eq!(ids, ["a", "b", "c"][..n]);
            assert!(graph.on_after_packet().is_empty());
        }
    }
}

#[derive(PartialEq)]
struct Touch(f64, f64);
impl CustomValue for Touch {}

#[derive(PartialEq)]
struct Print(f64);
impl CustomValue for Print {}

#[signal]
struct Quotes {
    instrument: InstrumentId,
    #[output(initial = 0.0)]
    mid: Output<f64>,
    #[output]
    touch: Output<Touch>,
    #[output]
    price: Output<Print>,
}

#[signal(name = "Quotes")]
impl Quotes {
    #[init]
    fn init(_: &SignalConfig) -> Result<QuotesFields, BuildError> {
        Ok(QuotesFields { instrument: "EX.A".into() })
    }

    #[on(book(instrument))]
    fn book(&mut self, e: &FeedBookUpdate<'_>) {
        let touch = e.feed.best_bid().zip(e.feed.best_ask()).map(|(b, a)| Touch(b.price, a.price));
        self.mid.set_or_invalidate(touch.as_ref().map(|t| (t.0 + t.1) / 2.0));
        self.touch.set_or_invalidate(touch);
    }

    #[on(trade(instrument))]
    fn trade(&mut self, e: &FeedTradeUpdate<'_>) {
        self.price.set(Print(e.update.price));
        self.touch.emit(Touch(e.feed.best_bid().unwrap().price, e.feed.best_ask().unwrap().price));
    }
}

#[signal]
struct Spread {
    #[input]
    touch: Input<Touch>,
    #[input]
    others: Terms<Touch>,
    #[input]
    mid: Input<f64>,
    #[output]
    spread: Output<f64>,
}

#[signal(name = "Spread")]
impl Spread {
    #[on(change, cleanup)]
    fn read(&mut self) {
        let touch = self.touch.get();
        assert!(self.others.get(0) == touch);
        assert!(self.others.get(1).is_none());
        let mut others = self.others.iter();
        assert!(others.next().unwrap() == touch);
        assert!(others.next().is_none());
        match touch {
            Some(Touch(bid, ask)) => {
                assert_eq!(self.mid.get(), Some((bid + ask) / 2.0));
                self.spread.emit(ask - bid);
            }
            None => self.spread.invalidate(),
        }
    }
}

#[test]
fn custom_values_flow_between_signals() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    registry.register_signal::<Spread>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"mid", "type":"Quotes", "output":"mid"},
        {"id":"touch", "type":"Quotes", "output":"touch"},
        {"id":"spread", "type":"Spread", "touch":"touch", "others":["touch"], "mid":"mid"}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99.0, 1.0)],
        vec![FeedBookLevel::aggregate(101.0, 1.0)],
    );
    graph.apply_feed_subscriptions(&mut feed);
    let touch = SignalId::from("touch");
    assert!(!graph.is_valid(&touch));
    let notes = graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
    assert_eq!(notes.iter().filter(|n| n.id.as_str() == "spread").count(), 1);
    assert_eq!(graph.signal_value(&"mid".into()), Some(SignalValue::Number(100.0)));
    assert_eq!(graph.signal_value(&"spread".into()), Some(SignalValue::Number(2.0)));
    let snapshot = graph.signal_snapshot(&touch).unwrap();
    assert!(snapshot.is_valid);
    assert_eq!(snapshot.value, SignalValue::Text(std::any::type_name::<Touch>().into()));
    assert!(graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 2)).is_empty());
    let trade = TradeUpdate::new(3, Side::Buy, 101.0, 1.0);
    let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
    assert_eq!(notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["touch", "spread"]);
    let mut empty = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut empty);
    graph.on_book_update(&FeedBookUpdate::synthetic(&empty, 4));
    assert!(!graph.is_valid(&touch));
    assert!(!graph.is_valid(&"spread".into()));
    graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 5));
    assert!(graph.is_valid(&"spread".into()));
}

#[test]
fn value_types_are_checked_when_the_graph_is_built() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    registry.register_signal::<Spread>();
    registry.register_signal::<Total>();
    let build = |source, reader| {
        let configs: Vec<SignalConfig> = serde_json::from_value(json!([source, reader])).unwrap();
        SignalGraph::from_configs(&configs, &registry)
    };
    let quote = |output: &str| json!({"type":"Quotes", "id":"src", "output":output});
    let spread = json!({"type":"Spread", "id":"dst", "touch":"src", "others":[], "mid":"src"});
    let total = json!({"type":"Total", "id":"dst", "terms":["src"]});
    let old = json!({"type":"LinearCombination", "id":"dst", "signals":["src"], "weights":[1]});
    let touch = std::any::type_name::<Touch>();
    let price = std::any::type_name::<Print>();
    let number = "a number or text";
    for (output, reader, key, expected, actual) in [
        ("touch", total.clone(), "terms", number, touch),
        ("mid", spread.clone(), "touch", touch, number),
        ("price", spread, "touch", touch, price),
        ("touch", old, "src", number, touch),
    ] {
        let err = build(quote(output), reader).unwrap_err();
        assert_eq!(err.to_string(), format!(
            "signal dst invalid field {key}: needs {expected}, but src outputs {actual}"
        ));
    }
    let text = json!({"type":"AggressorTradeImpulse", "id":"src", "instrument":"EX.A", "attr":"aggressor_key"});
    build(text, total).unwrap();

    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        quote("touch"),
        {"type":"Quotes", "id":"trade", "output":"price"},
        {"type":"Total", "id":"dst", "terms":["src", "trade"]}
    ])).unwrap();
    let err = SignalGraph::from_configs(&configs, &registry).unwrap_err();
    assert_eq!(err.to_string(), format!(
        "signal dst invalid field terms: needs {number}, but src outputs {touch}"
    ));
}
