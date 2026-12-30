#![forbid(unsafe_code)]

use monte_core::{Side, SignalId};
use monte_feed::{Feed, FeedBookLevel, TradeUpdate};
use monte_signals::prelude::Inputs as Terms;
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
fn packet_end_runs_only_when_requested_and_only_once() {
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
        #[on(after_packet)]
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
fn own_orders_require_single_book_updates() {
    #[derive(Params)]
    struct Orders {
        instrument: InstrumentId,
    }
    #[signal(name = "Orders", params = Self)]
    impl Orders {
        #[on(multi_book(instrument))]
        fn batch(&mut self, io: PulseIo<'_>, _: &FeedMultiLevelBookUpdate<'_>) {
            io.value.write_noeq(2.);
        }
        #[on(own_orders(instrument, [0, 0]))]
        fn update(&mut self, io: PulseIo<'_>, _: &OwnOrdersUpdate<'_>) {
            io.value.write_noeq(1.);
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Orders>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"a", "type":"Orders", "instrument":"EX.A"}
    ]))
    .unwrap();
    let error = SignalGraph::from_configs(&configs, &registry).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("requires a book handler on EX.A")
    );
}

#[test]
fn own_orders_require_a_book_handler_on_the_same_instrument() {
    #[derive(Params)]
    struct Orders {
        instrument: InstrumentId,
        other: InstrumentId,
    }
    #[signal(name = "Orders", params = Self)]
    impl Orders {
        #[on(book(other))]
        fn book(&mut self, io: PulseIo<'_>, _: &FeedBookUpdate<'_>) {
            io.value.write(2.);
        }
        #[on(own_orders(instrument, [0, 0]))]
        fn update(&mut self, io: PulseIo<'_>, _: &OwnOrdersUpdate<'_>) {
            io.value.write(1.);
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Orders>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"a", "type":"Orders", "instrument":"EX.A", "other":"EX.B"}
    ]))
    .unwrap();
    let error = SignalGraph::from_configs(&configs, &registry).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("requires a book handler on EX.A")
    );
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
        #[on(book(pair))]
        fn update(&mut self, io: Read<'_>, event: &FeedBookUpdate<'_>) {
            io.bid.write_or_invalidate(
                io.orders
                    .level(event.feed.instrument(), Side::Buy, 0)
                    .map(|b| b.price),
            );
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
        {"type":"MarketDataCounts", "id":"single", "instrument":"EX.A"}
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
        graph.signal_value(&"single.updates".into()),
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

#[derive(Io)]
struct ImpulseIo<'a> {
    after: AfterPacket<'a>,
    value: Output<'a, f64>,
}

#[signal(name = "Pulse", params = Self)]
impl Pulse {
    #[on(book(instrument))]
    fn spread(&mut self, io: ImpulseIo<'_>, event: &FeedBookUpdate<'_>) {
        io.after.schedule();
        match (event.feed.best_bid(), event.feed.best_ask()) {
            (Some(bid), Some(ask)) if bid.price > 0.0 && ask.price >= bid.price => {
                io.value
                    .write((ask.price - bid.price) / (0.5 * (bid.price + ask.price)) * 10_000.0);
            }
            _ => io.value.invalidate(),
        }
    }

    #[on(trade(instrument))]
    fn fire(&mut self, io: ImpulseIo<'_>, event: &FeedTradeUpdate<'_>) {
        io.after.schedule();
        io.value.write_noeq(event.update.size);
    }

    #[on(startup, after_packet)]
    fn reset(&mut self, io: ImpulseIo<'_>) {
        io.value.write(0.0);
    }
}

#[derive(Default)]
struct Total;

#[derive(Io)]
struct TotalIo<'a> {
    after: AfterPacket<'a>,
    #[cfg(any())]
    optional_feature: Input<'a, DisabledType>,
    extra: Option<Input<'a, f64>>,
    terms: Inputs<'a, f64>,
    sum: Output<'a, f64>,
}

#[signal(name = "Total")]
impl Total {
    #[on(change)]
    fn change(&mut self, io: TotalIo<'_>) {
        io.after.schedule();
        self.total(io);
    }

    #[on(cleanup)]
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
fn raw_trades_reach_a_graph_using_another_graphs_feed() {
    use monte_feed::PublicTradeUpdate;

    let registry = SignalRegistry::with_builtins();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"trade", "type":"AggressorTrade", "instrument":"EX.A"}
    ]))
    .unwrap();
    let first = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut second = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::new("EX.A");
    first.apply_feed_subscriptions(&mut feed);
    let trade = MarketDataUpdate::public_trade_update(
        "EX.A",
        PublicTradeUpdate::TradeUpdate(TradeUpdate::new(1, Side::Buy, 101., 3.)),
    );
    second.on_market_data_update_for_feed_into(Some(&feed), &trade, &mut Vec::new());
    assert_eq!(
        second.signal_value(&"trade.quantity".into()),
        Some(3.0.into())
    );
}

#[test]
fn outputs_publish_when_feed_subscriptions_come_from_another_graph() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"quotes", "type":"Quotes"},
        {"id":"double", "type":"LinearCombination", "signals":["quotes.mid"], "weights":[2.0]}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert!(graph.is_valid(&"double".into()));
    assert!(!graph.is_valid(&"quotes.touch".into()));

    let foreign = SignalGraph::from_configs(&configs[..1], &registry).unwrap();
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99.0, 1.0)],
        vec![FeedBookLevel::aggregate(101.0, 1.0)],
    );
    foreign.apply_feed_subscriptions(&mut feed);
    let notes = graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
    let mut ids = notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(
        ids,
        ["double", "quotes.mid", "quotes.touch", "quotes.width"]
    );
    assert_eq!(graph.signal_value(&"double".into()), Some(200.0.into()));
    assert!(
        graph
            .on_book_update(&FeedBookUpdate::synthetic(&feed, 2))
            .is_empty()
    );

    // The same handler emits on every trade, including equal ones.
    graph.apply_feed_subscriptions(&mut feed);
    for expected in [&["quotes.touch", "quotes.price"][..], &["quotes.touch"]] {
        let trade = TradeUpdate::new(3, Side::Buy, 101., 1.);
        let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        assert_eq!(
            notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            expected
        );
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
        {"id":"time", "type":"ToNumber", "input":"clock"},
        {"id":"clock", "type":"Now"}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(42);
    assert_eq!(graph.signal_value(&"sample".into()), Some(42.0.into()));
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
    for count in [60, 61, 62] {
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
            {"id":"numeric", "type":"ToNumber", "input":"clock"},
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
fn the_64th_output_wakes_local_and_later_readers() {
    #[derive(Default)]
    struct Wide;
    macro_rules! outputs {
        ($($port:ident),*) => {
            #[derive(Io)]
            struct WideIo<'a> {
                $($port: Output<'a, f64>,)*
                last: Output<'a, f64>,
            }
            #[signal(name = "Wide")]
            impl Wide {
                #[on(now)]
                fn publish(&mut self, io: WideIo<'_>) {
                    $(io.$port.write(0.);)*
                    io.last.write(42.);
                }
            }
        };
    }
    outputs!(
        a1, a2, a3, a4, a5, a6, a7, a8, a9, b1, b2, b3, b4, b5, b6, b7, b8, b9, c1, c2, c3, c4, c5,
        c6, c7, c8, c9, d1, d2, d3, d4, d5, d6, d7, d8, d9, e1, e2, e3, e4, e5, e6, e7, e8, e9, f1,
        f2, f3, f4, f5, f6, f7, f8, f9, g1, g2, g3, g4, g5, g6, g7, g8, g9
    );
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Wide>();
    let mut configs = vec![json!({"type":"Wide","id":"a"})];
    configs.extend((0..64).map(|i| {
        json!({
            "type":"Expression","id":format!("b{i:02}"),"signals":["a.last"],"expression":"s0+1"
        })
    }));
    let configs: Vec<SignalConfig> = serde_json::from_value(configs.into()).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(1);
    for id in ["b00", "b63"] {
        assert_eq!(graph.signal_value(&id.into()), Some(43.0.into()));
    }
}

#[test]
fn both_writers_wake_only_the_readers_of_the_changed_output() {
    #[derive(Default)]
    struct Source;
    #[derive(Io)]
    struct SourceIo<'a> {
        now: Now<'a>,
        a: Output<'a, f64>,
        b: Output<'a, f64>,
        c: Output<'a, f64>,
        d: Output<'a, f64>,
    }
    #[signal(name = "Source")]
    impl Source {
        #[on(now)]
        fn tick(&mut self, io: SourceIo<'_>) {
            Self::publish(io, 1.);
        }
        #[on(before_end_of_packet)]
        fn end(&mut self, io: SourceIo<'_>) {
            Self::publish(io, -1.);
        }
        fn publish(io: SourceIo<'_>, sign: f64) {
            let ns = io.now.ns();
            let output = match ns % 4 {
                0 => io.a,
                1 => io.b,
                2 => io.c,
                _ => io.d,
            };
            output.write(sign * ns as f64);
        }
    }
    #[derive(Default)]
    struct Reader;
    #[derive(Io)]
    struct ReaderIo<'a> {
        input: Input<'a, f64>,
        value: Output<'a, f64>,
    }
    #[signal(name = "Reader")]
    impl Reader {
        #[on(change, cleanup)]
        fn read(&mut self, io: ReaderIo<'_>) {
            io.value.write_noeq(io.input.get().unwrap());
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Source>();
    registry.register_signal::<Reader>();
    // In ID order the writers occupy bits 58/59 or 63/64.
    for pad in [58, 63] {
        for far in 0..16 {
            let mut configs: Vec<_> = (0..pad)
                .map(|i| json!({"id":format!("a{i}"), "type":"Constant", "value":1}))
                .collect();
            configs.push(json!({"id":"b", "type":"Source"}));
            configs.extend(
                (0..64).map(|i| json!({"id":format!("pad{i}"), "type":"Constant", "value":1})),
            );
            let mut readers = Vec::new();
            for (i, output) in ["a", "b", "c", "d"].into_iter().enumerate() {
                for prefix in ["near", "remote"] {
                    if prefix == "remote" && far & (1 << i) == 0 {
                        continue;
                    }
                    let id = format!("{prefix}_{output}");
                    configs.push(json!({"id":id, "type":"Reader", "input":format!("b.{output}")}));
                    readers.push((SignalId::from(id), i));
                }
            }
            let configs: Vec<SignalConfig> = serde_json::from_value(configs.into()).unwrap();
            let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
            let mut values = [None; 4];
            for ns in 1..=8 {
                let changed = (ns % 4) as usize;
                for end in [false, true] {
                    let notes = if end {
                        graph.on_before_end_of_packet()
                    } else {
                        graph.set_now_ns(ns)
                    };
                    values[changed] = Some(if end { -(ns as f64) } else { ns as f64 });
                    for (id, i) in &readers {
                        assert_eq!(
                            graph.signal_value(id),
                            values[*i].map(SignalValue::Number),
                            "{id}, pad={pad}, far={far}"
                        );
                        assert_eq!(
                            notes.iter().filter(|n| n.id == *id).count(),
                            usize::from(*i == changed),
                            "{id}, pad={pad}, far={far}"
                        );
                    }
                }
            }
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
    let signals: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"trade", "type":"Trade", "instrument":"EX.A"},
        {"id":"double", "type":"LinearCombination", "signals":["trade.quantity"], "weights":[2.0]},
        {"id":"seen", "type":"ReadTrade", "instrument":"EX.A", "doubled":"double"},
        {"id":"tail", "type":"Expression", "signals":["double"], "expression":"s0 + 1"}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&signals, &registry).unwrap();
    let mut feed = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut feed);
    graph.on_trade_update(&FeedTradeUpdate::new(
        &feed,
        TradeUpdate::new(1, Side::Buy, 101., 3.),
    ));
    assert_eq!(graph.signal_value(&"seen".into()), Some(6.0.into()));
    assert_eq!(graph.signal_value(&"tail".into()), Some(7.0.into()));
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
fn a_candle_close_runs_after_packet_before_clock_reset() {
    #[derive(Params)]
    struct Closing {
        interval: u64,
    }
    #[derive(Io)]
    struct ClosingIo<'a> {
        after: AfterPacket<'a>,
        reset: ClockReset<'a>,
        value: Output<'a, f64>,
    }
    #[signal(name = "Closing", params = Self)]
    impl Closing {
        #[on(clock(interval))]
        fn pulse(&mut self, io: ClosingIo<'_>) {
            io.after.schedule();
            io.reset.schedule();
            io.value.write(1.);
        }
        #[on(after_packet)]
        fn close(&mut self, io: ClosingIo<'_>) {
            io.value.write_noeq(2.);
        }
        #[on(clock_reset)]
        fn reset(&mut self, io: ClosingIo<'_>) {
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
    #[derive(Io)]
    struct ObserveIo<'a> {
        terms: Inputs<'a, f64>,
        sum: Output<'a, f64>,
    }
    #[signal(name = "Observe")]
    impl Observe {
        #[on(change, cleanup)]
        fn read(&mut self, io: ObserveIo<'_>) {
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
    after: AfterPacket<'a>,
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
        io.after.schedule();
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

#[derive(Clone, Default, PartialEq)]
struct Touch(f64, f64);

impl Value for Touch {
    const NAME: &'static str = "Touch";
}

#[derive(Default, PartialEq)]
struct Print(f64);

impl Value for Print {
    const NAME: &'static str = "Print";
}

struct Quotes {
    instrument: InstrumentId,
}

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
        Ok(Self {
            instrument: "EX.A".into(),
        })
    }

    #[on(startup)]
    fn start(&mut self, io: QuotesIo<'_>) {
        io.mid.write(0.0);
    }

    #[on(book(instrument))]
    fn book(&mut self, io: QuotesIo<'_>, e: &FeedBookUpdate<'_>) {
        let touch = e
            .feed
            .best_bid()
            .zip(e.feed.best_ask())
            .map(|(b, a)| Touch(b.price, a.price));
        io.mid
            .write_or_invalidate(touch.as_ref().map(|t| (t.0 + t.1) / 2.0));
        io.width
            .write_or_invalidate(touch.as_ref().map(|t| t.1 - t.0));
        io.touch.write_or_invalidate(touch);
    }

    #[on(trade(instrument))]
    fn trade(&mut self, io: QuotesIo<'_>, e: &FeedTradeUpdate<'_>) {
        io.price.write(Print(e.update.price));
        io.touch.write_noeq(Touch(
            e.feed.best_bid().unwrap().price,
            e.feed.best_ask().unwrap().price,
        ));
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
fn registered_generic_signals_carry_custom_values() {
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
    ]))
    .unwrap();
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
    assert!(graph.require_column(&"h".into(), "output").is_err());
    assert!(!graph.is_valid(&"spread".into()));
    graph.on_after_packet();
    assert_eq!(graph.signal_value(&"spread".into()), Some(2.0.into()));
}

#[test]
fn validation_and_equality_apply_before_waking_custom_readers() {
    #[derive(Default)]
    struct Sample(u64);
    impl Value for Sample {
        const NAME: &'static str = "Sample";
        fn validate(&self) -> bool {
            self.0 != 3
        }
    }
    impl PartialEq for Sample {
        fn eq(&self, other: &Self) -> bool {
            self.0 % 2 == other.0 % 2
        }
    }
    #[derive(Default)]
    struct Publish;
    #[derive(Io)]
    struct PublishIo<'a> {
        time: Now<'a>,
        out: Output<'a, Sample>,
    }
    #[signal(name = "Publish")]
    impl Publish {
        #[on(now)]
        fn tick(&mut self, io: PublishIo<'_>) {
            io.out.write(Sample(io.time.ns()));
        }
    }
    #[derive(Default)]
    struct Read;
    #[derive(Io)]
    struct ReadIo<'a> {
        sample: Input<'a, Sample>,
        out: Output<'a, i128>,
    }
    #[signal(name = "Read")]
    impl Read {
        #[on(change, ignore_cleanup)]
        fn observe(&mut self, io: ReadIo<'_>) {
            assert!(io.sample.written());
            io.out
                .write_or_invalidate_noeq(io.sample.written_valid().map(|s| i128::from(s.0)));
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Publish>();
    registry.register_signal::<Read>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"x","type":"Publish"}, {"id":"seen","type":"Read","sample":"x"}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(1);
    assert!(graph.set_now_ns(5).is_empty());
    assert_eq!(
        graph.signal_value(&"seen".into()),
        Some(SignalValue::Integer(1))
    );
    graph.set_now_ns(3);
    assert!(!graph.is_valid(&"seen".into()));
    let notes = graph.set_now_ns(7);
    assert_eq!(
        notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        ["x", "seen"]
    );
    assert_eq!(
        graph.signal_value(&"seen".into()),
        Some(SignalValue::Integer(7))
    );
}

#[test]
fn mixed_lists_read_integer_conversions_without_rounding_the_integer_column() {
    let mut configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"time","type":"Now"},
        {"id":"n","type":"Constant","value":2},
        {"id":"number","type":"ToNumber","input":"time"},
        {"id":"sum","type":"LinearCombination","signals":["time","n","time"],"weights":[2,1,-1]}
    ]))
    .unwrap();
    let registry = SignalRegistry::with_builtins();
    let error = SignalGraph::from_configs(&configs, &registry)
        .unwrap_err()
        .to_string();
    for part in ["sum", "signals", "number", "time", "integer", "ToNumber"] {
        assert!(error.contains(part), "{error}");
    }
    configs[3]
        .params
        .insert("signals".into(), json!(["number", "n", "number"]));
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert!(graph.event_sensitive_nodes().any(|(id, mut inputs)| {
        id.as_str() == "number" && inputs.any(|source| source.as_str() == "time")
    }));
    let timestamp = (1u64 << 53) + 1;
    graph.set_now_ns(timestamp);
    assert_eq!(
        graph.signal(&"time".into()).unwrap(),
        monte_signals::ValueRef::Integer(timestamp.into())
    );
    assert_eq!(
        graph.signal_value(&"sum".into()),
        Some((timestamp as f64).into())
    );
    graph.set_now_ns(7);
    assert_eq!(graph.signal_value(&"sum".into()), Some(9.0.into()));
}

#[test]
fn editing_a_custom_output_in_place_wakes_readers_only_when_triggered() {
    #[derive(Default)]
    struct Count(u64);
    impl Value for Count {
        const NAME: &'static str = "Count";
        fn validate(&self) -> bool {
            self.0 != 5
        }
    }
    #[derive(Default)]
    struct Counter;
    #[derive(Io)]
    struct CounterIo<'a> {
        now: Now<'a>,
        count: Output<'a, Count>,
    }
    #[signal(name = "Counter")]
    impl Counter {
        #[on(now)]
        fn advance(&mut self, mut io: CounterIo<'_>) {
            let now = io.now.ns();
            if matches!(now, 2 | 4 | 5 | 7) {
                io.count.untriggered_mut().0 = now;
                io.count.trigger();
            }
        }
    }
    #[derive(Default)]
    struct Reader;
    #[derive(Io)]
    struct ReadIo<'a> {
        count: Input<'a, Count>,
        seen: Output<'a, f64>,
    }
    #[signal(name = "Reader")]
    impl Reader {
        #[on(change, ignore_cleanup)]
        fn read(&mut self, io: ReadIo<'_>) {
            if let Some(count) = io.count.get() {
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
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    for (now, wake, expected) in [
        (1, false, None),
        (2, true, Some(2.)),
        (3, false, Some(2.)),
        (4, true, Some(4.)),
        (5, true, None),
        (6, false, None),
        (7, true, Some(7.)),
    ] {
        let events = graph.set_now_ns(now);
        assert_eq!(graph.is_valid(&"counter".into()), expected.is_some());
        assert_eq!(graph.is_valid(&"reader".into()), expected.is_some());
        assert_eq!(events.iter().any(|n| n.id.as_str() == "reader"), wake);
        if let Some(value) = expected {
            assert_eq!(
                graph.signal_value(&"reader".into()),
                Some(SignalValue::Number(value))
            );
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
    ]))
    .unwrap();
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
    assert_eq!(
        notes.iter().filter(|n| n.id.as_str() == "spread").count(),
        1
    );
    assert_eq!(
        graph.signal_value(&"q.mid".into()),
        Some(SignalValue::Number(100.0))
    );
    assert_eq!(
        graph.signal_value(&"spread".into()),
        Some(SignalValue::Number(2.0))
    );
    assert!(graph.is_valid(&touch));
    assert_eq!(
        graph.signal(&"q.width".into()).unwrap(),
        monte_signals::ValueRef::Number(2.0)
    );
    let error = graph.require_column(&touch, "output_signals").unwrap_err();
    assert_eq!(
        error.to_string(),
        "invalid field output_signals: q.touch outputs Touch, which has no column representation"
    );
    assert!(
        graph
            .on_book_update(&FeedBookUpdate::synthetic(&feed, 2))
            .is_empty()
    );
    let trade = TradeUpdate::new(3, Side::Buy, 101.0, 1.0);
    let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
    assert_eq!(
        notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        ["q.touch", "q.price", "spread"]
    );
    let mut empty = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut empty);
    graph.on_book_update(&FeedBookUpdate::synthetic(&empty, 4));
    assert!(!graph.is_valid(&touch));
    assert!(!graph.is_valid(&"spread".into()));
    graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 5));
    assert!(graph.is_valid(&"spread".into()));
}

#[test]
fn written_reports_the_clock_fall_only_in_the_reset_round() {
    #[derive(Params)]
    struct Tick {
        interval: u64,
    }
    #[derive(Io)]
    struct TickIo<'a> {
        reset: ClockReset<'a>,
        after: AfterPacket<'a>,
        clock: Output<'a, f64>,
        pulse: Output<'a, f64>,
    }
    #[signal(name = "Tick", params = Self)]
    impl Tick {
        #[on(clock(interval))]
        fn tick(&mut self, io: TickIo<'_>) {
            io.clock.write(1.);
            io.pulse.write(1.);
            io.reset.schedule();
            io.after.schedule();
        }
        #[on(clock_reset)]
        fn reset(&mut self, io: TickIo<'_>) {
            io.clock.write(0.);
        }
        #[on(after_packet)]
        fn clear(&mut self, io: TickIo<'_>) {
            io.pulse.write(0.);
        }
    }
    #[derive(Default)]
    struct Reader(u32);
    #[derive(Io)]
    struct Read<'a> {
        clock: Input<'a, f64>,
        pulse: Input<'a, f64>,
        count: Output<'a, f64>,
    }
    #[signal(name = "Reader")]
    impl Reader {
        #[on(change, cleanup)]
        fn read(&mut self, io: Read<'_>) {
            self.0 += u32::from(io.clock.written());
            assert!(io.clock.written_valid().is_some() || io.pulse.written_valid().is_some());
            io.count.write_noeq(self.0.into());
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Tick>();
    registry.register_signal::<Reader>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"tick","type":"Tick","interval":1},
        {"id":"seen","type":"Reader","clock":"tick.clock","pulse":"tick.pulse"}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.on_time_clock(1, &[1]);
    let notes = graph.on_after_packet();
    assert_eq!(graph.signal_value(&"seen".into()), Some(2.0.into()));
    assert_eq!(
        notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        ["tick.clock", "seen", "tick.pulse", "seen"]
    );
}

#[test]
fn written_valid_ignores_stale_inputs_even_when_notifications_are_filtered() {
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
            let price = io
                .touch
                .written_valid()
                .map(|t| t.0)
                .or_else(|| io.clock.written_valid())
                .or_else(|| io.seed.written_valid());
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
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let last = SignalId::from("last");
    assert_eq!(graph.signal_value(&last), Some(5.0.into()));
    let mut filter = Some(graph.notification_filter(std::iter::once(&last)));
    graph.swap_notification_filter(&mut filter);
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99., 1.)],
        vec![FeedBookLevel::aggregate(101., 1.)],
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
    let registry = SignalRegistry::with_builtins();
    for config in [
        json!({"type":"Constant", "id":"flow", "value":1, "powr":3}),
        json!({"type":"RunningStats", "id":"flow", "input_signal":"x", "powr":3}),
    ] {
        let config = serde_json::from_value(config).unwrap();
        let error = SignalGraph::from_configs(&[config], &registry).unwrap_err();
        assert_eq!(
            error.to_string(),
            "signal flow invalid field powr: unknown setting"
        );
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
#[should_panic(expected = "different custom types share the name")]
fn distinct_custom_types_need_distinct_names() {
    #[derive(Default)]
    struct Other;
    impl Value for Other {
        const NAME: &'static str = Touch::NAME;
    }
    #[derive(Io)]
    struct OtherIo<'a> {
        out: Output<'a, Other>,
    }
    #[derive(Default)]
    struct Source;
    #[signal(name = "Source")]
    impl Source {
        #[on(startup)]
        fn start(&mut self, io: OtherIo<'_>) {
            io.out.write_noeq(Other);
        }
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
        (
            "src.touch",
            total("src.touch"),
            "terms",
            "number",
            Touch::NAME,
        ),
        ("src.mid", spread("src.mid"), "touch", Touch::NAME, "number"),
        (
            "src.price",
            spread("src.price"),
            "touch",
            Touch::NAME,
            Print::NAME,
        ),
        ("src.touch", previous, "input_signal", "number", Touch::NAME),
    ] {
        let err = build(quote.clone(), reader).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "signal dst invalid field {key}: needs {expected}, but {reference} outputs {actual}"
            )
        );
    }
    let text = json!({"type":"AggressorTrade", "id":"src", "instrument":"EX.A"});
    let err = build(text, total("src.aggressor_key")).unwrap_err();
    assert_eq!(
        err.to_string(),
        "signal dst invalid field terms: needs number, but src.aggressor_key outputs text"
    );
}

#[test]
fn an_unknown_or_missing_output_names_the_choices() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Quotes>();
    for reference in ["q.a", "q.a.ask"] {
        let configs: Vec<SignalConfig> = serde_json::from_value(json!([
            {"type":"Quotes", "id":"q.a"},
            {"type":"LinearCombination", "id":"fair", "weights":[1], "signals":[reference]}
        ]))
        .unwrap();
        let error = SignalGraph::from_configs(&configs, &registry)
            .unwrap_err()
            .to_string();
        for part in [
            "fair",
            "signals",
            reference,
            "q.a.mid",
            "q.a.touch",
            "q.a.price",
        ] {
            assert!(error.contains(part), "{error}");
        }
    }
}

#[test]
fn generic_ports_accept_custom_values_and_output_aliases() {
    type Sink<'a, T> = Output<'a, T>;
    #[derive(Io)]
    struct EchoIo<'a, T: Value> {
        input: Input<'a, T>,
        out: Sink<'a, T>,
    }
    struct Echo<T>(std::marker::PhantomData<T>);
    #[signal(name = "Echo")]
    impl<T: Value + Clone> Echo<T> {
        #[init]
        fn init() -> Result<Self, BuildError> {
            Ok(Self(std::marker::PhantomData))
        }
        #[on(change, cleanup)]
        fn echo(&mut self, io: EchoIo<'_, T>) {
            io.out.write_or_invalidate_noeq(io.input.get().cloned());
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Quotes>();
    registry.register_signal::<Echo<Touch>>();
    registry.register_signal::<Spread>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"q", "type":"Quotes"}, {"id":"echo", "type":"EchoTouch", "input":"q.touch"},
        {"id":"spread", "type":"Spread", "touch":"echo", "others":["echo"], "mid":"q.mid"}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99., 1.)],
        vec![FeedBookLevel::aggregate(101., 1.)],
    );
    graph.apply_feed_subscriptions(&mut feed);
    graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
    assert_eq!(graph.signal_value(&"spread".into()), Some(2.0.into()));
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
    #[derive(Choice, serde::Serialize)]
    enum Mode {
        Price,
    }
    #[derive(Params)]
    struct Source {
        #[param(default = Mode::Price)]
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

#[test]
fn custom_value_names_cannot_be_blank_or_shadow_python_types() {
    macro_rules! reject {
        ($name:literal) => {{
            #[derive(Default)]
            struct Reserved;
            impl Value for Reserved {
                const NAME: &'static str = $name;
            }
            #[derive(Io)]
            struct Ports<'a> {
                out: Output<'a, Reserved>,
            }
            #[derive(Default)]
            struct Source;
            #[signal(name = "Source")]
            impl Source {
                #[on(startup)]
                fn start(&mut self, io: Ports<'_>) {
                    io.out.write_noeq(Reserved);
                }
            }
            assert!(
                std::panic::catch_unwind(|| SignalRegistry::new().register_signal::<Source>())
                    .is_err()
            );
        }};
    }
    reject!("");
    reject!(" ");
    reject!("Number");
    reject!("Integer");
    reject!("Text");
    reject!("Signal");
    reject!("Param");
    reject!("Output");
}
