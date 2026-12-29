use monte_core::build_info::ExtensionBuildInfo;
use monte_signals::prelude::*;

/// Extension crate name and git commit stamped at build time by `build.rs`.
pub const EXTENSION_BUILD_INFO: ExtensionBuildInfo<'static> =
    ExtensionBuildInfo::new(env!("CARGO_PKG_NAME"), env!("EXTENSION_GIT_COMMIT"));

pub fn signal_registry() -> SignalRegistry {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<SpreadBps>();
    registry
}

#[derive(Params)]
struct SpreadBps {
    instrument: InstrumentId,
}

#[derive(Io)]
struct SpreadIo<'a> {
    spread: Output<'a, f64>,
}

/// Top-of-book spread in basis points relative to the midpoint.
#[signal(name = "SpreadBps", params = Self)]
impl SpreadBps {
    #[on(book(instrument))]
    fn update(&mut self, io: SpreadIo<'_>, event: &FeedBookUpdate<'_>) {
        match (event.feed.best_bid(), event.feed.best_ask()) {
            (Some(bid), Some(ask)) if bid.price > 0.0 && ask.price >= bid.price => {
                let mid = 0.5 * (bid.price + ask.price);
                io.spread.write((ask.price - bid.price) / mid * 10_000.0);
            }
            _ => io.spread.invalidate(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_feed::{Feed, FeedBookLevel};
    use monte_signals::SignalGraph;

    #[test]
    fn spread_invalidates_and_recovers_with_the_book() {
        let id = monte_core::SignalId::from("SpreadBps:test");
        let config = SignalConfig {
            id: Some(id.clone()),
            signal_type: Some("SpreadBps".into()),
            params: [("instrument".into(), "EX.A".into())].into_iter().collect(),
        };
        let mut graph = SignalGraph::from_configs(&[config], &signal_registry()).unwrap();
        assert!(!graph.is_valid(&id));

        for (bid, ask, expected) in [
            (99.0, Some(101.0), Some(200.0)),
            (99.0, None, None),
            (100.0, Some(100.0), Some(0.0)),
            (101.0, Some(100.0), None),
        ] {
            let level = |price| FeedBookLevel::aggregate(price, 1.0);
            let asks = ask.map(level).into_iter().collect::<Vec<_>>();
            let mut feed = Feed::from_levels("EX.A", vec![level(bid)], asks);
            graph.apply_feed_subscriptions(&mut feed);
            graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 1));
            let snapshot = graph.signal_snapshot(&id).unwrap();
            assert_eq!(
                snapshot.is_valid.then_some(snapshot.value),
                expected.map(SignalValue::Number)
            );
        }
    }
}
