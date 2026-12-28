use crate::prelude::*;
use monte_core::Side;
use monte_feed::SideBook;

#[derive(Params)]
pub(crate) struct BookLevelSignal {
    instrument: InstrumentId,
    #[param(default = 0)]
    level: usize,
    #[param(default = false)]
    exclude_own_orders: bool,
}

#[derive(Io)]
pub(crate) struct LevelIo<'a> {
    orders: OwnOrders<'a>,
    bid_price: Output<'a, f64>,
    bid_quantity: Output<'a, f64>,
    ask_price: Output<'a, f64>,
    ask_quantity: Output<'a, f64>,
}

/// Price and quantity on both sides at one depth, best first.
#[signal(name = "BookLevel", params = Self)]
impl BookLevelSignal {
    #[on(book(instrument, BookReach::adjusted(self.level.saturating_add(1), self.exclude_own_orders)))]
    fn update(&mut self, io: LevelIo<'_>, event: &FeedBookUpdate<'_>) {
        if self.exclude_own_orders {
            self.adjusted(io, event.feed.instrument());
        } else {
            let bid = event.feed.buy_book().levels().get(self.level);
            let ask = event.feed.sell_book().levels().get(self.level);
            io.bid_price.set_or_invalidate(bid.map(|x| x.price));
            io.bid_quantity.set_or_invalidate(bid.map(|x| x.quantity()));
            io.ask_price.set_or_invalidate(ask.map(|x| x.price));
            io.ask_quantity.set_or_invalidate(ask.map(|x| x.quantity()));
        }
    }

    #[on(own_orders(instrument, self.exclude_own_orders.then_some([self.level.saturating_add(1); 2])))]
    fn adjusted(&mut self, io: LevelIo<'_>, instrument: &InstrumentId) {
        let bid = io.orders.level(instrument, Side::Buy, self.level);
        let ask = io.orders.level(instrument, Side::Sell, self.level);
        io.bid_price.set_or_invalidate(bid.map(|x| x.price));
        io.bid_quantity.set_or_invalidate(bid.map(|x| x.quantity));
        io.ask_price.set_or_invalidate(ask.map(|x| x.price));
        io.ask_quantity.set_or_invalidate(ask.map(|x| x.quantity));
    }
}

#[derive(Params)]
pub(crate) struct BookCurveSignal {
    instrument: InstrumentId,
    #[param(default = 0)]
    level: usize,
}

#[derive(Io)]
pub(crate) struct CurveIo<'a> {
    bid_near_price: Output<'a, f64>,
    bid_far_price: Output<'a, f64>,
    ask_near_price: Output<'a, f64>,
    ask_far_price: Output<'a, f64>,
}

/// AMM price ranges before fees at one book depth.
#[signal(name = "BookCurve", params = Self)]
impl BookCurveSignal {
    #[on(book(instrument, BookReach::levels(self.level.saturating_add(1))))]
    fn update(&mut self, io: CurveIo<'_>, event: &FeedBookUpdate<'_>) {
        self.publish(event.feed.buy_book(), io.bid_near_price, io.bid_far_price);
        self.publish(event.feed.sell_book(), io.ask_near_price, io.ask_far_price);
    }

    fn publish<const BUY: bool>(&self, book: &SideBook<BUY>, near: Output<'_, f64>, far: Output<'_, f64>) {
        let curve = book.levels().get(self.level).and_then(|level| book.curves().get(level.price));
        near.set_or_invalidate(curve.map(|x| x.near_price));
        far.set_or_invalidate(curve.map(|x| x.far_price));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        OwnRestingOrders, SignalGraph, SignalRegistry, SignalValue,
        test_support::{apply_book_from_levels, assert_notification, signal_config},
    };
    use monte_core::{InstrumentId, SignalId};
    use serde_json::json;

    #[test]
    fn only_amm_levels_have_a_curve() {
        use monte_feed::{BookCurves, BookUpdate, CurveRange, Feed, FeedBookLevel, LevelCurve};

        let mut graph = SignalGraph::from_configs(
            &[signal_config("pool", "BookCurve", vec![("instrument", json!("EX.A"))])],
            &SignalRegistry::with_builtins(),
        ).unwrap();
        let mut feed = Feed::from_levels("EX.A", vec![FeedBookLevel::aggregate(8., 1.)], vec![FeedBookLevel::aggregate(10., 2.)])
            .with_curves(Some(&BookCurves {
                bids: vec![LevelCurve { price: 8., curve: CurveRange::new(9., 8.1) }],
                asks: vec![LevelCurve { price: 10., curve: CurveRange::new(9., 9.9) }],
            }));
        graph.apply_feed_subscriptions(&mut feed);
        graph.on_book_update(&FeedBookUpdate::new(&feed, BookUpdate::new(1, Side::Buy, 8., 0., 1.)));
        for (id, price) in [("pool.bid_near_price", 9.), ("pool.bid_far_price", 8.1),
                             ("pool.ask_near_price", 9.), ("pool.ask_far_price", 9.9)] {
            assert_eq!(graph.signal_value(&id.into()), Some(SignalValue::Number(price)));
        }
        apply_book_from_levels(&mut graph, "EX.A", vec![(8., 1.)], vec![(10., 2.)]);
        assert!(!graph.is_valid(&"pool.bid_near_price".into()));
        assert!(!graph.is_valid(&"pool.ask_far_price".into()));
    }

    #[test]
    fn a_floating_point_level_is_not_a_book_depth() {
        let config = signal_config("book", "BookLevel", vec![("instrument", json!("EX.A")), ("level", json!(1.0))]);
        let error = SignalGraph::from_configs(&[config], &SignalRegistry::with_builtins()).unwrap_err();
        assert_eq!(error.to_string(), "signal book invalid field level: must be a non-negative integer");
    }

    #[test]
    fn each_side_is_valid_only_while_it_has_the_requested_depth() {
        let mut graph = SignalGraph::from_configs(
            &[signal_config("second", "BookLevel", vec![("instrument", json!("EX.A")), ("level", json!(1))])],
            &SignalRegistry::with_builtins(),
        ).unwrap();
        let updates = apply_book_from_levels(
            &mut graph, "EX.A", vec![(9., 5.), (8., 2.)], vec![(10., 7.)],
        );
        for (id, expected) in [("second.bid_price", 8.), ("second.bid_quantity", 2.)] {
            assert_notification(&updates, id, true, true);
            assert_eq!(graph.signal_value(&id.into()), Some(SignalValue::Number(expected)));
        }
        assert!(!graph.is_valid(&"second.ask_price".into()));
        assert!(!graph.is_valid(&"second.ask_quantity".into()));
    }

    fn excluding(id: &str, level: usize) -> monte_config::SignalConfig {
        signal_config(id, "BookLevel", vec![
            ("instrument", json!("EX.A")), ("level", json!(level)), ("exclude_own_orders", json!(true)),
        ])
    }

    #[test]
    fn levels_are_counted_without_our_orders() {
        let mut graph = SignalGraph::from_configs(
            &[
                excluding("top", 0),
                excluding("deep", 18),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let read = |graph: &SignalGraph, id: &str| {
            let id = SignalId::from(id);
            match graph.signal_value(&id) {
                Some(SignalValue::Number(value)) if graph.is_valid(&id) => Some(value),
                _ => None,
            }
        };
        let instrument = InstrumentId::from("EX.A");
        let bids = |best: f64| {
            let mut bids: Vec<_> = (0..20).map(|n| (100.0 - f64::from(n), 6.0)).collect();
            bids[0].1 = best;
            bids
        };

        // Alone on the best bid, we are not a level at all.
        graph.set_own_resting_orders(
            &instrument,
            OwnRestingOrders::from_orders([(Side::Buy, 100.0, 4.0)]),
        );
        apply_book_from_levels(&mut graph, "EX.A", bids(4.0), vec![(102.0, 2.0)]);
        assert_eq!(read(&graph, "top.bid_price"), Some(99.0));
        assert_eq!(read(&graph, "top.bid_quantity"), Some(6.0));
        assert_eq!(read(&graph, "deep.bid_price"), Some(81.0));

        // Sharing it, only our part comes off.
        apply_book_from_levels(&mut graph, "EX.A", bids(5.0), vec![(102.0, 2.0)]);
        assert_eq!(read(&graph, "top.bid_price"), Some(100.0));
        assert_eq!(read(&graph, "top.bid_quantity"), Some(1.0));

        // Cancelled, the level counts whole again, with no book update.
        graph.set_own_resting_orders(&instrument, OwnRestingOrders::default());
        assert_eq!(read(&graph, "top.bid_quantity"), Some(5.0));
    }

    #[test]
    fn deeper_subscribers_do_not_extend_the_own_order_cutoff() {
        let mut graph = SignalGraph::from_configs(
            &[
                excluding("second", 1),
                excluding("deep", 18),
                excluding("missing", usize::MAX),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let instrument = InstrumentId::from("EX.A");
        let second = SignalId::from("second.bid_price");
        let bids = (0..40).map(|i| (100.0 - f64::from(i), 1.0)).collect();
        apply_book_from_levels(&mut graph, "EX.A", bids, vec![(102.0, 1.0)]);
        assert!(!graph.is_valid(&SignalId::from("missing.bid_price")));

        // Keep the first bid external, then empty 15 or 16 consecutive levels.
        let orders = |n| {
            OwnRestingOrders::from_orders((1..=n).map(|i| (Side::Buy, 100.0 - f64::from(i), 1.0)))
        };
        graph.set_own_resting_orders(&instrument, orders(15));
        assert!(graph.is_valid(&second));
        assert_eq!(graph.signal_value(&second), Some(SignalValue::Number(84.0)));
        graph.set_own_resting_orders(&instrument, orders(16));
        assert!(!graph.is_valid(&second));
        graph.set_own_resting_orders(&instrument, OwnRestingOrders::default());
        assert!(graph.is_valid(&second));
        assert_eq!(graph.signal_value(&second), Some(SignalValue::Number(99.0)));
    }

    #[test]
    fn direct_readers_skip_adjusted_books_and_retain_values_while_invalid() {
        let instrument = ("instrument", json!("EX.A"));
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config("Midpoint:m", "Midpoint", vec![instrument.clone()]),
                signal_config("Microprice:m", "Microprice", vec![instrument.clone()]),
                signal_config("top", "BookLevel", vec![instrument]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        assert!(graph.context.adjusted_books.is_empty());
        let update = |graph: &mut SignalGraph, bids| {
            apply_book_from_levels(graph, "EX.A", bids, vec![(102., 1.)])
        };
        let bids = || vec![(100., 1.)];
        update(&mut graph, bids());
        let invalidated = update(&mut graph, vec![]);
        assert!(update(&mut graph, vec![]).is_empty());
        for (id, value) in [
            ("Midpoint:m", 101.),
            ("Microprice:m", 101.),
            ("top.bid_price", 100.),
        ] {
            assert_notification(&invalidated, id, false, true);
            assert_eq!(
                graph.signal_value(&SignalId::from(id)),
                Some(SignalValue::Number(value))
            );
        }
        let restored = update(&mut graph, bids());
        for id in ["Midpoint:m", "Microprice:m", "top.bid_price"] {
            assert_notification(&restored, id, false, true);
        }
        assert!(update(&mut graph, bids()).is_empty());
    }
}
