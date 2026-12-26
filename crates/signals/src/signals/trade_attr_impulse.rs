//! For each trade on `instrument`, emit `attr`: `side`, `price`, `quantity`
//! or `signed_quantity`. Buys have sign +1 and sells −1. The output starts
//! valid at zero and resets to zero after each packet.

use super::side_sign;
use crate::prelude::*;

pub(crate) struct TradeAttrImpulseSignal { instrument: InstrumentId }

#[derive(Io)]
pub(crate) struct TradeAttrIo<'a> {
    side: Output<'a, f64>,
    price: Output<'a, f64>,
    quantity: Output<'a, f64>,
    signed_quantity: Output<'a, f64>,
}

/// Emit an attribute of each trade.
#[signal(name = "TradeAttrImpulse", output = "attr")]
impl TradeAttrImpulseSignal {
    #[init]
    fn init(config: &SignalConfig) -> Result<Self, BuildError> {
        Ok(Self { instrument: required_string_param(config, "instrument")?.into() })
    }

    #[on(trade(instrument))]
    fn trade(&mut self, io: TradeAttrIo<'_>, event: &FeedTradeUpdate<'_>) {
        let side = side_sign(event.update.side);
        io.side.emit(side);
        io.price.emit(event.update.price);
        io.quantity.emit(event.update.size);
        io.signed_quantity.emit(side * event.update.size);
    }

    #[on(startup, after_packet)]
    fn reset(&mut self, io: TradeAttrIo<'_>) {
        io.side.set(0.0);
        io.price.set(0.0);
        io.quantity.set(0.0);
        io.signed_quantity.set(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_core::{Side, SignalId};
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
