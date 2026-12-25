use monte_core::{Side, SignalId};
use monte_feed::{Feed, FeedBookLevel, TradeUpdate};
use monte_signals::{SignalGraph, prelude::*};
use serde_json::json;

#[derive(Signal)]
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
    fn spread(&mut self, _: Io<'_>, event: &FeedBookUpdate<'_>) {
        match (event.feed.best_bid(), event.feed.best_ask()) {
            (Some(bid), Some(ask)) if bid.price > 0.0 && ask.price >= bid.price => {
                self.value.set((ask.price - bid.price) / (0.5 * (bid.price + ask.price)) * 10_000.0);
            }
            _ => self.value.invalidate(),
        }
    }

    #[on(trade(instrument))]
    fn fire(&mut self, _: Io<'_>, event: &FeedTradeUpdate<'_>) {
        self.value.emit(event.update.size);
    }

    #[on(after_packet(updated))]
    fn reset(&mut self, _: Io<'_>) {
        self.value.set(0.0);
    }
}

#[derive(Signal)]
struct Total {
    #[input]
    extra: Option<Input<f64>>,
    #[input]
    terms: Inputs<f64>,
    #[output]
    sum: Output<f64>,
}

#[signal(name = "Total")]
impl Total {
    #[on(change, cleanup)]
    fn total(&mut self, io: Io<'_>) {
        let extra = self.extra.as_ref().and_then(|x| x.get(io)).unwrap_or(0.0);
        let total = self.terms.iter(io).try_fold(extra, |sum, n| Some(sum + n?));
        self.sum.set_or_invalidate(total);
    }

    #[on(after_packet)]
    fn finish(&mut self, _: Io<'_>) {
        self.sum.set(-1.0);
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
