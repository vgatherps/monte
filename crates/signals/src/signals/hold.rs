//! `Hold` signal.
//!
//! Parameters:
//! - `input_signal`: signal id whose current value should be snapshotted.
//! - `update_signal`: numeric signal id that controls when to snapshot.
//!
//! Behavior:
//! - Depends on `input_signal` and `update_signal`.
//! - Starts invalid because no input value has been held yet.
//! - When `update_signal` is valid, finite, and nonzero, copies the current
//!   value of `input_signal` and marks itself valid.
//! - Keeps its previous value and validity when `update_signal` is zero or
//!   invalid.
//! - Becomes invalid if a triggered update occurs while `input_signal` is
//!   invalid.

use crate::prelude::*;

#[derive(Default)]
pub(crate) struct HoldSignal;

#[derive(Io)]
pub(crate) struct HoldIo<'a> {
    input_signal: Input<'a, SignalValue>,
    update_signal: Input<'a, f64>,
    held: Output<'a, SignalValue>,
}

/// Keep the latest value seen while the update signal is active.
#[signal(name = "Hold")]
impl HoldSignal {
    #[on(change, cleanup)]
    fn hold(&mut self, io: HoldIo<'_>) {
        if io.update_signal.active() {
            io.held.set_or_invalidate(io.input_signal.get().cloned());
        }
    }
}

#[cfg(test)]
mod tests {
    use monte_core::SignalId;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_notification, assert_signal_number_close, signal_config},
    };
    use monte_core::Side;
    use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};
    use serde_json::Value;

    #[test]
    fn holds_input_when_update_signal_is_nonzero() {
        let mut runtime = trade_price_runtime();

        assert!(!runtime.is_valid(&SignalId::from("Hold:last_trade_price")));

        let updates = apply_trade(&mut runtime, 1, Side::Buy, 10.25, 7.5);

        assert_notification(&updates, "TradeAttrImpulse:price", true, false);
        assert_notification(&updates, "TradeAttrImpulse:quantity", true, false);
        assert_notification(&updates, "Hold:last_trade_price", true, true);
        assert_signal_number_close(&runtime, "Hold:last_trade_price", 10.25);

        runtime.on_after_packet();
        assert_signal_number_close(&runtime, "Hold:last_trade_price", 10.25);
        assert!(runtime.is_valid(&SignalId::from("Hold:last_trade_price")));

        apply_trade(&mut runtime, 2, Side::Sell, 10.2, 3.0);
        assert_signal_number_close(&runtime, "Hold:last_trade_price", 10.2);
    }

    #[test]
    fn keeps_previous_value_when_update_signal_resets_to_zero() {
        let mut runtime = trade_price_runtime();

        apply_trade(&mut runtime, 1, Side::Buy, 10.25, 7.5);
        let updates = runtime.on_after_packet();

        assert!(
            updates
                .iter()
                .all(|notification| notification.id != SignalId::from("Hold:last_trade_price"))
        );
        assert_signal_number_close(&runtime, "Hold:last_trade_price", 10.25);
    }

    #[test]
    fn becomes_invalid_when_triggered_input_is_invalid() {
        let runtime = SignalGraph::from_configs(
            &[
                signal_config(
                    "Midpoint:input",
                    "Midpoint",
                    vec![("instrument", Value::String("EX.A".to_owned()))],
                ),
                signal_config(
                    "Constant:update",
                    "Constant",
                    vec![("value", Value::from(1.0))],
                ),
                signal_config(
                    "Hold:x",
                    "Hold",
                    vec![
                        ("input_signal", Value::String("Midpoint:input".to_owned())),
                        ("update_signal", Value::String("Constant:update".to_owned())),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        assert!(!runtime.is_valid(&SignalId::from("Hold:x")));
    }

    fn trade_price_runtime() -> SignalGraph {
        SignalGraph::from_configs(
            &[
                signal_config(
                    "TradeAttrImpulse:price",
                    "TradeAttrImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String("price".to_owned())),
                    ],
                ),
                signal_config(
                    "TradeAttrImpulse:quantity",
                    "TradeAttrImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String("quantity".to_owned())),
                    ],
                ),
                signal_config(
                    "Hold:last_trade_price",
                    "Hold",
                    vec![
                        (
                            "input_signal",
                            Value::String("TradeAttrImpulse:price".to_owned()),
                        ),
                        (
                            "update_signal",
                            Value::String("TradeAttrImpulse:quantity".to_owned()),
                        ),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap()
    }

    fn apply_trade(
        runtime: &mut SignalGraph,
        timestamp: u64,
        side: Side,
        price: f64,
        size: f64,
    ) -> Vec<crate::SignalNotification> {
        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(timestamp, side, price, size),
        ))
    }
}
