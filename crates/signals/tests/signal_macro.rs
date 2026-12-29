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
        const PORTS: &'static [Spec] =
            &[<Output<'static, f64> as Port<'static>>::SPEC.named("ask")];
        const OUTPUTS: &'static [Spec] = Self::PORTS;
        fn layout() -> usize {
            0
        }
        fn view() -> usize {
            0
        }
    }

    #[derive(Default)]
    struct Quote(f64);
    #[allow(dead_code)]
    impl Quote {
        const NAME: &str = "Other";
        const CALLBACKS: () = ();
        fn default() -> Self {
            Self(42.)
        }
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
    ]))
    .unwrap();
    let graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert_eq!(
        graph.signal_value(&"quote".into()).unwrap().as_f64(),
        Some(0.)
    );
}

#[test]
fn manual_packet_end_runs_only_when_requested_and_only_once() {
    #[derive(Default)]
    struct Sample(u32);
    #[derive(Io)]
    struct SampleIo<'a> {
        after: AfterPacket<'a>,
        time: Now<'a>,
        count: Output<'a, f64>,
    }
    #[signal(name = "Sample")]
    impl Sample {
        #[on(now)]
        fn sample(&mut self, io: SampleIo<'_>) {
            if io.time.ns() % 2 == 1 {
                io.after.schedule();
            }
        }
        #[on(after_packet(manual))]
        fn end(&mut self, io: SampleIo<'_>) {
            self.0 += 1;
            io.count.write(self.0.into());
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Sample>();
    let configs: Vec<SignalConfig> =
        serde_json::from_value(json!([{"type":"Sample", "id":"sample"}])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(2);
    assert!(graph.on_after_packet().is_empty());
    graph.set_now_ns(3);
    graph.set_now_ns(5);
    graph.on_after_packet();
    assert_eq!(graph.signal_value(&"sample".into()), Some(1.0.into()));
    assert!(graph.on_after_packet().is_empty());
}

#[test]
fn staged_orders_keep_arrival_order_and_yield_to_an_immediate_update() {
    #[derive(Params)]
    struct Orders {
        instrument: InstrumentId,
    }
    #[signal(name = "Orders", params = Self)]
    impl Orders {
        #[on(own_orders(instrument, [0, 0]))]
        fn update(&mut self, io: PulseIo<'_>, _: &OwnOrdersUpdate<'_>) {
            io.value.write_noeq(1.);
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Orders>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"a", "type":"Orders", "instrument":"EX.A"},
        {"id":"b", "type":"Orders", "instrument":"EX.B"},
        {"id":"c", "type":"Orders", "instrument":"EX.C"}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let ours = || monte_signals::OwnRestingOrders::from_orders([(Side::Buy, 99., 1.)]);
    for instrument in ["EX.C", "EX.A", "EX.B"] {
        graph.set_own_resting_orders_without_notify(&instrument.into(), ours());
    }
    assert!(
        graph
            .set_own_resting_orders(&"EX.C".into(), ours(), None)
            .is_empty()
    );
    let immediate = graph.set_own_resting_orders(&"EX.A".into(), Default::default(), None);
    assert_eq!(immediate[0].id.as_str(), "a");
    let delayed = graph.on_before_end_of_packet();
    assert_eq!(
        delayed.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        ["c", "b"]
    );
    assert!(graph.on_before_end_of_packet().is_empty());
}

#[test]
fn staged_orders_reach_each_reader_once_with_the_packet_final_book() {
    #[derive(Params)]
    struct Settings {
        instrument: InstrumentId,
        depth: usize,
    }
    struct Reader {
        instrument: InstrumentId,
        depth: usize,
    }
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
            Ok(Self {
                instrument: params.instrument,
                depth: params.depth,
            })
        }
        #[on(own_orders(instrument, [self.depth, 0]))]
        fn read(&mut self, io: Read<'_>, event: &OwnOrdersUpdate<'_>) {
            let instrument = event.instrument;
            let qty = io
                .orders
                .get(instrument)
                .map_or(0., |orders| orders.quantity_at(Side::Buy, 101.));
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
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let id = InstrumentId::from("EX.A");
    let book = |prices: &[f64]| {
        Feed::from_levels(
            id.clone(),
            prices
                .iter()
                .map(|&p| FeedBookLevel::aggregate(p, 2.))
                .collect::<Vec<_>>(),
            vec![],
        )
    };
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
    assert_eq!(
        changed
            .iter()
            .filter(|n| n.id.as_str() == "top.own")
            .count(),
        1
    );
    assert_eq!(graph.signal_value(&"top.own".into()), Some(0.0.into()));
    assert_eq!(graph.signal_value(&"top.bid".into()), Some(100.0.into()));
    assert!(!graph.is_valid(&"top.next".into()));
    assert_eq!(graph.signal_value(&"both.next".into()), Some(98.0.into()));
}

#[test]
fn a_reader_of_multiple_adjusted_books_sees_the_requested_instrument() {
    struct Pair([InstrumentId; 2]);
    impl monte_signals::author::Instruments for Pair {
        fn instruments(&self) -> &[InstrumentId] {
            &self.0
        }
    }
    struct Reader {
        pair: Pair,
    }
    #[derive(Io)]
    struct Read<'a> {
        orders: OwnOrders<'a>,
        bid: Output<'a, f64>,
    }
    #[signal(name = "Reader")]
    impl Reader {
        #[init]
        fn init() -> Result<Self, BuildError> {
            Ok(Self {
                pair: Pair(["EX.A".into(), "EX.B".into()]),
            })
        }
        #[on(own_orders(pair, [1, 0]))]
        fn read(&mut self, io: Read<'_>, event: &OwnOrdersUpdate<'_>) {
            io.bid.write_or_invalidate(
                io.orders
                    .level(event.instrument, Side::Buy, 0)
                    .map(|b| b.price),
            );
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Reader>();
    let configs: Vec<SignalConfig> =
        serde_json::from_value(json!([{"type":"Reader", "id":"reader"}])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    for (instrument, price) in [("EX.A", 10.), ("EX.B", 20.)] {
        let feed = Feed::from_levels(
            instrument,
            vec![FeedBookLevel::aggregate(price, 2.)],
            vec![],
        );
        graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&feed, 1));
    }
    for (instrument, price) in [("EX.B", 20.), ("EX.A", 10.)] {
        let own = monte_signals::OwnRestingOrders::from_orders([(Side::Buy, price, 1.)]);
        graph.set_own_resting_orders(&instrument.into(), own, None);
        assert_eq!(graph.signal_value(&"reader".into()), Some(price.into()));
    }
}

#[test]
fn subscribes_to_batches_and_a_union_of_raw_payloads() {
    use monte_feed::{BookUpdate, PublicTradeUpdate, ScalarUpdate};

    #[derive(Params)]
    struct CountParams {
        instrument: InstrumentId,
    }
    struct Count {
        instrument: InstrumentId,
        count: f64,
    }
    #[derive(Io)]
    struct CountIo<'a> {
        total: Output<'a, f64>,
    }
    #[signal(name = "Count")]
    impl Count {
        #[init]
        fn init(params: CountParams) -> Result<Self, BuildError> {
            Ok(Self {
                instrument: params.instrument,
                count: 0.0,
            })
        }

        #[on(market_data(instrument, MarketDataUpdateFilter::LEVEL.union(MarketDataUpdateFilter::SCALAR)))]
        fn raw(&mut self, io: CountIo<'_>, _: &MarketDataUpdate) {
            self.count += 1.0;
            io.total.write(self.count);
        }

        #[on(multi_book(instrument, BookReach::levels(7)))]
        fn batch(&mut self, io: CountIo<'_>, _: &FeedMultiLevelBookUpdate<'_>) {
            self.count += 1.0;
            io.total.write(self.count);
        }
    }

    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Count>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"type":"Count", "id":"n", "instrument":"EX.A"},
        {"type":"MarketDataCounter", "mode":"updates", "id":"single", "instrument":"EX.A"}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert_eq!(graph.book_reads().next().unwrap().2, BookReach::levels(7));
    let level = |instrument| {
        MarketDataUpdate::book_update(instrument, BookUpdate::new(1, Side::Buy, 1., 0., 5.))
    };
    graph.on_market_data_update(&level("EX.A"));
    graph.on_market_data_update(&MarketDataUpdate::scalar_update(ScalarUpdate::new(
        2,
        "EX.A",
        "x",
        Some(1.),
    )));
    graph.on_market_data_update(&level("EX.C"));
    graph.on_market_data_update(&MarketDataUpdate::public_trade_update(
        "EX.A",
        PublicTradeUpdate::TradeUpdate(TradeUpdate::new(3, Side::Buy, 1., 3.)),
    ));
    assert_eq!(graph.signal_value(&"n".into()), Some(2.0.into()));
    for instrument in ["EX.A", "EX.B", "EX.C"] {
        let mut feed = Feed::from_levels(instrument, vec![], vec![]);
        graph.apply_feed_subscriptions(&mut feed);
        assert!(
            graph
                .on_book_update(&FeedBookUpdate::synthetic(&feed, 4))
                .is_empty()
        );
        graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&feed, 5));
    }
    assert_eq!(graph.signal_value(&"n".into()), Some(3.0.into()));
    assert_eq!(
        graph.signal_value(&"single".into()),
        Some(monte_signals::SignalValue::Integer(1))
    );
}

#[derive(Params)]
struct Pulse {
    instrument: InstrumentId,
}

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
                io.value
                    .write((ask.price - bid.price) / (0.5 * (bid.price + ask.price)) * 10_000.0);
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

#[derive(Io)]
struct SampleIo<'a> {
    input: Input<'a, f64>,
    value: Output<'a, f64>,
}

#[test]
fn an_event_declared_first_sees_the_change_from_the_same_pass() {
    #[derive(Default)]
    struct Sample(f64);
    #[signal(name = "Sample")]
    impl Sample {
        #[on(now)]
        fn sample(&mut self, io: SampleIo<'_>) {
            io.value.write(self.0);
        }

        #[on(change, ignore_cleanup)]
        fn update(&mut self, io: SampleIo<'_>) {
            self.0 = io.input.get().unwrap();
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Sample>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"sample", "type":"Sample", "input":"time"},
        {"id":"time", "type":"Expression", "signals":["clock"], "expression":"s0"},
        {"id":"clock", "type":"Now"}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(42);
    assert_eq!(graph.signal_value(&"sample".into()), Some(42.0.into()));
}

#[test]
fn a_shared_startup_and_event_method_cannot_run_on_both_sides_of_change() {
    #[derive(Default)]
    struct Sample;
    #[signal(name = "Sample")]
    impl Sample {
        #[on(startup, now)]
        fn sample(&mut self, io: SampleIo<'_>) {
            io.value.write(0.);
        }

        #[on(change, ignore_cleanup)]
        fn update(&mut self, io: SampleIo<'_>) {
            io.value.write_or_invalidate(io.input.get());
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Sample>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"input", "type":"Constant", "value":1},
        {"id":"reader", "type":"Sample", "input":"input"}
    ]))
    .unwrap();
    let error = SignalGraph::from_configs(&configs, &registry)
        .unwrap_err()
        .to_string();
    for detail in ["Sample", "cycle", "Startup", "Change", "Now"] {
        assert!(error.contains(detail), "{error}");
    }
}

#[test]
fn startup_and_shared_callbacks_see_settled_inputs_across_a_word_boundary() {
    #[derive(Default)]
    struct Sample(u32);
    #[signal(name = "Sample")]
    impl Sample {
        #[on(startup)]
        fn init_value(&mut self, io: SampleIo<'_>) {
            io.value.write_or_invalidate(io.input.get());
        }
        #[on(now, change, ignore_cleanup)]
        fn sample(&mut self, io: SampleIo<'_>) {
            self.0 += 1;
            io.value.write(io.input.get().unwrap() + f64::from(self.0));
        }
    }
    #[derive(Default)]
    struct Initial;
    #[signal(name = "Initial")]
    impl Initial {
        #[on(startup)]
        fn read(&mut self, io: SampleIo<'_>) {
            io.value.write_or_invalidate(io.input.get());
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Sample>();
    registry.register_signal::<Initial>();
    for count in [28, 29, 30] {
        let mut configs: Vec<SignalConfig> = (0..count)
            .map(|i| {
                serde_json::from_value(json!({
                    "id":format!("a{i}"), "type":"Constant", "value":i
                }))
                .unwrap()
            })
            .collect();
        configs.extend(serde_json::from_value::<Vec<SignalConfig>>(json!([
            {"id":"clock", "type":"Now"},
            {"id":"numeric", "type":"Expression", "signals":["clock"], "expression":"s0"},
            {"id":"observed", "type":"Sample", "input":"numeric"},
            {"id":"result", "type":"Expression", "signals":["observed"], "expression":"s0 * 2"},
            {"id":"zconstant", "type":"Constant", "value":5},
            {"id":"zcomputed", "type":"Expression", "signals":["zconstant"], "expression":"s0 * 2"},
            {"id":"zinitial", "type":"Initial", "input":"zcomputed"}
        ])).unwrap());
        let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
        assert_eq!(graph.signal_value(&"zinitial".into()), Some(10.0.into()));
        graph.set_now_ns(10);
        assert_eq!(graph.signal_value(&"result".into()), Some(22.0.into()));
        graph.set_now_ns(20);
        assert_eq!(graph.signal_value(&"result".into()), Some(44.0.into()));
    }
}

#[test]
fn writers_on_both_sides_of_a_word_boundary_wake_near_and_far_readers() {
    #[derive(Default)]
    struct Source(u32);
    #[signal(name = "Source")]
    impl Source {
        #[on(now)]
        fn tick(&mut self, io: PulseIo<'_>) {
            self.0 += 1;
            io.value.write(self.0.into());
        }
        #[on(before_end_of_packet)]
        fn end(&mut self, io: PulseIo<'_>) {
            self.0 += 1;
            io.value.write(self.0.into());
        }
    }
    #[derive(Default)]
    struct Gated;
    #[derive(Io)]
    struct GatedIo<'a> {
        input: Input<'a, f64>,
        clock: Input<'a, f64>,
        out: Output<'a, f64>,
    }
    #[signal(name = "Gated")]
    impl Gated {
        #[on(change, while_active(clock))]
        fn read(&mut self, io: GatedIo<'_>) {
            assert!(io.clock.active());
            io.out.write_or_invalidate(io.input.get());
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Source>();
    registry.register_signal::<Gated>();
    #[derive(Default)]
    struct Seed;
    #[signal(name = "Seed")]
    impl Seed {
        #[on(startup)]
        fn start(&mut self, io: PulseIo<'_>) {
            io.value.write(1.);
        }
    }
    registry.register_signal::<Seed>();
    // The two writers occupy bits 63 and 64. Both sets of readers span two words.
    let mut configs: Vec<_> = (0..63)
        .map(|i| json!({"id":format!("a{i}"), "type":"Seed"}))
        .collect();
    configs.push(json!({"id":"b", "type":"Source"}));
    for i in 0..66 {
        let id = format!("reader{i:02}");
        configs.push(if i % 2 == 0 {
            json!({"id":id, "type":"Gated", "input":"b", "clock":"a0"})
        } else {
            json!({"id":id, "type":"Expression", "signals":["b"], "expression":"s0"})
        });
    }
    let configs: Vec<SignalConfig> = serde_json::from_value(configs.into()).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(1);
    for expected in [1., 2.] {
        if expected == 2. {
            graph.on_before_end_of_packet();
        }
        for i in 0..66 {
            let id = SignalId::from(format!("reader{i:02}"));
            assert_eq!(graph.signal_value(&id), Some(expected.into()), "{id}");
        }
    }
}
#[test]
fn event_handlers_read_the_current_event_through_a_computed_input() {
    #[derive(Params)]
    struct ReadTrade {
        instrument: InstrumentId,
    }
    #[derive(Io)]
    struct ReadTradeIo<'a> {
        doubled: Input<'a, f64>,
        observed: Output<'a, f64>,
    }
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
        {"id":"trade", "type":"TradeAttrImpulse", "attr":"quantity", "instrument":"EX.A"},
        {"id":"double", "type":"LinearCombination", "signals":["trade"], "weights":[2.0]},
        {"id":"seen", "type":"ReadTrade", "instrument":"EX.A", "doubled":"double"},
        {"id":"tail", "type":"Expression", "signals":["double"], "expression":"s0 + 1"},
        {"id":"z", "type":"TradeAttrImpulse", "attr":"quantity", "instrument":"EX.A"}
    ]))
    .unwrap();
    // A foreign feed starts in the second block, then goes back to the first.
    for i in 0..64 {
        signals.push(
            serde_json::from_value(json!({
                "id": format!("y{i}"), "type":"Constant", "value":i
            }))
            .unwrap(),
        );
    }
    let mut graph = SignalGraph::from_configs(&signals, &registry).unwrap();
    let mut feed = Feed::new("EX.A");
    for id in ["z", "seen", "trade"] {
        feed.subscriptions_mut().subscribe_trade_updates(id);
    }
    graph.on_trade_update(&FeedTradeUpdate::new(
        &feed,
        TradeUpdate::new(1, Side::Buy, 101., 3.),
    ));
    assert_eq!(graph.signal_value(&"seen".into()), Some(6.0.into()));
    assert_eq!(graph.signal_value(&"tail".into()), Some(7.0.into()));
}

#[test]
fn foreign_feed_runs_each_signal_in_graph_order() {
    thread_local! { static ORDER: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) }; }
    #[derive(Params)]
    struct Record {
        instrument: InstrumentId,
        label: u64,
    }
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
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::new("EX.A");
    for id in ["z", "a"] {
        feed.subscriptions_mut().subscribe_trade_updates(id);
    }
    let trade = TradeUpdate::new(1, Side::Buy, 101., 1.);
    graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
    ORDER.with_borrow(|order| assert_eq!(order, &[1, 2]));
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
        graph
            .signal(&SignalId::from(name))
            .unwrap()
            .as_f64()
            .unwrap()
    };
    assert_eq!(value(&graph, "bare"), 0.0);
    assert!(graph.on_before_end_of_packet().is_empty());
    graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
    assert_eq!(value(&graph, "sum"), 800.0);
    for time in [2, 3] {
        let trade = TradeUpdate::new(time, Side::Buy, 101.0, 3.0);
        let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        assert_eq!(notes[0].id, SignalId::from("pulse"));
        assert_eq!(value(&graph, "sum"), 12.0);
    }
    graph.on_after_packet();
    assert_eq!(value(&graph, "last"), 6.0);
    assert_eq!(value(&graph, "sum"), 0.0);
    assert!(graph.on_after_packet().is_empty());
    assert_eq!(value(&graph, "sum"), 0.0);
}

#[test]
fn candle_clock_reset_does_not_schedule_a_second_packet_end() {
    #[derive(Params)]
    struct Closing {
        interval: u64,
    }
    #[signal(name = "Closing", params = Self)]
    impl Closing {
        #[on(clock(interval))]
        fn pulse(&mut self, io: PulseIo<'_>) {
            io.value.write(1.);
        }
        #[on(after_packet)]
        fn close(&mut self, io: PulseIo<'_>) {
            io.value.write_noeq(2.);
        }
        #[on(clock_reset)]
        fn reset(&mut self, io: PulseIo<'_>) {
            io.value.write(0.);
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Closing>();
    let config =
        serde_json::from_value(json!({"id":"close", "type":"Closing", "interval":1})).unwrap();
    let mut graph = SignalGraph::from_configs(&[config], &registry).unwrap();
    graph.on_time_clock(1, &[1]);
    graph.on_after_candle();
    assert_eq!(graph.signal_value(&"close".into()), Some(0.0.into()));
    assert!(graph.on_after_candle().is_empty());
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
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut feed);
    let trade = TradeUpdate::new(1, Side::Buy, 10.0, 2.0);
    graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
    assert_eq!(graph.signal_value(&"seen".into()), Some(2.0.into()));
    graph.on_after_packet();
    assert_eq!(graph.signal_value(&"seen".into()), Some(0.0.into()));
}

struct Pair {
    instrument: InstrumentId,
}

#[derive(Io)]
struct PairIo<'a> {
    first: Output<'a, f64>,
    second: Output<'a, f64>,
}

#[signal(name = "Pair")]
impl Pair {
    #[init]
    fn init() -> Result<Self, BuildError> {
        Ok(Self {
            instrument: "EX.A".into(),
        })
    }

    #[on(startup)]
    fn start(&mut self, io: PairIo<'_>) {
        io.second.write(0.0);
    }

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
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert!(graph.on_after_packet().is_empty());
    let mut feed = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut feed);
    for ts in [1, 2] {
        let trade = TradeUpdate::new(ts, Side::Buy, 101., 2.);
        graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        let notes = graph.on_after_packet();
        let ids = notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>();
        let expected: &[&str] = if ts == 1 {
            &["a.first", "a.second", "b"]
        } else {
            &["a.second", "b"]
        };
        assert_eq!(ids, expected);
        assert!(graph.on_after_packet().is_empty());
    }
}

#[test]
#[should_panic(expected = "scale: default must be greater than 0")]
fn a_default_must_satisfy_its_own_limits() {
    #[derive(Params)]
    struct Scale {
        #[param(default = 0.0, gt = 0)]
        scale: f64,
    }
    #[signal(name = "Scale", params = Self)]
    impl Scale {
        #[on(startup)]
        fn start(&mut self, io: PulseIo<'_>) {
            io.value.write(self.scale);
        }
    }
    SignalRegistry::new().register_signal::<Scale>();
}

#[test]
fn macro_expansions_do_not_depend_on_local_prelude_names() {
    #[allow(dead_code)]
    enum Names {
        Option,
        Some,
        None,
        Ok,
        Result,
        Vec,
    }
    #[allow(unused_imports)]
    use Names::*;
    #[derive(Choice, Clone, Copy)]
    enum Mode {
        Price,
    }
    #[derive(Params)]
    struct Source {
        mode: Mode,
        #[param(default = 4., gt = 0.)]
        price: f64,
    }
    #[signal(name = "Source", params = Self)]
    impl Source {
        #[on(startup)]
        fn init_value(&mut self, io: PulseIo<'_>) {
            match self.mode {
                Mode::Price => io.value.write(self.price),
            }
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Source>();
    let configs: std::vec::Vec<SignalConfig> = serde_json::from_value(json!([
        {"type":"Source", "id":"x", "mode":"price"}
    ]))
    .unwrap();
    let graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert_eq!(
        graph.signal(&"x".into()).unwrap(),
        monte_signals::ValueRef::Number(4.)
    );
}
