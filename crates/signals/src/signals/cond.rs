//! `Cond` signal.
//!
//! Parameters:
//! - `condition`: signal id whose numeric value is compared to zero.
//! - `signal_if_true`: signal id to emit when `condition != 0.0`.
//! - `signal_if_false`: signal id to emit when `condition == 0.0`.
//!
//! Behavior:
//! - Depends on `condition`, `signal_if_true`, and `signal_if_false`.
//! - Recomputes whenever any dependency value or validity changes.
//! - Emits `signal_if_true` when `condition` is nonzero, otherwise emits
//!   `signal_if_false`.
//! - Is valid only when `condition` is valid and finite, and the selected
//!   branch is valid (and finite if numeric).
//! - Recomputes during after-packet cleanup when any dependency changes during
//!   that phase.

#[cfg(test)]
use monte_core::SignalId;
use crate::prelude::*;

#[derive(Default)]
pub(crate) struct CondSignal;

#[derive(Io)]
pub(crate) struct CondIo<'a> {
    condition: Input<'a, f64>,
    signal_if_true: Input<'a, f64>,
    signal_if_false: Input<'a, f64>,
    result: Output<'a, f64>,
}

/// Select between two signals based on a condition signal.
#[signal(name = "Cond")]
impl CondSignal {
    #[on(change, cleanup)]
    fn select(&mut self, io: CondIo<'_>) {
        io.result.set_or_invalidate(io.condition.get().and_then(|condition| {
            if condition != 0.0 { io.signal_if_true.get() } else { io.signal_if_false.get() }
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_notification, signal_config},
    };
    use monte_core::Side;
    use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};
    use serde_json::Value;

    #[test]
    fn cond_selects_branch_from_nonzero_condition() {
        let mut runtime = SignalGraph::from_configs(
            &[
                signal_config(
                    "TradeAttrImpulse:signed_quantity",
                    "TradeAttrImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String("signed_quantity".to_owned())),
                    ],
                ),
                signal_config(
                    "Constant:true",
                    "Constant",
                    vec![("value", Value::from(1.0))],
                ),
                signal_config(
                    "Constant:false",
                    "Constant",
                    vec![("value", Value::from(0.0))],
                ),
                signal_config(
                    "Cond:is_trade",
                    "Cond",
                    vec![
                        (
                            "condition",
                            Value::String("TradeAttrImpulse:signed_quantity".to_owned()),
                        ),
                        ("signal_if_true", Value::String("Constant:true".to_owned())),
                        (
                            "signal_if_false",
                            Value::String("Constant:false".to_owned()),
                        ),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        assert!(runtime.is_valid(&SignalId::from("Cond:is_trade")));
        assert_eq!(
            runtime.signal_value(&SignalId::from("Cond:is_trade")),
            Some(SignalValue::Number(0.0))
        );

        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        let updates = runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(1, Side::Buy, 10.25, 7.5),
        ));

        assert_notification(&updates, "Cond:is_trade", true, false);
        assert_eq!(
            runtime.signal_value(&SignalId::from("Cond:is_trade")),
            Some(SignalValue::Number(1.0))
        );

        let updates = runtime.on_after_packet();

        assert_notification(&updates, "Cond:is_trade", true, false);
        assert_eq!(
            runtime.signal_value(&SignalId::from("Cond:is_trade")),
            Some(SignalValue::Number(0.0))
        );
    }

    #[test]
    fn cond_validity_follows_selected_branch() {
        let mut runtime = SignalGraph::from_configs(
            &[
                signal_config(
                    "TradeAttrImpulse:signed_quantity",
                    "TradeAttrImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String("signed_quantity".to_owned())),
                    ],
                ),
                signal_config(
                    "Constant:selected",
                    "Constant",
                    vec![("value", Value::from(7.0))],
                ),
                signal_config("Invalid:none", "Invalid", vec![]),
                signal_config(
                    "Cond:maybe_selected",
                    "Cond",
                    vec![
                        (
                            "condition",
                            Value::String("TradeAttrImpulse:signed_quantity".to_owned()),
                        ),
                        (
                            "signal_if_true",
                            Value::String("Constant:selected".to_owned()),
                        ),
                        ("signal_if_false", Value::String("Invalid:none".to_owned())),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        assert!(!runtime.is_valid(&SignalId::from("Cond:maybe_selected")));

        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        let updates = runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(1, Side::Buy, 10.25, 7.5),
        ));

        assert_notification(&updates, "Cond:maybe_selected", true, true);
        assert!(runtime.is_valid(&SignalId::from("Cond:maybe_selected")));
        assert_eq!(
            runtime.signal_value(&SignalId::from("Cond:maybe_selected")),
            Some(SignalValue::Number(7.0))
        );

        let updates = runtime.on_after_packet();

        assert_notification(&updates, "Cond:maybe_selected", false, true);
        assert!(!runtime.is_valid(&SignalId::from("Cond:maybe_selected")));
        assert_eq!(
            runtime.signal_value(&SignalId::from("Cond:maybe_selected")),
            Some(SignalValue::Number(7.0))
        );
    }
}
