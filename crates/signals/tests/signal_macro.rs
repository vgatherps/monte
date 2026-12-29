#![forbid(unsafe_code)]

use monte_core::{Side, SignalId};
use monte_feed::{Feed, FeedBookLevel, TradeUpdate};
use monte_signals::{SignalGraph, prelude::*};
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
