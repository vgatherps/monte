use super::book_price::PriceIo;
use crate::prelude::*;
use monte_core::Side;

#[derive(Params)]
pub(crate) struct PricesForNotionalSignal {
    instrument: InstrumentId,
    #[param(gt = 0)]
    target_notional: f64,
    #[param(default = true)]
    invalid_if_out_of_size: bool,
    #[param(min = 0)]
    max_depth_bps: Option<f64>,
}

/// Bid, ask and mean execution prices for a quote notional.
#[signal(name = "PricesForNotional", params = Self)]
impl PricesForNotionalSignal {
    #[on(book(instrument, BookReach::bps(self.max_depth_bps)))]
    fn update(&mut self, io: PriceIo<'_>, event: &FeedBookUpdate<'_>) {
        let pricing = io.pricing;
        let price = |side| pricing.price_for_notional(
            event.feed, side, self.target_notional, self.invalid_if_out_of_size, self.max_depth_bps,
        );
        io.publish(price(Side::Buy), price(Side::Sell));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{apply_book_from_levels, assert_signal_number_close, signal_config},
    };
    use monte_core::SignalId;
    use serde_json::Value;

    #[test]
    fn price_for_notional_publishes_bid_ask_and_mean_fill_price() {
        let mut runtime = SignalGraph::from_configs(
            &[
                signal_config(
                    "prices",
                    "PricesForNotional",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_notional", Value::from(60)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(9.0, 5.0), (8.0, 2.0)],
            vec![(10.0, 5.0), (11.0, 2.0)],
        );

        assert_signal_number_close(&runtime, "prices.bid", 96.0 / 11.0);
        assert_signal_number_close(&runtime, "prices.ask", 132.0 / 13.0);
        assert_signal_number_close(&runtime, "prices.mean", 1350.0 / 143.0);
    }

    #[test]
    fn price_for_notional_outputs_have_independent_validity() {
        let mut runtime = SignalGraph::from_configs(
            &[
                signal_config(
                    "prices",
                    "PricesForNotional",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_notional", Value::from(60)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(9.0, 5.0), (8.0, 2.0)],
            vec![(10.0, 1.0)],
        );

        assert!(runtime.is_valid(&SignalId::from("prices.bid")));
        assert!(!runtime.is_valid(&SignalId::from("prices.ask")));
        assert!(!runtime.is_valid(&SignalId::from("prices.mean")));
    }

    #[test]
    fn price_for_notional_can_use_outermost_price_when_out_of_size_is_allowed() {
        let mut runtime = SignalGraph::from_configs(
            &[
                signal_config(
                    "prices",
                    "PricesForNotional",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_notional", Value::from(1000)),
                        ("invalid_if_out_of_size", Value::Bool(false)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(9.0, 5.0), (8.0, 2.0)],
            vec![(10.0, 1.0)],
        );

        assert_signal_number_close(&runtime, "prices.bid", 1600.0 / 199.0);
        assert_signal_number_close(&runtime, "prices.ask", 10.0);
        assert_signal_number_close(&runtime, "prices.mean", 1795.0 / 199.0);
        assert!(runtime.is_valid(&SignalId::from("prices.bid")));
        assert!(runtime.is_valid(&SignalId::from("prices.ask")));
        assert!(runtime.is_valid(&SignalId::from("prices.mean")));
    }

    #[test]
    fn price_for_notional_rejects_non_positive_target() {
        let error = SignalGraph::from_configs(
            &[signal_config(
                "depth",
                "PricesForNotional",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("target_notional", Value::from(0)),
                ],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap_err();

        assert_eq!(
            error,
            BuildError::InvalidField {
                signal: Some(SignalId::from("depth")),
                field: "target_notional".to_owned(),
                message: "must be greater than 0".to_owned(),
            }
        );
    }

    #[test]
    fn price_for_notional_max_depth_bps_ignores_far_levels() {
        // $500 of real bids at 100 plus a stray 5-unit bid at 0.02.
        let mut runtime = SignalGraph::from_configs(
            &[
                signal_config(
                    "unbounded",
                    "PricesForNotional",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_notional", Value::from(1000)),
                        ("invalid_if_out_of_size", Value::Bool(false)),
                    ],
                ),
                signal_config(
                    "limited",
                    "PricesForNotional",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_notional", Value::from(1000)),
                        ("invalid_if_out_of_size", Value::Bool(false)),
                        ("max_depth_bps", Value::from(50)),
                    ],
                ),
                signal_config(
                    "limited_strict",
                    "PricesForNotional",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_notional", Value::from(1000)),
                        ("max_depth_bps", Value::from(50)),
                    ],
                ),
                signal_config(
                    "limited_in_size",
                    "PricesForNotional",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_notional", Value::from(400)),
                        ("max_depth_bps", Value::from(50)),
                    ],
                ),
                signal_config(
                    "limited_short_book",
                    "PricesForNotional",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("target_notional", Value::from(2000)),
                        ("invalid_if_out_of_size", Value::Bool(false)),
                        ("max_depth_bps", Value::from(50)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(100.0, 5.0), (0.02, 5.0)],
            vec![(101.0, 10.0)],
        );

        let stray_notional = 0.02 * 5.0;
        let unbounded_qty = 10.0 + (1000.0 - 500.0 - stray_notional) / 0.02;
        assert_signal_number_close(
            &runtime,
            "unbounded.bid",
            1000.0 / unbounded_qty,
        );
        assert_signal_number_close(
            &runtime,
            "limited.bid",
            1000.0 / (5.0 + 500.0 / 99.5),
        );
        assert!(!runtime.is_valid(&SignalId::from("limited_strict.bid")));
        assert_signal_number_close(&runtime, "limited_in_size.bid", 100.0);
        assert!(runtime.is_valid(&SignalId::from("limited_in_size.bid")));
        // The ask book ends inside the limit, so the shortfall uses its last level.
        assert_signal_number_close(&runtime, "limited_short_book.ask", 101.0);
    }

    #[test]
    fn price_for_notional_rejects_negative_max_depth_bps() {
        let error = SignalGraph::from_configs(
            &[signal_config(
                "depth",
                "PricesForNotional",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("target_notional", Value::from(1000)),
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
