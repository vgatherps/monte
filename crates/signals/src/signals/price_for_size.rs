use super::book_price::{BookSide, DepthIo, depth_price};
use crate::prelude::*;

#[derive(Params)]
struct Settings {
    #[param(gt = 0)]
    target_qty: f64,
    #[param(default = true)]
    invalid_if_out_of_size: bool,
    #[param(min = 0)]
    max_depth_bps: Option<f64>,
    #[param(default = false)]
    exclude_own_orders: bool,
}

impl Settings {
    fn reach(&self) -> BookReach {
        BookReach::depth_price(1, self.max_depth_bps, self.exclude_own_orders)
    }

    fn price(
        &self,
        pricing: BookPricing<'_>,
        feed: &monte_feed::Feed,
        side: BookSide,
    ) -> Option<f64> {
        pricing.price_for_size(
            feed,
            side.side(),
            self.target_qty,
            self.invalid_if_out_of_size,
            self.max_depth_bps,
        )
    }
}

depth_price!(
    SidePriceForSizeSignal,
    "SidePriceForSize",
    "Execution price on one side for a base quantity.",
    Settings,
    side
);
depth_price!(
    MeanPriceForSizeSignal,
    "MeanPriceForSize",
    "Mean bid and ask execution price for a base quantity.",
    Settings
);

#[cfg(test)]
mod tests {
    use super::super::book_price::side_prices;
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{apply_book_from_levels, assert_signal_number_close, signal_config},
    };
    use monte_core::SignalId;
    use serde_json::Value;

    #[test]
    fn price_for_size_publishes_bid_ask_and_mean_fill_price() {
        let mut runtime = SignalGraph::from_configs(
            &[side_prices(
                "prices",
                "SidePriceForSize",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("target_qty", Value::from(7)),
                ],
            )]
            .concat(),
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
    fn price_for_size_outputs_have_independent_validity() {
        let mut runtime = SignalGraph::from_configs(
            &[side_prices(
                "prices",
                "SidePriceForSize",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("target_qty", Value::from(7)),
                ],
            )]
            .concat(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(9.0, 5.0), (8.0, 2.0)],
            vec![(10.0, 1.0)],
        );

        assert!(runtime.is_valid(&SignalId::from("prices_bid")));
        assert!(!runtime.is_valid(&SignalId::from("prices_ask")));
        assert!(!runtime.is_valid(&SignalId::from("prices_mean")));
    }

    #[test]
    fn price_for_size_can_use_outermost_price_when_out_of_size_is_allowed() {
        let mut runtime = SignalGraph::from_configs(
            &[side_prices(
                "prices",
                "SidePriceForSize",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("target_qty", Value::from(100)),
                    ("invalid_if_out_of_size", Value::Bool(false)),
                ],
            )]
            .concat(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(9.0, 5.0), (8.0, 2.0)],
            vec![(10.0, 1.0)],
        );

        assert_signal_number_close(&runtime, "prices_bid", 8.05);
        assert_signal_number_close(&runtime, "prices_ask", 10.0);
        assert_signal_number_close(&runtime, "prices_mean", 9.025);
        assert!(runtime.is_valid(&SignalId::from("prices_bid")));
        assert!(runtime.is_valid(&SignalId::from("prices_ask")));
        assert!(runtime.is_valid(&SignalId::from("prices_mean")));
    }

    #[test]
    fn price_for_size_rejects_invalid_parameters() {
        for (field, value, message) in [
            ("side", "mid", "must be one of bid, ask"),
            ("invalid_if_out_of_size", "false", "must be a boolean"),
        ] {
            let error = SignalGraph::from_configs(
                &[signal_config(
                    "depth",
                    "SidePriceForSize",
                    vec![
                        ("instrument", Value::from("EX.A")),
                        ("side", Value::from("bid")),
                        ("target_qty", Value::from(7)),
                        (field, Value::from(value)),
                    ],
                )],
                &SignalRegistry::with_builtins(),
            )
            .unwrap_err();

            assert_eq!(
                error,
                BuildError::InvalidField {
                    signal: Some(SignalId::from("depth")),
                    field: field.to_owned(),
                    message: message.to_owned(),
                }
            );
        }
    }

    #[test]
    fn price_for_size_max_depth_bps_ignores_far_levels() {
        // 0.5 units of real bids at 100 plus a stray 5-unit bid at 0.02.
        let mut runtime = SignalGraph::from_configs(
            &[
                side_prices(
                    "unbounded",
                    "SidePriceForSize",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_qty", Value::from(1)),
                    ],
                ),
                side_prices(
                    "limited",
                    "SidePriceForSize",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_qty", Value::from(1)),
                        ("invalid_if_out_of_size", Value::Bool(false)),
                        ("max_depth_bps", Value::from(50)),
                    ],
                ),
                side_prices(
                    "limited_strict",
                    "SidePriceForSize",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_qty", Value::from(1)),
                        ("max_depth_bps", Value::from(50)),
                    ],
                ),
                side_prices(
                    "limited_in_size",
                    "SidePriceForSize",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_qty", Value::from(0.4)),
                        ("max_depth_bps", Value::from(50)),
                    ],
                ),
                side_prices(
                    "limited_short_book",
                    "SidePriceForSize",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_qty", Value::from(20)),
                        ("invalid_if_out_of_size", Value::Bool(false)),
                        ("max_depth_bps", Value::from(50)),
                    ],
                ),
            ]
            .concat(),
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(100.0, 0.5), (0.02, 5.0)],
            vec![(101.0, 10.0)],
        );

        // The stray bid counts as depth, so the unbounded walk stays valid.
        assert_signal_number_close(&runtime, "unbounded_bid", 50.0 + 0.5 * 0.02);
        assert!(runtime.is_valid(&SignalId::from("unbounded_bid")));
        assert_signal_number_close(&runtime, "limited_bid", 50.0 + 0.5 * 99.5);
        assert!(!runtime.is_valid(&SignalId::from("limited_strict_bid")));
        assert_signal_number_close(&runtime, "limited_in_size_bid", 100.0);
        // The ask book ends inside the limit, so the shortfall uses its last level.
        assert_signal_number_close(&runtime, "limited_short_book_ask", 101.0);
    }

    #[test]
    fn price_for_size_rejects_negative_max_depth_bps() {
        let error = SignalGraph::from_configs(
            &[signal_config(
                "depth",
                "SidePriceForSize",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("side", Value::from("bid")),
                    ("target_qty", Value::from(7)),
                    ("max_depth_bps", Value::from(-1)),
                ],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap_err();

        assert_eq!(
            error,
            BuildError::InvalidField {
                signal: Some(SignalId::from("depth")),
                field: "max_depth_bps".to_owned(),
                message: "must be at least 0".to_owned(),
            }
        );
    }
}
