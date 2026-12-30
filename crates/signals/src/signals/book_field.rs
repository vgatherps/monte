use super::book_price::BookSide;
use crate::prelude::*;
use monte_feed::SideBook;

#[derive(Io)]
pub(crate) struct LevelIo<'a> {
    orders: OwnOrders<'a>,
    value: Output<'a, f64>,
}

// Pick the field at compile time: a price reader never asks for quantity.
macro_rules! level_signal {
    ($ty:ident, $name:literal, $description:literal, $field:ident, $read:expr) => {
        #[derive(Params)]
        pub(crate) struct $ty {
            instrument: InstrumentId,
            side: BookSide,
            #[param(default = 0)]
            level: usize,
            #[param(default = false)]
            exclude_own_orders: bool,
        }

        #[doc = $description]
        #[signal(name = $name, params = Self)]
        impl $ty {
            #[on(book(instrument, BookReach::adjusted(self.level.saturating_add(1), self.exclude_own_orders)))]
            fn update(&mut self, io: LevelIo<'_>, event: &FeedBookUpdate<'_>) {
                if self.exclude_own_orders {
                    return self.adjusted(io, event.feed.instrument());
                }
                let level = match self.side {
                    BookSide::Bid => event.feed.buy_book().levels().get(self.level),
                    BookSide::Ask => event.feed.sell_book().levels().get(self.level),
                };
                io.value.write_or_invalidate(level.map($read));
            }

            fn own_depth(&self) -> Option<[usize; 2]> {
                let depth = self.level.saturating_add(1);
                self.exclude_own_orders.then_some(match self.side {
                    BookSide::Bid => [depth, 0],
                    BookSide::Ask => [0, depth],
                })
            }

            #[on(own_orders(instrument, self.own_depth()))]
            fn orders(&mut self, io: LevelIo<'_>, event: &OwnOrdersUpdate<'_>) {
                self.adjusted(io, event.instrument);
            }

            fn adjusted(&self, io: LevelIo<'_>, instrument: &InstrumentId) {
                let level = io.orders.level(instrument, self.side.side(), self.level);
                io.value.write_or_invalidate(level.map(|x| x.$field));
            }
        }
    };
}

level_signal!(
    BookLevelPriceSignal,
    "BookLevelPrice",
    "Price at one book depth, best first.",
    price,
    |x| x.price
);
level_signal!(
    BookLevelQuantitySignal,
    "BookLevelQuantity",
    "Quantity at one book depth, best first.",
    quantity,
    |x| x.quantity()
);

#[derive(Io)]
pub(crate) struct CurveIo<'a> {
    value: Output<'a, f64>,
}

macro_rules! curve_signal {
    ($ty:ident, $name:literal, $description:literal, $field:ident) => {
        #[derive(Params)]
        pub(crate) struct $ty {
            instrument: InstrumentId,
            side: BookSide,
            #[param(default = 0)]
            level: usize,
        }

        #[doc = $description]
        #[signal(name = $name, params = Self)]
        impl $ty {
            #[on(book(instrument, BookReach::levels(self.level.saturating_add(1))))]
            fn update(&mut self, io: CurveIo<'_>, event: &FeedBookUpdate<'_>) {
                let value = match self.side {
                    BookSide::Bid => self.price(event.feed.buy_book()),
                    BookSide::Ask => self.price(event.feed.sell_book()),
                };
                io.value.write_or_invalidate(value);
            }

            fn price<const BUY: bool>(&self, book: &SideBook<BUY>) -> Option<f64> {
                let level = book.levels().get(self.level)?;
                Some(book.curves().get(level.price)?.$field)
            }
        }
    };
}

curve_signal!(
    BookCurveNearPriceSignal,
    "BookCurveNearPrice",
    "AMM price before fees at the start of a level.",
    near_price
);
curve_signal!(
    BookCurveFarPriceSignal,
    "BookCurveFarPrice",
    "AMM price before fees at the end of a level.",
    far_price
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        OwnRestingOrders, SignalGraph, SignalRegistry, SignalValue,
        test_support::{apply_book_from_levels, assert_notification, signal_config},
    };
    use monte_core::Side;
    use monte_core::{InstrumentId, SignalId};
    use serde_json::json;

    #[test]
    fn only_amm_levels_have_a_curve() {
        use monte_feed::{BookCurves, BookUpdate, CurveRange, Feed, FeedBookLevel, LevelCurve};

        let mut graph = SignalGraph::from_configs(
            &["bid", "ask"]
                .into_iter()
                .flat_map(|side| {
                    [
                        ("near_price", "BookCurveNearPrice"),
                        ("far_price", "BookCurveFarPrice"),
                    ]
                    .map(|(field, kind)| {
                        signal_config(
                            &format!("{side}_{field}"),
                            kind,
                            vec![("instrument", json!("EX.A")), ("side", json!(side))],
                        )
                    })
                })
                .collect::<Vec<_>>(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let mut feed = Feed::from_levels(
            "EX.A",
            vec![FeedBookLevel::aggregate(8., 1.)],
            vec![FeedBookLevel::aggregate(10., 2.)],
        )
        .with_curves(Some(&BookCurves {
            bids: vec![LevelCurve {
                price: 8.,
                curve: CurveRange::new(9., 8.1),
            }],
            asks: vec![LevelCurve {
                price: 10.,
                curve: CurveRange::new(9., 9.9),
            }],
        }));
        graph.apply_feed_subscriptions(&mut feed);
        graph.on_book_update(&FeedBookUpdate::new(
            &feed,
            BookUpdate::new(1, Side::Buy, 8., 0., 1.),
        ));
        for (id, price) in [
            ("bid_near_price", 9.),
            ("bid_far_price", 8.1),
            ("ask_near_price", 9.),
            ("ask_far_price", 9.9),
        ] {
            assert_eq!(
                graph.signal_value(&id.into()),
                Some(SignalValue::Number(price))
            );
        }
        apply_book_from_levels(&mut graph, "EX.A", vec![(8., 1.)], vec![(10., 2.)]);
        assert!(!graph.is_valid(&"bid_near_price".into()));
        assert!(!graph.is_valid(&"ask_far_price".into()));
    }

    #[test]
    fn a_floating_point_level_is_not_a_book_depth() {
        let config = signal_config(
            "book",
            "BookLevelPrice",
            vec![
                ("instrument", json!("EX.A")),
                ("side", json!("bid")),
                ("level", json!(1.0)),
            ],
        );
        let error =
            SignalGraph::from_configs(&[config], &SignalRegistry::with_builtins()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "signal book invalid field level: must be a non-negative integer"
        );
    }

    #[test]
    fn each_side_is_valid_only_while_it_has_the_requested_depth() {
        let mut graph = SignalGraph::from_configs(
            &["bid", "ask"]
                .into_iter()
                .flat_map(|side| {
                    [
                        ("price", "BookLevelPrice"),
                        ("quantity", "BookLevelQuantity"),
                    ]
                    .map(|(field, kind)| {
                        signal_config(
                            &format!("{side}_{field}"),
                            kind,
                            vec![
                                ("instrument", json!("EX.A")),
                                ("side", json!(side)),
                                ("level", json!(1)),
                            ],
                        )
                    })
                })
                .collect::<Vec<_>>(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let updates = apply_book_from_levels(
            &mut graph,
            "EX.A",
            vec![(9., 5.), (8., 2.)],
            vec![(10., 7.)],
        );
        assert_eq!(updates.len(), 2);
        for (id, expected) in [("bid_price", 8.), ("bid_quantity", 2.)] {
            assert_notification(&updates, id);
            assert_eq!(
                graph.signal_value(&id.into()),
                Some(SignalValue::Number(expected))
            );
        }
        assert!(!graph.is_valid(&"ask_price".into()));
        assert!(!graph.is_valid(&"ask_quantity".into()));
    }

    fn excluding(id: &str, kind: &str, level: usize) -> monte_config::SignalConfig {
        signal_config(
            id,
            kind,
            vec![
                ("instrument", json!("EX.A")),
                ("side", json!("bid")),
                ("level", json!(level)),
                ("exclude_own_orders", json!(true)),
            ],
        )
    }

    #[test]
    fn levels_are_counted_without_our_orders() {
        let mut graph = SignalGraph::from_configs(
            &[
                excluding("top_price", "BookLevelPrice", 0),
                excluding("top_quantity", "BookLevelQuantity", 0),
                excluding("deep_price", "BookLevelPrice", 18),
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
            None,
        );
        apply_book_from_levels(&mut graph, "EX.A", bids(4.0), vec![(102.0, 2.0)]);
        assert_eq!(read(&graph, "top_price"), Some(99.0));
        assert_eq!(read(&graph, "top_quantity"), Some(6.0));
        assert_eq!(read(&graph, "deep_price"), Some(81.0));

        // Sharing it, only our part comes off.
        apply_book_from_levels(&mut graph, "EX.A", bids(5.0), vec![(102.0, 2.0)]);
        assert_eq!(read(&graph, "top_price"), Some(100.0));
        assert_eq!(read(&graph, "top_quantity"), Some(1.0));

        // Cancelled, the level counts whole again, with no book update.
        graph.set_own_resting_orders(&instrument, OwnRestingOrders::default(), None);
        assert_eq!(read(&graph, "top_quantity"), Some(5.0));
    }

    #[test]
    fn deeper_subscribers_do_not_extend_the_own_order_cutoff() {
        let mut graph = SignalGraph::from_configs(
            &[
                excluding("second_price", "BookLevelPrice", 1),
                excluding("deep_price", "BookLevelPrice", 18),
                excluding("missing_price", "BookLevelPrice", usize::MAX),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let instrument = InstrumentId::from("EX.A");
        let second = SignalId::from("second_price");
        let bids = (0..40).map(|i| (100.0 - f64::from(i), 1.0)).collect();
        apply_book_from_levels(&mut graph, "EX.A", bids, vec![(102.0, 1.0)]);
        assert!(!graph.is_valid(&SignalId::from("missing_price")));

        // Keep the first bid external, then empty 15 or 16 consecutive levels.
        let orders = |n| {
            OwnRestingOrders::from_orders((1..=n).map(|i| (Side::Buy, 100.0 - f64::from(i), 1.0)))
        };
        graph.set_own_resting_orders(&instrument, orders(15), None);
        assert!(graph.is_valid(&second));
        assert_eq!(graph.signal_value(&second), Some(SignalValue::Number(84.0)));
        graph.set_own_resting_orders(&instrument, orders(16), None);
        assert!(!graph.is_valid(&second));
        graph.set_own_resting_orders(&instrument, OwnRestingOrders::default(), None);
        assert!(graph.is_valid(&second));
        assert_eq!(graph.signal_value(&second), Some(SignalValue::Number(99.0)));
    }

    #[test]
    fn direct_readers_skip_adjusted_books_and_return_none_while_invalid() {
        let instrument = ("instrument", json!("EX.A"));
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config("Midpoint:m", "Midpoint", vec![instrument.clone()]),
                signal_config("Microprice:m", "Microprice", vec![instrument.clone()]),
                signal_config(
                    "top_price",
                    "BookLevelPrice",
                    vec![instrument, ("side", json!("bid"))],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        assert!(graph.engine.context.adjusted_books.is_empty());
        let update = |graph: &mut SignalGraph, bids| {
            apply_book_from_levels(graph, "EX.A", bids, vec![(102., 1.)])
        };
        let bids = || vec![(100., 1.)];
        update(&mut graph, bids());
        let invalidated = update(&mut graph, vec![]);
        assert!(update(&mut graph, vec![]).is_empty());
        for id in ["Midpoint:m", "Microprice:m", "top_price"] {
            assert_notification(&invalidated, id);
            assert_eq!(graph.signal(&id.into()), None);
        }
        let restored = update(&mut graph, bids());
        for id in ["Midpoint:m", "Microprice:m", "top_price"] {
            assert_notification(&restored, id);
        }
        assert!(update(&mut graph, bids()).is_empty());
    }
}
