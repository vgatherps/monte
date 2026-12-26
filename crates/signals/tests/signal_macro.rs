#![forbid(unsafe_code)]

use monte_core::{Side, SignalId};
use monte_feed::{Feed, FeedBookLevel, TradeUpdate};
use monte_signals::{SignalGraph, prelude::*};
use monte_signals::prelude::Inputs as Terms;
use serde_json::json;

#[derive(Params)]
struct Pulse { instrument: InstrumentId }

#[derive(Io)]
struct PulseIo<'a> {
    value: Output<'a, f64>,
}

#[signal(name = "Pulse", params = Self)]
impl Pulse {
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
    fn init() -> Result<Self, BuildError> {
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

#[derive(PartialEq)]
struct Touch(f64, f64);
impl CustomValue for Touch { const NAME: &'static str = "Touch"; }

#[derive(PartialEq)]
struct Print(f64);
impl CustomValue for Print { const NAME: &'static str = "Print"; }

struct Quotes { instrument: InstrumentId }

#[derive(Io)]
struct QuotesIo<'a> {
    mid: Output<'a, f64>,
    touch: Output<'a, Touch>,
    price: Output<'a, Print>,
}

#[signal(name = "Quotes")]
impl Quotes {
    #[init]
    fn init() -> Result<Self, BuildError> {
        Ok(Self { instrument: "EX.A".into() })
    }

    #[on(startup)]
    fn start(&mut self, io: QuotesIo<'_>) { io.mid.set(0.0); }

    #[on(book(instrument))]
    fn book(&mut self, io: QuotesIo<'_>, e: &FeedBookUpdate<'_>) {
        let touch = e.feed.best_bid().zip(e.feed.best_ask()).map(|(b, a)| Touch(b.price, a.price));
        io.mid.set_or_invalidate(touch.as_ref().map(|t| (t.0 + t.1) / 2.0));
        io.touch.set_or_invalidate(touch);
    }

    #[on(trade(instrument))]
    fn trade(&mut self, io: QuotesIo<'_>, e: &FeedTradeUpdate<'_>) {
        io.price.set(Print(e.update.price));
        io.touch.emit(Touch(e.feed.best_bid().unwrap().price, e.feed.best_ask().unwrap().price));
    }
}

#[derive(Default)]
struct Spread;

#[derive(Io)]
struct SpreadIo<'a> {
    touch: Input<'a, Touch>,
    others: Terms<'a, Touch>,
    mid: Input<'a, f64>,
    spread: Output<'a, f64>,
}

#[signal(name = "Spread")]
impl Spread {
    #[on(change, cleanup)]
    fn read(&mut self, io: SpreadIo<'_>) {
        let touch = io.touch.get();
        assert!(io.others.get(0) == touch);
        assert!(io.others.get(1).is_none());
        let mut others = io.others.iter();
        assert!(others.next().unwrap() == touch);
        assert!(others.next().is_none());
        match touch {
            Some(Touch(bid, ask)) => {
                assert_eq!(io.mid.get(), Some((bid + ask) / 2.0));
                io.spread.emit(ask - bid);
            }
            None => io.spread.invalidate(),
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
    assert_eq!(snapshot.value, SignalValue::Text(Touch::NAME.into()));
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
fn undone_custom_writes_release_their_values() {
    use std::rc::Rc;

    #[derive(PartialEq)]
    struct Token(Option<Rc<()>>);
    impl CustomValue for Token { const NAME: &'static str = "Token"; }
    #[derive(Default)]
    struct Owner { marker: Rc<()>, pass: usize }
    #[derive(Io)]
    struct OwnerIo<'a> { token: Output<'a, Token>, held: Output<'a, f64> }
    #[signal(name = "Owner")]
    impl Owner {
        #[on(startup)]
        fn start(&mut self, io: OwnerIo<'_>) { io.token.set(Token(None)); }

        #[on(before_end_of_packet)]
        fn write(&mut self, io: OwnerIo<'_>) {
            io.held.set(Rc::strong_count(&self.marker) as f64);
            self.pass += 1;
            if self.pass == 1 {
                io.token.set(Token(Some(self.marker.clone())));
                io.token.set(Token(None));
            } else {
                io.token.emit(Token(Some(self.marker.clone())));
                io.token.invalidate();
            }
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Owner>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"token", "type":"Owner", "output":"token"},
        {"id":"held", "type":"Owner", "output":"held"}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    for valid in [true, false, false] {
        graph.on_before_end_of_packet();
        assert_eq!(graph.is_valid(&"token".into()), valid);
        assert_eq!(graph.signal_value(&"held".into()), Some(1.0.into()));
    }
}

#[test]
fn fired_ignores_stale_inputs_even_when_notifications_are_filtered() {
    #[derive(Default)]
    struct Tape;
    #[derive(Io)]
    struct TapeIo<'a> {
        seed: Input<'a, f64>,
        clock: Input<'a, SignalValue>,
        touch: Input<'a, Touch>,
        last: Output<'a, f64>,
    }
    #[signal(name = "Tape")]
    impl Tape {
        #[on(change, ignore_cleanup)]
        fn record(&mut self, io: TapeIo<'_>) {
            let price = io.touch.fired().map(|t| t.0)
                .or_else(|| io.clock.fired()?.as_f64())
                .or_else(|| io.seed.fired());
            io.last.emit_or_invalidate(price);
        }
    }

    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    registry.register_signal::<Tape>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"start", "type":"Constant", "value":5.0},
        {"id":"now", "type":"Now"},
        {"id":"bid", "type":"Quotes", "output":"touch"},
        {"id":"last", "type":"Tape", "seed":"start", "clock":"now", "touch":"bid"}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let last = SignalId::from("last");
    assert_eq!(graph.signal_value(&last), Some(5.0.into()));
    let mut filter = Some(graph.notification_filter(std::iter::once(&last)));
    graph.swap_notification_filter(&mut filter);
    let mut feed = Feed::from_levels(
        "EX.A", vec![FeedBookLevel::aggregate(99., 1.)], vec![FeedBookLevel::aggregate(101., 1.)],
    );
    graph.apply_feed_subscriptions(&mut feed);
    graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
    assert_eq!(graph.signal_value(&last), Some(99.0.into()));
    let print = FeedTradeUpdate::new(&feed, TradeUpdate::new(2, Side::Buy, 101., 1.));
    assert_eq!(graph.on_trade_update(&print)[0].id, last);
    graph.set_now_ns(10);
    assert_eq!(graph.signal_value(&last), Some(10.0.into()));
    let mut empty = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut empty);
    graph.on_book_update(&FeedBookUpdate::synthetic(&empty, 2));
    assert!(!graph.is_valid(&last));
}

#[test]
fn constructor_orders_required_inputs_and_settings_before_defaults() {
    #[derive(Params)]
    struct Filter { r#match: usize }
    #[signal(name = "Filter", params = Self)]
    impl Filter {
        #[on(startup)]
        fn start(&mut self, io: TotalIo<'_>) { io.sum.set(self.r#match as f64); }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Filter>();
    let dump = serde_json::to_value(registry.describe_signals()).unwrap();
    assert_eq!(dump["signals"][0]["args"], json!(["terms", "match", "extra"]));
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"type":"Filter", "id":"f", "terms":[], "match":3}
    ])).unwrap();
    let graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert_eq!(graph.signal_value(&"f".into()), Some(3.0.into()));
}

#[test]
#[should_panic(expected = "duplicate field")]
fn settings_cannot_shadow_output_properties() {
    #[derive(Params)]
    struct Conflict { first: f64 }
    #[signal(name = "Conflict", params = Self)]
    impl Conflict {
        #[on(startup)]
        fn publish(&mut self, io: PairIo<'_>) { io.second.set(self.first); }
    }
    SignalRegistry::new().register_signal::<Conflict>();
}

#[test]
#[should_panic(expected = "reserved by Signal")]
fn fields_cannot_shadow_signal_identity() {
    #[derive(Params)]
    struct Identity { signal_type: f64 }
    #[signal(name = "Identity", params = Self)]
    impl Identity {
        #[on(startup)]
        fn start(&mut self, io: PulseIo<'_>) { io.value.set(self.signal_type); }
    }
    SignalRegistry::new().register_signal::<Identity>();
}

#[test]
#[should_panic(expected = "omit_default requires a default")]
fn omitted_settings_need_defaults() {
    #[derive(Params)]
    struct Required { #[param(omit_default)] scale: f64 }
    #[signal(name = "Required", params = Self)]
    impl Required {
        #[on(startup)]
        fn start(&mut self, io: PulseIo<'_>) { io.value.set(self.scale); }
    }
    SignalRegistry::new().register_signal::<Required>();
}

#[test]
#[should_panic(expected = "requires an optional input")]
fn omitted_inputs_must_be_optional() {
    #[derive(Default)]
    struct Required;
    #[signal(name = "Required", omit_default(terms))]
    impl Required {
        #[on(startup)]
        fn start(&mut self, io: TotalIo<'_>) { io.sum.set(0.0); }
    }
    SignalRegistry::new().register_signal::<Required>();
}

#[test]
#[should_panic(expected = "different custom types share the name")]
fn distinct_custom_types_need_distinct_names() {
    struct Other;
    impl CustomValue for Other { const NAME: &'static str = Touch::NAME; }
    #[derive(Io)]
    struct OtherIo<'a> { out: Output<'a, Other> }
    #[derive(Default)]
    struct Source;
    #[signal(name = "Source")]
    impl Source {
        #[on(startup)]
        fn start(&mut self, io: OtherIo<'_>) { io.out.emit(Other); }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Quotes>();
    registry.register_signal::<Source>();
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
    let old = json!({"type":"PreviousPacket", "id":"dst", "input_signal":"src"});
    let touch = Touch::NAME;
    let price = Print::NAME;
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
