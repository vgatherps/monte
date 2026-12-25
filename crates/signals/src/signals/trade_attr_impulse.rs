//! `TradeAttrImpulse` signal.
//!
//! Parameters:
//! - `instrument`: feed instrument to observe.
//! - `attr`: one of `side`, `price`, `quantity`, or `signed_quantity`.
//!
//! Behavior:
//! - Subscribes to trade updates for `instrument`.
//! - On each subscribed trade update, emits the selected trade attribute.
//! - `side` emits `+1` for buys and `-1` for sells.
//! - `quantity` emits the trade size.
//! - `signed_quantity` emits trade size multiplied by the side sign.
//! - Starts valid at `0.0`.
//! - Behaves as an impulse: after downstream packet consumers have observed a
//!   trade value, the after-packet callback resets the value to `0.0`.

use crate::prelude::*;
use monte_core::Side;

#[derive(Clone, Copy)]
pub(crate) enum TradeAttrImpulseKind {
    Side,
    Price,
    Quantity,
    SignedQuantity,
}

#[derive(Signal)]
pub(crate) struct TradeAttrImpulseSignal {
    #[output(initial = 0.0)]
    value: Output<f64>,
    instrument: InstrumentId,
    attr: TradeAttrImpulseKind,
}

#[signal(name = "TradeAttrImpulse")]
impl TradeAttrImpulseSignal {
    #[init]
    fn init(config: &SignalConfig) -> Result<TradeAttrImpulseSignalFields, BuildError> {
        let attr = match required_string_param(config, "attr")?.as_str() {
            "side" => TradeAttrImpulseKind::Side,
            "price" => TradeAttrImpulseKind::Price,
            "quantity" => TradeAttrImpulseKind::Quantity,
            "signed_quantity" => TradeAttrImpulseKind::SignedQuantity,
            other => {
                return Err(BuildError::InvalidField {
                    signal: config.id.clone(),
                    field: "attr".into(),
                    message: format!("must be side, price, quantity, or signed_quantity, got {other}"),
                });
            }
        };
        Ok(TradeAttrImpulseSignalFields {
            instrument: required_string_param(config, "instrument")?.into(),
            attr,
        })
    }

    #[on(trade(instrument))]
    fn trade(&mut self, _: Io<'_>, event: &FeedTradeUpdate<'_>) {
        let side = side_sign(event.update.side);
        self.value.emit(match self.attr {
            TradeAttrImpulseKind::Side => side,
            TradeAttrImpulseKind::Price => event.update.price,
            TradeAttrImpulseKind::Quantity => event.update.size,
            TradeAttrImpulseKind::SignedQuantity => side * event.update.size,
        });
    }

    #[on(after_packet(updated))]
    fn reset(&mut self, _: Io<'_>) {
        self.value.set(0.0);
    }
}

fn side_sign(side: Side) -> f64 {
    match side {
        Side::Buy => 1.0,
        Side::Sell => -1.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_core::SignalId;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_notification, signal_config},
    };
    use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};
    use serde_json::Value;

    #[test]
    fn trade_attr_impulse_reads_trade_update_attrs() {
        let mut runtime = SignalGraph::from_configs(
            &[
                signal_config(
                    "TradeAttrImpulse:side",
                    "TradeAttrImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String("side".to_owned())),
                    ],
                ),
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
                    "TradeAttrImpulse:signed_quantity",
                    "TradeAttrImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String("signed_quantity".to_owned())),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        for id in [
            "TradeAttrImpulse:side",
            "TradeAttrImpulse:price",
            "TradeAttrImpulse:quantity",
            "TradeAttrImpulse:signed_quantity",
        ] {
            assert!(runtime.is_valid(&SignalId::from(id)));
            assert_eq!(
                runtime.signal_value(&SignalId::from(id)),
                Some(SignalValue::Number(0.0))
            );
        }

        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        let updates = runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(1, Side::Buy, 10.25, 7.5),
        ));

        assert_notification(&updates, "TradeAttrImpulse:side", true, false);
        assert_notification(&updates, "TradeAttrImpulse:price", true, false);
        assert_notification(&updates, "TradeAttrImpulse:quantity", true, false);
        assert_notification(&updates, "TradeAttrImpulse:signed_quantity", true, false);
        assert_eq!(
            runtime.signal_value(&SignalId::from("TradeAttrImpulse:side")),
            Some(SignalValue::Number(1.0))
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from("TradeAttrImpulse:price")),
            Some(SignalValue::Number(10.25))
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from("TradeAttrImpulse:quantity")),
            Some(SignalValue::Number(7.5))
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from("TradeAttrImpulse:signed_quantity")),
            Some(SignalValue::Number(7.5))
        );

        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(2, Side::Sell, 10.2, 3.0),
        ));

        assert_eq!(
            runtime.signal_value(&SignalId::from("TradeAttrImpulse:side")),
            Some(SignalValue::Number(-1.0))
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from("TradeAttrImpulse:signed_quantity")),
            Some(SignalValue::Number(-3.0))
        );
    }

    #[test]
    fn trade_attr_impulse_resets_after_packet_and_updates_dependencies() {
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
                    "LinearCombination:tai1",
                    "LinearCombination",
                    vec![
                        ("weights", Value::Array(vec![Value::from(1.0)])),
                        (
                            "signals",
                            Value::Array(vec![Value::String(
                                "TradeAttrImpulse:signed_quantity".to_owned(),
                            )]),
                        ),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        assert!(runtime.is_valid(&SignalId::from("TradeAttrImpulse:signed_quantity")));
        assert!(runtime.is_valid(&SignalId::from("LinearCombination:tai1")));
        assert_eq!(
            runtime.signal_value(&SignalId::from("TradeAttrImpulse:signed_quantity")),
            Some(SignalValue::Number(0.0))
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from("LinearCombination:tai1")),
            Some(SignalValue::Number(0.0))
        );

        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        let updates = runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(1, Side::Buy, 10.25, 7.5),
        ));

        assert_notification(&updates, "TradeAttrImpulse:signed_quantity", true, false);
        assert_notification(&updates, "LinearCombination:tai1", true, false);
        assert_eq!(
            runtime.signal_value(&SignalId::from("TradeAttrImpulse:signed_quantity")),
            Some(SignalValue::Number(7.5))
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from("LinearCombination:tai1")),
            Some(SignalValue::Number(7.5))
        );

        let updates = runtime.on_after_packet();

        assert_notification(&updates, "TradeAttrImpulse:signed_quantity", true, false);
        assert_notification(&updates, "LinearCombination:tai1", true, false);
        assert_eq!(
            runtime.signal_value(&SignalId::from("TradeAttrImpulse:signed_quantity")),
            Some(SignalValue::Number(0.0))
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from("LinearCombination:tai1")),
            Some(SignalValue::Number(0.0))
        );
        assert!(runtime.on_after_packet().is_empty());
    }

    #[test]
    fn trade_attr_impulse_notifies_on_repeated_values() {
        let mut runtime = SignalGraph::from_configs(
            &[signal_config(
                "TradeAttrImpulse:signed_quantity",
                "TradeAttrImpulse",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("attr", Value::String("signed_quantity".to_owned())),
                ],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        for timestamp in [1, 2] {
            let mut feed = Feed::new("EX.A");
            runtime.apply_feed_subscriptions(&mut feed);
            let updates = runtime.on_trade_update(&FeedTradeUpdate::new(
                &feed,
                TradeUpdate::new(timestamp, Side::Buy, 10.25, 7.5),
            ));

            assert_notification(&updates, "TradeAttrImpulse:signed_quantity", true, false);
            assert_eq!(
                runtime.signal_value(&SignalId::from("TradeAttrImpulse:signed_quantity")),
                Some(SignalValue::Number(7.5))
            );
        }
    }
}
