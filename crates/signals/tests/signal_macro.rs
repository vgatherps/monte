use monte_config::SignalConfig;
use monte_core::{Side, SignalId};
use monte_feed::{Feed, FeedBookLevel, TradeUpdate};
use monte_signals::{SignalGraph, prelude::*};
use serde_json::json;

#[derive(Default)]
struct Pulse;

#[signal(name = "Pulse", params(instrument: InstrumentId), initial = 0.0)]
impl Pulse {
    #[on(book(instrument))]
    fn spread(event: &FeedBookUpdate<'_>) -> Out<f64> {
        match (event.feed.best_bid(), event.feed.best_ask()) {
            (Some(bid), Some(ask)) if bid.price > 0.0 && ask.price >= bid.price => {
                Set((ask.price - bid.price) / (0.5 * (bid.price + ask.price)) * 10_000.0)
            }
            _ => Invalid,
        }
    }

    #[on(trade(instrument))]
    fn fire(event: &FeedTradeUpdate<'_>) -> Emit<f64> {
        Emit(event.update.size)
    }

    #[on(after_packet(updated))]
    fn reset() -> Out<f64> {
        Set(0.0)
    }
}

#[derive(Default)]
struct Total;

#[signal(name = "Total")]
impl Total {
    #[on(change, cleanup)]
    fn total(extra: Option<Number>, terms: Numbers<'_>) -> Out<f64> {
        let extra = extra.and_then(Number::finite).unwrap_or(0.0);
        terms
            .iter()
            .try_fold(extra, |sum, n| Some(sum + n.finite()?))
            .into()
    }

    #[on(after_packet)]
    fn finish() -> Out<f64> {
        Set(-1.0)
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
