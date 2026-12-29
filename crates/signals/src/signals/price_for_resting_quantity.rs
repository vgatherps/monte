use super::book_price::{BookSide, DepthIo};
use crate::prelude::*;

#[derive(Params)]
pub(crate) struct SidePriceForRestingQuantitySignal {
    instrument: InstrumentId,
    side: BookSide,
    #[param(min = 0)]
    max_depth_bps: f64,
    #[param(default = 1, gt = 0)]
    levels: usize,
    #[param(gt = 0)]
    max_size: Option<f64>,
    #[param(default = false)]
    exclude_own_orders: bool,
}

/// Execution price on one side for the quantity resting on the opposite side.
#[signal(name = "SidePriceForRestingQuantity", params = Self)]
impl SidePriceForRestingQuantitySignal {
    #[on(book(instrument, BookReach::depth_price(self.levels, Some(self.max_depth_bps), self.exclude_own_orders)))]
    fn update(&mut self, io: DepthIo<'_>, event: &FeedBookUpdate<'_>) {
        self.price(io, event.feed);
    }

    #[on(own_orders(instrument, self.exclude_own_orders.then_some([0, 0])))]
    fn orders(&mut self, io: DepthIo<'_>, event: &OwnOrdersUpdate<'_>) {
        if let Some(feed) = event.feed { self.price(io, feed); }
    }

    fn price(&self, io: DepthIo<'_>, feed: &monte_feed::Feed) {
        let price = io.pricing.excluding_own_orders(self.exclude_own_orders).price_for_resting_quantity(
            feed, self.side.opposite(), self.levels, self.max_size, self.max_depth_bps,
        );
        io.price.write_or_invalidate(price);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::book_price::side_prices;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{apply_book_from_levels, assert_signal_number_close, signal_config},
    };
    use monte_core::SignalId;
    use serde_json::Value;

    #[test]
    fn price_for_resting_quantity_requires_max_depth_bps() {
        let error = SignalGraph::from_configs(
            &[signal_config(
                "depth",
                "SidePriceForRestingQuantity",
                vec![("instrument", Value::String("EX.A".to_owned())), ("side", Value::from("bid"))],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap_err();

        assert_eq!(
            error,
            BuildError::MissingField {
                signal: Some(SignalId::from("depth")),
                field: "max_depth_bps".to_owned(),
            }
        );
    }

    #[test]
    fn price_for_resting_quantity_defaults_to_inside_level_mean() {
        let mut runtime = SignalGraph::from_configs(
            &[side_prices(
                "depth",
                "SidePriceForRestingQuantity",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("max_depth_bps", Value::from(10_000)),
                ],
            )].concat(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(9.0, 5.0), (8.0, 2.0)],
            vec![(10.0, 5.0), (11.0, 2.0)],
        );

        assert_signal_number_close(&runtime, "depth_mean", 9.5);
        assert!(runtime.is_valid(&SignalId::from("depth_mean")));
    }

    #[test]
    fn price_for_resting_quantity_publishes_bid_ask_and_mean_price() {
        let mut runtime = SignalGraph::from_configs(
            &[
                side_prices(
                    "prices",
                    "SidePriceForRestingQuantity",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("levels", Value::from(2)),
                        ("max_depth_bps", Value::from(10_000)),
                    ],
                ),
            ].concat(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(9.0, 5.0), (8.0, 2.0)],
            vec![(10.0, 5.0), (11.0, 2.0)],
        );

        assert_signal_number_close(&runtime, "prices_bid", 61.0 / 7.0);
        assert_signal_number_close(&runtime, "prices_ask", 72.0 / 7.0);
        assert_signal_number_close(&runtime, "prices_mean", 133.0 / 14.0);
    }

    #[test]
    fn price_for_resting_quantity_outputs_require_relevant_depth() {
        let mut runtime = SignalGraph::from_configs(
            &[
                side_prices(
                    "prices",
                    "SidePriceForRestingQuantity",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("levels", Value::from(2)),
                        ("max_depth_bps", Value::from(10_000)),
                    ],
                ),
            ].concat(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(9.0, 5.0), (8.0, 2.0)],
            vec![(10.0, 7.0)],
        );

        assert!(!runtime.is_valid(&SignalId::from("prices_bid")));
        assert!(runtime.is_valid(&SignalId::from("prices_ask")));
        assert!(!runtime.is_valid(&SignalId::from("prices_mean")));
    }

    #[test]
    fn price_for_resting_quantity_caps_resting_size() {
        let mut runtime = SignalGraph::from_configs(
            &[side_prices(
                "prices",
                "SidePriceForRestingQuantity",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("max_depth_bps", Value::from(10_000)),
                    ("max_size", Value::from(6)),
                ],
            )].concat(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(100.0, 10.0)],
            vec![(101.0, 5.0), (103.0, 20.0)],
        );

        assert_signal_number_close(&runtime, "prices_ask", 608.0 / 6.0);
        assert!(runtime.is_valid(&SignalId::from("prices_ask")));
    }

    #[test]
    fn price_for_resting_quantity_uses_depth_cap_before_far_levels() {
        let mut runtime = SignalGraph::from_configs(
            &[
                side_prices(
                    "prices",
                    "SidePriceForRestingQuantity",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("max_depth_bps", Value::from(100)),
                    ],
                ),
                side_prices(
                    "prices_other",
                    "SidePriceForRestingQuantity",
                    vec![
                        ("instrument", Value::String("EX.B".to_owned())),
                        ("max_depth_bps", Value::from(100)),
                    ],
                ),
            ].concat(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(100.0, 10.0)],
            vec![(100.5, 2.0), (102.0, 20.0)],
        );
        apply_book_from_levels(
            &mut runtime,
            "EX.B",
            vec![(99.5, 2.0), (98.0, 20.0)],
            vec![(100.0, 10.0)],
        );

        assert_signal_number_close(&runtime, "prices_ask", 100.9);
        assert_signal_number_close(&runtime, "prices_other_bid", 99.1);
    }

    #[test]
    fn price_for_resting_quantity_uses_depth_cap_when_opposite_side_runs_out() {
        let mut runtime = SignalGraph::from_configs(
            &[side_prices(
                "prices",
                "SidePriceForRestingQuantity",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("max_depth_bps", Value::from(100)),
                ],
            )].concat(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(100.0, 10.0)],
            vec![(100.5, 2.0)],
        );

        assert_signal_number_close(&runtime, "prices_ask", 100.9);
        assert!(runtime.is_valid(&SignalId::from("prices_ask")));
    }

    #[test]
    fn price_for_resting_quantity_rejects_zero_levels() {
        let error = SignalGraph::from_configs(
            &[signal_config(
                "depth",
                "SidePriceForRestingQuantity",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())), ("side", Value::from("bid")),
                    ("max_depth_bps", Value::from(25)),
                    ("levels", Value::from(0)),
                ],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap_err();

        assert_eq!(
            error,
            BuildError::InvalidField {
                signal: Some(SignalId::from("depth")),
                field: "levels".to_owned(),
                message: "must be greater than 0".to_owned(),
            }
        );
    }
}
