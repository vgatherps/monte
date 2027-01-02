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

use crate::prelude::*;
#[cfg(test)]
use monte_core::SignalId;

pub(crate) struct CondSignal<T>(std::marker::PhantomData<T>);

impl<T> Default for CondSignal<T> {
    fn default() -> Self {
        Self(std::marker::PhantomData)
    }
}

#[derive(Io)]
pub(crate) struct CondIo<'a, T: PortValue> {
    condition: Input<'a, f64>,
    signal_if_true: Input<'a, T>,
    signal_if_false: Input<'a, T>,
    result: Output<'a, T>,
}

/// Select between two signals based on a condition signal.
#[signal(name = "Cond")]
impl<T: PortValue + PartialEq> CondSignal<T> {
    #[on(change, cleanup)]
    fn select(&mut self, io: CondIo<'_, T>) {
        io.result
            .write_or_invalidate(io.condition.get().and_then(|condition| {
                if condition != 0.0 {
                    io.signal_if_true
                } else {
                    io.signal_if_false
                }
                .cloned()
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
    fn selected_timestamp_keeps_nanosecond_precision() {
        let configs =
            serde_json::from_value::<Vec<monte_config::SignalConfig>>(serde_json::json!([
                {"id":"time","type":"Now"},
                {"id":"prev","type":"PreviousPacketInteger","input_signal":"time"},
                {"id":"condition","type":"ToNumber","input":"time"},
                {"id":"selected","type":"CondInteger","condition":"condition",
                 "signal_if_true":"time","signal_if_false":"prev"},
                {"id":"number","type":"ToNumber","input":"selected"}
            ]))
            .unwrap();
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let ns = 1_792_421_221_000_000_123;
        graph.set_now_ns(ns);
        assert_eq!(
            graph.signal_value(&"selected".into()),
            Some(crate::SignalValue::Integer(ns.into()))
        );
        assert_eq!(
            graph.signal_value(&"number".into()),
            Some((ns as f64).into())
        );
    }

    #[test]
    fn invalid_condition_hides_the_last_integer_and_text() {
        use crate::test_support::{apply_book, apply_book_from_levels};
        use monte_feed::{BlockchainAttrs, BookUpdate, FeedBookUpdate};

        let mut configs = vec![
            signal_config("gate", "Midpoint", vec![("instrument", "EX.A".into())]),
            signal_config("chain", "Blockchain", vec![("instrument", "EX.B".into())]),
        ];
        for (id, kind, input) in [
            ("block", "CondInteger", "chain.block_number"),
            ("hash", "CondText", "chain.transaction_hash"),
        ] {
            configs.push(signal_config(
                id,
                kind,
                vec![
                    ("condition", "gate".into()),
                    ("signal_if_true", input.into()),
                    ("signal_if_false", input.into()),
                ],
            ));
        }
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let mut feed = Feed::new("EX.B");
        graph.apply_feed_subscriptions(&mut feed);
        let update = BookUpdate::new(1, Side::Buy, 9., 0., 1.)
            .with_blockchain_attrs(BlockchainAttrs::new(77, 12, 34).with_transaction_hash("0xabc"));
        feed.apply_book_update(&update);
        graph.on_book_update(&FeedBookUpdate::new(&feed, update));
        apply_book(&mut graph, "EX.A", 10., 12.);
        assert_eq!(
            graph.signal_value(&"block".into()),
            Some(SignalValue::Integer(77))
        );
        assert_eq!(
            graph.signal_value(&"hash".into()),
            Some(SignalValue::Text("0xabc".into()))
        );

        apply_book_from_levels(&mut graph, "EX.A", vec![], vec![]);
        for id in ["block", "hash"] {
            assert_eq!(graph.signal_value(&id.into()), None);
        }
    }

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

        assert_notification(&updates, "Cond:is_trade");
        assert_eq!(
            runtime.signal_value(&SignalId::from("Cond:is_trade")),
            Some(SignalValue::Number(1.0))
        );

        let updates = runtime.on_after_packet();

        assert_notification(&updates, "Cond:is_trade");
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

        assert_notification(&updates, "Cond:maybe_selected");
        assert!(runtime.is_valid(&SignalId::from("Cond:maybe_selected")));
        assert_eq!(
            runtime.signal_value(&SignalId::from("Cond:maybe_selected")),
            Some(SignalValue::Number(7.0))
        );

        let updates = runtime.on_after_packet();

        assert_notification(&updates, "Cond:maybe_selected");
        assert_eq!(
            runtime.signal_value(&SignalId::from("Cond:maybe_selected")),
            None
        );
    }
}
