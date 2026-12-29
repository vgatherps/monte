#![forbid(unsafe_code)]

use monte_core::{Side, SignalId};
use monte_feed::{Feed, FeedBookLevel, TradeUpdate};
use monte_signals::{SignalGraph, prelude::*};
use monte_signals::prelude::Inputs as Terms;
use serde_json::json;

#[test]
fn inherent_names_cannot_replace_a_signals_output_schema_or_handlers() {
    use monte_signals::author::{Port, Spec};

    #[derive(Io)]
    struct QuoteIo<'a> {
        bid: Output<'a, f64>,
    }
    #[allow(dead_code)]
    impl QuoteIo<'_> {
        const PORTS: &'static [Spec] = &[<Output<'static, f64> as Port<'static>>::SPEC.named("ask")];
        const OUTPUTS: &'static [Spec] = Self::PORTS;
        fn layout() -> usize { 0 }
        fn view() -> usize { 0 }
    }

    #[derive(Default)]
    struct Quote(f64);
    #[allow(dead_code)]
    impl Quote {
        const NAME: &str = "Other";
        const HANDLERS: () = ();
        fn default() -> Self { Self(42.) }
    }
    #[signal(name = "Quote")]
    impl Quote {
        #[on(startup)]
        fn publish(&mut self, io: QuoteIo<'_>) {
            io.bid.write(self.0);
        }
    }

    let schema = serde_json::to_value(<Quote as monte_signals::Calculation>::schema()).unwrap();
    assert_eq!(schema["name"], "Quote");
    assert_eq!(schema["outputs"][0]["name"], "bid");
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Quote>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"type":"Quote", "id":"quote"}
    ])).unwrap();
    let graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert_eq!(graph.signal_value(&"quote".into()).unwrap().as_f64(), Some(0.));
}

#[test]
fn staged_orders_reach_each_reader_once_with_the_packet_final_book() {
    #[derive(Params)]
    struct Settings { instrument: InstrumentId, depth: usize }
    struct Reader { instrument: InstrumentId, depth: usize }
    #[derive(Io)]
    struct Read<'a> {
        orders: OwnOrders<'a>,
        own: Output<'a, f64>,
        bid: Output<'a, f64>,
        next: Output<'a, f64>,
    }
    #[signal(name = "Reader")]
    impl Reader {
        #[init]
        fn init(params: Settings) -> Result<Self, BuildError> {
            Ok(Self { instrument: params.instrument, depth: params.depth })
        }
        #[on(own_orders(instrument, [self.depth, 0]))]
        fn read(&mut self, io: Read<'_>, event: &OwnOrdersUpdate<'_>) {
            let instrument = event.instrument;
            let qty = io.orders.get(instrument).map_or(0., |orders| orders.quantity_at(Side::Buy, 101.));
            let price = |i| io.orders.level(instrument, Side::Buy, i).map(|x| x.price);
            io.own.write_noeq(qty);
            io.bid.write_or_invalidate_noeq(price(0));
            io.next.write_or_invalidate_noeq(price(1));
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Reader>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"type":"Reader", "id":"top", "instrument":"EX.A", "depth":1},
        {"type":"Reader", "id":"both", "instrument":"EX.A", "depth":2}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let id = InstrumentId::from("EX.A");
    let book = |prices: &[f64]| Feed::from_levels(id.clone(),
        prices.iter().map(|&p| FeedBookLevel::aggregate(p, 2.)).collect::<Vec<_>>(), vec![]);
    let initial = book(&[101., 100., 99.]);
    graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&initial, 1));
    let ours = monte_signals::OwnRestingOrders::from_orders([(Side::Buy, 101., 2.)]);
    graph.set_own_resting_orders_without_notify(&id, ours);
    graph.on_before_end_of_packet();
    assert_eq!(graph.signal_value(&"top.own".into()), Some(2.0.into()));
    assert_eq!(graph.signal_value(&"top.bid".into()), Some(100.0.into()));
    assert!(!graph.is_valid(&"top.next".into()));

    graph.set_own_resting_orders_without_notify(&id, Default::default());
    for prices in [&[101., 100., 98.][..], &[100., 98.]] {
        let feed = book(prices);
        let update = FeedMultiLevelBookUpdate::snapshot(&feed, 2);
        assert!(graph.on_multi_level_book_update(&update).is_empty());
    }
    let changed = graph.on_before_end_of_packet();
    assert_eq!(changed.iter().filter(|n| n.id.as_str() == "top.own").count(), 1);
    assert_eq!(graph.signal_value(&"top.own".into()), Some(0.0.into()));
    assert_eq!(graph.signal_value(&"top.bid".into()), Some(100.0.into()));
    assert!(!graph.is_valid(&"top.next".into()));
    assert_eq!(graph.signal_value(&"both.next".into()), Some(98.0.into()));
}

#[test]
fn subscribes_to_batches_and_a_union_of_raw_payloads() {
    use monte_feed::{BookUpdate, PublicTradeUpdate, ScalarUpdate};

    #[derive(Params)]
    struct CountParams { instrument: InstrumentId }
    struct Count { instrument: InstrumentId, count: f64 }
    #[derive(Io)]
    struct CountIo<'a> { total: Output<'a, f64> }
    #[signal(name = "Count")]
    impl Count {
        #[init]
        fn init(params: CountParams) -> Result<Self, BuildError> {
            Ok(Self { instrument: params.instrument, count: 0.0 })
        }

        #[on(market_data(instrument, MarketDataUpdateFilter::LEVEL.union(MarketDataUpdateFilter::SCALAR)))]
        fn raw(&mut self, io: CountIo<'_>, _: &MarketDataUpdate) {
            self.count += 1.0;
            io.total.write(self.count);
        }

        #[on(multi_book(instrument))]
        fn batch(&mut self, io: CountIo<'_>, _: &FeedMultiLevelBookUpdate<'_>) {
            self.count += 1.0;
            io.total.write(self.count);
        }
    }

    let mut registry = SignalRegistry::new();
    registry.register_signal::<Count>();
    let config = serde_json::from_value(json!({"type":"Count", "id":"n", "instrument":"EX.A"})).unwrap();
    let mut graph = SignalGraph::from_configs(&[config], &registry).unwrap();
    let level = |instrument| MarketDataUpdate::book_update(instrument, BookUpdate::new(1, Side::Buy, 1., 0., 5.));
    graph.on_market_data_update(&level("EX.A"));
    graph.on_market_data_update(&MarketDataUpdate::scalar_update(ScalarUpdate::new(2, "EX.A", "x", Some(1.))));
    graph.on_market_data_update(&level("EX.C"));
    graph.on_market_data_update(&MarketDataUpdate::public_trade_update(
        "EX.A", PublicTradeUpdate::TradeUpdate(TradeUpdate::new(3, Side::Buy, 1., 3.)),
    ));
    assert_eq!(graph.signal_value(&"n".into()), Some(2.0.into()));
    for instrument in ["EX.A", "EX.B", "EX.C"] {
        let mut feed = Feed::from_levels(instrument, vec![], vec![]);
        graph.apply_feed_subscriptions(&mut feed);
        assert!(graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 4)).is_empty());
        graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&feed, 5));
    }
    assert_eq!(graph.signal_value(&"n".into()), Some(3.0.into()));
}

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
                io.value.write((ask.price - bid.price) / (0.5 * (bid.price + ask.price)) * 10_000.0);
            }
            _ => io.value.invalidate(),
        }
    }

    #[on(trade(instrument))]
    fn fire(&mut self, io: PulseIo<'_>, event: &FeedTradeUpdate<'_>) {
        io.value.write_noeq(event.update.size);
    }

    #[on(startup, after_packet)]
    fn reset(&mut self, io: PulseIo<'_>) {
        io.value.write(0.0);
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
        io.sum.write_or_invalidate(total);
    }

    #[on(after_packet)]
    fn finish(&mut self, io: TotalIo<'_>) {
        io.sum.write(-1.0);
    }
}

#[test]
fn outputs_publish_when_feed_subscriptions_come_from_another_graph() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"quotes", "type":"Quotes"},
        {"id":"double", "type":"LinearCombination", "signals":["quotes.mid"], "weights":[2.0]}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert!(graph.is_valid(&"double".into()));
    assert!(!graph.is_valid(&"quotes.touch".into()));

    let foreign = SignalGraph::from_configs(&configs[..1], &registry).unwrap();
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99.0, 1.0)],
        vec![FeedBookLevel::aggregate(101.0, 1.0)],
    );
    graph.apply_feed_subscriptions(&mut feed);
    let ids = [SignalId::from("quotes")];
    assert_eq!(feed.subscriptions().book_update_subscribers(), ids);
    assert_eq!(feed.subscriptions().trade_update_subscribers(), ids);
    foreign.apply_feed_subscriptions(&mut feed);
    let notes = graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
    let mut ids = notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, ["double", "quotes.mid", "quotes.touch", "quotes.width"]);
    assert_eq!(graph.signal_value(&"double".into()), Some(200.0.into()));
    assert!(graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 2)).is_empty());

    // The same handler emits on every trade, including equal ones.
    for extra in [false, true] {
        if extra {
            feed.subscriptions_mut().subscribe_trade_updates("quotes");
        }
        let trade = TradeUpdate::new(3, Side::Buy, 101., 1.);
        let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        let expected: &[&str] = if extra { &["quotes.touch"] } else { &["quotes.touch", "quotes.price"] };
        assert_eq!(notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), expected);
    }
}

#[test]
fn event_handlers_read_the_current_event_through_a_computed_input() {
    #[derive(Params)]
    struct ReadTrade { instrument: InstrumentId }
    #[derive(Io)]
    struct ReadTradeIo<'a> { doubled: Input<'a, f64>, observed: Output<'a, f64> }
    #[signal(name = "ReadTrade", params = Self)]
    impl ReadTrade {
        #[on(trade(instrument))]
        fn trade(&mut self, io: ReadTradeIo<'_>, _: &FeedTradeUpdate<'_>) {
            io.observed.write_or_invalidate(io.doubled.get());
        }
    }

    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<ReadTrade>();
    let mut signals: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"trade", "type":"Trade", "instrument":"EX.A"},
        {"id":"double", "type":"LinearCombination", "signals":["trade.quantity"], "weights":[2.0]},
        {"id":"seen", "type":"ReadTrade", "instrument":"EX.A", "doubled":"double"},
        {"id":"tail", "type":"Expression", "signals":["double"], "expression":"s0 + 1"},
        {"id":"z", "type":"Trade", "instrument":"EX.A"}
    ])).unwrap();
    // A foreign feed starts in the second block, then goes back to the first.
    for i in 0..64 {
        signals.push(serde_json::from_value(json!({
            "id": format!("y{i}"), "type":"Constant", "value":i
        })).unwrap());
    }
    let mut graph = SignalGraph::from_configs(&signals, &registry).unwrap();
    let mut feed = Feed::new("EX.A");
    for id in ["z", "trade", "seen"] { feed.subscriptions_mut().subscribe_trade_updates(id); }
    graph.on_trade_update(&FeedTradeUpdate::new(&feed, TradeUpdate::new(1, Side::Buy, 101., 3.)));
    assert_eq!(graph.signal_value(&"seen".into()), Some(6.0.into()));
    // Settling through "seen" must leave the higher "tail" wake for the final drain.
    assert_eq!(graph.signal_value(&"tail".into()), Some(7.0.into()));
}

#[test]
fn foreign_feed_runs_each_signal_in_subscription_order() {
    thread_local! { static ORDER: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) }; }
    #[derive(Params)]
    struct Record { instrument: InstrumentId, label: u64 }
    #[signal(name = "Record", params = Self)]
    impl Record {
        #[on(trade(instrument))]
        fn trade(&mut self, io: PulseIo<'_>, _: &FeedTradeUpdate<'_>) {
            ORDER.with_borrow_mut(|order| order.push(self.label));
            io.value.write_noeq(self.label as f64);
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Record>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"a", "type":"Record", "instrument":"EX.A", "label":1},
        {"id":"z", "type":"Record", "instrument":"EX.A", "label":2}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::new("EX.A");
    for id in ["z", "a"] { feed.subscriptions_mut().subscribe_trade_updates(id); }
    let trade = TradeUpdate::new(1, Side::Buy, 101., 1.);
    graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
    ORDER.with_borrow(|order| assert_eq!(order, &[2, 1]));
}

#[test]
fn packet_changes_propagate_through_impulses_expressions_and_resets() {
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
    assert!(graph.on_before_end_of_packet().is_empty());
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

#[test]
fn cleanup_observes_both_after_packet_resets_together() {
    #[derive(Default)]
    struct Observe;
    #[signal(name = "Observe")]
    impl Observe {
        #[on(change, cleanup)]
        fn read(&mut self, io: TotalIo<'_>) {
            let mut terms = io.terms.iter();
            let first = terms.next().unwrap();
            assert_eq!(first, terms.next().unwrap());
            io.sum.write_or_invalidate(first);
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Pulse>();
    registry.register_signal::<Observe>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"a","type":"Pulse","instrument":"EX.A"},
        {"id":"b","type":"Pulse","instrument":"EX.A"},
        {"id":"seen","type":"Observe","terms":["a","b"]}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut feed);
    let trade = TradeUpdate::new(1, Side::Buy, 10.0, 2.0);
    graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
    assert_eq!(graph.signal_value(&"seen".into()), Some(2.0.into()));
    graph.on_after_packet();
    assert_eq!(graph.signal_value(&"seen".into()), Some(0.0.into()));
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
    fn start(&mut self, io: PairIo<'_>) { io.second.write(0.0); }

    #[on(trade(instrument))]
    fn trade(&mut self, io: PairIo<'_>, _: &FeedTradeUpdate<'_>) {
        io.second.write(0.0);
    }

    #[on(after_packet)]
    fn reset(&mut self, io: PairIo<'_>) {
        io.first.write(0.0);
        io.second.write_noeq(0.0);
    }
}

#[test]
fn cleanup_runs_even_when_the_handler_publishes_no_changes() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Pair>();
    registry.register_signal::<Pulse>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"a", "type":"Pair"},
        {"id":"b", "type":"Pulse", "instrument":"EX.A"}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert!(graph.on_after_packet().is_empty());
    let mut feed = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut feed);
    for ts in [1, 2] {
        let trade = TradeUpdate::new(ts, Side::Buy, 101., 2.);
        graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        let notes = graph.on_after_packet();
        let ids = notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>();
        let expected: &[&str] = if ts == 1 { &["a.first", "a.second", "b"] } else { &["a.second", "b"] };
        assert_eq!(ids, expected);
        assert!(graph.on_after_packet().is_empty());
    }
}

#[derive(Clone, PartialEq)]
struct Touch(f64, f64);
impl ValueEq for Touch {}
impl Value for Touch {
    const NAME: &'static str = "Touch";
}

#[derive(PartialEq)]
struct Print(f64);
impl ValueEq for Print {}
impl Value for Print { const NAME: &'static str = "Print"; }

struct Quotes { instrument: InstrumentId }

#[derive(Io)]
struct QuotesIo<'a> {
    mid: Output<'a, f64>,
    touch: Output<'a, Touch>,
    price: Output<'a, Print>,
    width: Output<'a, f64>,
}

#[signal(name = "Quotes")]
impl Quotes {
    #[init]
    fn init() -> Result<Self, BuildError> {
        Ok(Self { instrument: "EX.A".into() })
    }

    #[on(startup)]
    fn start(&mut self, io: QuotesIo<'_>) { io.mid.write(0.0); }

    #[on(book(instrument))]
    fn book(&mut self, io: QuotesIo<'_>, e: &FeedBookUpdate<'_>) {
        let touch = e.feed.best_bid().zip(e.feed.best_ask()).map(|(b, a)| Touch(b.price, a.price));
        io.mid.write_or_invalidate(touch.as_ref().map(|t| (t.0 + t.1) / 2.0));
        io.width.write_or_invalidate(touch.as_ref().map(|t| t.1 - t.0));
        io.touch.write_or_invalidate(touch);
    }

    #[on(trade(instrument))]
    fn trade(&mut self, io: QuotesIo<'_>, e: &FeedTradeUpdate<'_>) {
        io.price.write(Print(e.update.price));
        io.touch.write_noeq(Touch(e.feed.best_bid().unwrap().price, e.feed.best_ask().unwrap().price));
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
                io.spread.write_noeq(ask - bid);
            }
            None => io.spread.invalidate(),
        }
    }
}

#[test]
fn generic_signals_capture_a_custom_value_only_when_registered() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    registry.register_signal::<Spread>();
    registry.register_signal::<monte_signals::Hold<Touch>>();
    registry.register_signal::<monte_signals::PreviousPacket<Touch>>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"q", "type":"Quotes"},
        {"id":"h", "type":"HoldTouch", "input_signal":"q.touch", "update_signal":"q.mid"},
        {"id":"prev", "type":"PreviousPacketTouch", "input_signal":"h"},
        {"id":"spread", "type":"Spread", "touch":"prev", "others":["prev"], "mid":"q.mid"}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99.0, 1.0)],
        vec![FeedBookLevel::aggregate(101.0, 1.0)],
    );
    graph.apply_feed_subscriptions(&mut feed);
    graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
    graph.on_before_end_of_packet();
    assert!(graph.is_valid(&"h".into()));
    let held = graph.signal_index(&"h".into()).unwrap();
    assert_eq!(graph.signal_by_index(held), None);
    assert!(!graph.is_valid(&"spread".into()));
    graph.on_after_packet();
    assert_eq!(graph.signal_value(&"spread".into()), Some(2.0.into()));
}

#[test]
fn validation_and_equality_apply_before_waking_custom_readers() {
    #[derive(PartialEq)]
    struct Sample(u64);
    impl Value for Sample {
        const NAME: &'static str = "Sample";
        fn validate(&self) -> bool { self.0 != 3 }
    }
    impl ValueEq for Sample {
        fn check_eq(&self, other: &Self) -> bool { self.0 % 2 == other.0 % 2 }
    }
    #[derive(Default)]
    struct Publish;
    #[derive(Io)]
    struct PublishIo<'a> { time: Now<'a>, out: Output<'a, Sample> }
    #[signal(name = "Publish")]
    impl Publish {
        #[on(now)]
        fn tick(&mut self, io: PublishIo<'_>) {
            let sample = Sample(io.time.ns());
            if io.time.ns() == 3 { io.out.write_noeq(sample); } else { io.out.write(sample); }
        }
    }
    #[derive(Default)]
    struct Read;
    #[derive(Io)]
    struct ReadIo<'a> { sample: Input<'a, Sample>, out: Output<'a, i128> }
    #[signal(name = "Read")]
    impl Read {
        #[on(change, ignore_cleanup)]
        fn observe(&mut self, io: ReadIo<'_>) {
            io.out.write_or_invalidate_noeq(io.sample.fired().map(|s| i128::from(s.0)));
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Publish>();
    registry.register_signal::<Read>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"x","type":"Publish"}, {"id":"seen","type":"Read","sample":"x"}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(1);
    assert!(graph.set_now_ns(5).is_empty());
    assert_eq!(graph.signal_value(&"seen".into()), Some(SignalValue::Integer(1)));
    graph.set_now_ns(3);
    assert!(!graph.is_valid(&"seen".into()));
    let notes = graph.set_now_ns(7);
    assert!(!notes[0].update.value_dirty);
    assert!(notes[0].update.validity_changed);
    assert_eq!(graph.signal_value(&"seen".into()), Some(SignalValue::Integer(7)));
}

#[test]
fn mixed_lists_read_integer_conversions_without_rounding_the_integer_column() {
    let mut configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"time","type":"Now"},
        {"id":"n","type":"Constant","value":2},
        {"id":"sum","type":"LinearCombination","signals":["time","n","time"],"weights":[2,1,-1]}
    ])).unwrap();
    let registry = SignalRegistry::with_builtins();
    let error = SignalGraph::from_configs(&configs, &registry).unwrap_err().to_string();
    for part in ["sum", "signals", "number", "time", "integer", "ToNumber"] {
        assert!(error.contains(part), "{error}");
    }
    monte_config::upgrade_signals(&mut configs).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let converter = configs.iter().find(|s| s.signal_type.as_deref() == Some("ToNumber")).unwrap();
    assert!(graph.event_sensitive_nodes().any(|(id, mut inputs)| {
        Some(id) == converter.id.as_ref() && inputs.any(|source| source.as_str() == "time")
    }));
    let timestamp = (1u64 << 53) + 1;
    graph.set_now_ns(timestamp);
    let slot = graph.signal_index(&"time".into()).unwrap();
    assert_eq!(graph.signal_by_index(slot).unwrap().value, monte_signals::ValueRef::Integer(timestamp.into()));
    assert_eq!(graph.signal_value(&"sum".into()), Some((timestamp as f64).into()));
    graph.set_now_ns(7);
    assert_eq!(graph.signal_value(&"sum".into()), Some(9.0.into()));
}

#[test]
fn custom_output_mutation_preserves_storage_and_controls_wakeups() {
    #[derive(Default)]
    struct Count(u64);
    impl Value for Count { const NAME: &'static str = "Count"; }
    #[derive(Default)]
    struct Counter;
    #[derive(Io)]
    struct CounterIo<'a> { now: Now<'a>, count: Output<'a, Count> }
    #[signal(name = "Counter")]
    impl Counter {
        #[on(now)]
        fn advance(&mut self, mut io: CounterIo<'_>) {
            match io.now.ns() {
                1 | 3 | 6 => io.count.untriggered_mut().0 += 1,
                2 | 7 => io.count.triggered_mut().0 += 1,
                4 => {
                    io.count.untriggered_mut().0 += 1;
                    io.count.trigger();
                }
                5 => io.count.invalidate(),
                _ => unreachable!(),
            }
        }
    }
    #[derive(Default)]
    struct Reader { address: Option<usize> }
    #[derive(Io)]
    struct ReadIo<'a> { count: Input<'a, Count>, seen: Output<'a, f64> }
    #[signal(name = "Reader")]
    impl Reader {
        #[on(change, ignore_cleanup)]
        fn read(&mut self, io: ReadIo<'_>) {
            if let Some(count) = io.count.get() {
                let address = std::ptr::from_ref(count).addr();
                assert_eq!(*self.address.get_or_insert(address), address);
                io.seen.write_noeq(count.0 as f64);
            } else {
                io.seen.invalidate();
            }
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Counter>();
    registry.register_signal::<Reader>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"counter", "type":"Counter"}, {"id":"reader", "type":"Reader", "count":"counter"}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    for (now, wake, expected) in [
        (1, false, None), (2, true, Some(2.)), (3, false, Some(2.)), (4, true, Some(4.)),
        (5, true, None), (6, false, None), (7, true, Some(6.)),
    ] {
        let events = graph.set_now_ns(now);
        assert_eq!(graph.is_valid(&"counter".into()), expected.is_some());
        assert_eq!(graph.is_valid(&"reader".into()), expected.is_some());
        assert_eq!(events.iter().any(|n| n.id.as_str() == "reader"), wake);
        if let Some(value) = expected {
            assert_eq!(graph.signal_value(&"reader".into()), Some(SignalValue::Number(value)));
        }
    }
}

#[test]
fn custom_values_flow_between_signals() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    registry.register_signal::<Spread>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"q", "type":"Quotes"},
        {"id":"spread", "type":"Spread", "touch":"q.touch", "others":["q.touch"], "mid":"q.mid"}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99.0, 1.0)],
        vec![FeedBookLevel::aggregate(101.0, 1.0)],
    );
    graph.apply_feed_subscriptions(&mut feed);
    let touch = SignalId::from("q.touch");
    assert!(!graph.is_valid(&touch));
    let notes = graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
    assert_eq!(notes.iter().filter(|n| n.id.as_str() == "spread").count(), 1);
    assert_eq!(graph.signal_value(&"q.mid".into()), Some(SignalValue::Number(100.0)));
    assert_eq!(graph.signal_value(&"spread".into()), Some(SignalValue::Number(2.0)));
    assert!(graph.is_valid(&touch));
    assert_eq!(graph.signal_value(&"q.width".into()), Some(2.0.into()));
    let error = graph.require_column(&touch, "output_signals").unwrap_err();
    assert_eq!(error.to_string(), "signal q.touch invalid field output_signals: Touch has no column representation");
    assert!(graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 2)).is_empty());
    let trade = TradeUpdate::new(3, Side::Buy, 101.0, 1.0);
    let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
    assert_eq!(notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), ["q.touch", "q.price", "spread"]);
    let mut empty = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut empty);
    graph.on_book_update(&FeedBookUpdate::synthetic(&empty, 4));
    assert!(!graph.is_valid(&touch));
    assert!(!graph.is_valid(&"spread".into()));
    graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 5));
    assert!(graph.is_valid(&"spread".into()));
}

#[test]
fn fired_ignores_stale_inputs_even_when_notifications_are_filtered() {
    #[derive(Default)]
    struct Tape;
    #[derive(Io)]
    struct TapeIo<'a> {
        seed: Input<'a, f64>,
        clock: Input<'a, f64>,
        touch: Input<'a, Touch>,
        last: Output<'a, f64>,
    }
    #[signal(name = "Tape")]
    impl Tape {
        #[on(change, ignore_cleanup)]
        fn record(&mut self, io: TapeIo<'_>) {
            let price = io.touch.fired().map(|t| t.0)
                .or_else(|| io.clock.fired())
                .or_else(|| io.seed.fired());
            io.last.write_or_invalidate_noeq(price);
        }
    }

    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    registry.register_signal::<Tape>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"start", "type":"Constant", "value":5.0},
        {"id":"now", "type":"Now"},
        {"id":"ns", "type":"ToNumber", "input":"now"},
        {"id":"quotes", "type":"Quotes"},
        {"id":"last", "type":"Tape", "seed":"start", "clock":"ns", "touch":"quotes.touch"}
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
fn unknown_settings_are_refused() {
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"type":"Constant", "id":"flow", "value":1, "powr":3}
    ])).unwrap();
    let error = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap_err();
    assert_eq!(error.to_string(), "signal flow invalid field powr: unknown setting");
}

#[test]
#[should_panic(expected = "scale: default must be greater than 0")]
fn a_default_must_satisfy_its_own_limits() {
    #[derive(Params)]
    struct Scale { #[param(default = 0.0, gt = 0)] scale: f64 }
    #[signal(name = "Scale", params = Self)]
    impl Scale {
        #[on(startup)]
        fn start(&mut self, io: PulseIo<'_>) { io.value.write(self.scale); }
    }
    SignalRegistry::new().register_signal::<Scale>();
}

#[test]
#[should_panic(expected = "different custom types share the name")]
fn distinct_custom_types_need_distinct_names() {
    struct Other;
    impl Value for Other { const NAME: &'static str = Touch::NAME; }
    #[derive(Io)]
    struct OtherIo<'a> { out: Output<'a, Other> }
    #[derive(Default)]
    struct Source;
    #[signal(name = "Source")]
    impl Source {
        #[on(startup)]
        fn start(&mut self, io: OtherIo<'_>) { io.out.write_noeq(Other); }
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
    let quote = json!({"type":"Quotes", "id":"src"});
    let spread = |reference: &str| json!({"type":"Spread", "id":"dst", "touch":reference, "others":[], "mid":"src.mid"});
    let total = |reference: &str| json!({"type":"Total", "id":"dst", "terms":[reference]});
    let previous = json!({"type":"PreviousPacket", "id":"dst", "input_signal":"src.touch"});
    for (reference, reader, key, expected, actual) in [
        ("src.touch", total("src.touch"), "terms", "number", Touch::NAME),
        ("src.mid", spread("src.mid"), "touch", Touch::NAME, "number"),
        ("src.price", spread("src.price"), "touch", Touch::NAME, Print::NAME),
        ("src.touch", previous, "input_signal", "number", Touch::NAME),
    ] {
        let err = build(quote.clone(), reader).unwrap_err();
        assert_eq!(err.to_string(), format!(
            "signal dst invalid field {key}: needs {expected}, but {reference} outputs {actual}"
        ));
    }
    let text = json!({"type":"AggressorTrade", "id":"src", "instrument":"EX.A"});
    let err = build(text, total("src.aggressor_key")).unwrap_err();
    assert_eq!(err.to_string(), "signal dst invalid field terms: needs number, but src.aggressor_key outputs text");
}

#[test]
fn an_unknown_or_missing_output_names_the_choices() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    for reference in ["q.a", "q.a.ask"] {
        let configs: Vec<SignalConfig> = serde_json::from_value(json!([
            {"type":"Quotes", "id":"q.a"},
            {"type":"LinearCombination", "id":"fair", "weights":[1], "signals":[reference]}
        ])).unwrap();
        let error = SignalGraph::from_configs(&configs, &registry).unwrap_err().to_string();
        for part in ["fair", "signals", reference, "q.a.mid", "q.a.touch", "q.a.price"] {
            assert!(error.contains(part), "{error}");
        }
    }
}
