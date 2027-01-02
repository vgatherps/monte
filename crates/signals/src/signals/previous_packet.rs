use crate::prelude::*;

pub struct PreviousPacket<T> {
    // No capture leaves the last output alone. A captured invalid input clears it.
    pending: Option<Option<T>>,
}

impl<T> Default for PreviousPacket<T> {
    fn default() -> Self {
        Self { pending: None }
    }
}

#[derive(Io)]
pub struct PreviousPacketIo<'a, T: PortValue> {
    input_signal: Input<'a, T>,
    after: AfterPacket<'a>,
    previous: Output<'a, T>,
}

/// Read the input's packet-final value one packet later.
#[signal(name = "PreviousPacket")]
impl<T: PortValue + PartialEq> PreviousPacket<T> {
    #[on(change, ignore_cleanup, before_end_of_packet)]
    fn capture(&mut self, io: PreviousPacketIo<'_, T>) {
        if io.previous.matches(io.input_signal) {
            self.pending = None;
        } else {
            self.pending = Some(io.input_signal.cloned());
            io.after.schedule();
        }
    }

    #[on(after_packet)]
    fn publish(&mut self, io: PreviousPacketIo<'_, T>) {
        if let Some(value) = self.pending.take() {
            io.previous.write_or_invalidate(value);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_notification, assert_signal_number_close, signal_config},
    };
    use monte_core::{Side, SignalId};
    use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};
    use serde_json::Value;

    #[test]
    fn exposes_packet_final_value_after_packet_cleanup() {
        let mut runtime = trade_packet_runtime();

        assert!(!runtime.is_valid(&SignalId::from("PreviousPacket:quantity")));

        apply_trade(&mut runtime, 1, 2.0);
        assert_signal_number_close(&runtime, "TradePacketAccumulatorImpulse:quantity", 2.0);
        assert!(!runtime.is_valid(&SignalId::from("PreviousPacket:quantity")));

        assert!(runtime.on_before_end_of_packet().is_empty());
        assert!(!runtime.is_valid(&SignalId::from("PreviousPacket:quantity")));

        let updates = runtime.on_after_packet();
        assert_notification(&updates, "PreviousPacket:quantity");
        assert_signal_number_close(&runtime, "TradePacketAccumulatorImpulse:quantity", 0.0);
        assert_signal_number_close(&runtime, "PreviousPacket:quantity", 2.0);

        apply_trade(&mut runtime, 2, 5.0);
        assert_signal_number_close(&runtime, "TradePacketAccumulatorImpulse:quantity", 5.0);
        assert_signal_number_close(&runtime, "PreviousPacket:quantity", 2.0);

        runtime.on_before_end_of_packet();
        assert_signal_number_close(&runtime, "PreviousPacket:quantity", 2.0);

        let updates = runtime.on_after_packet();
        assert_notification(&updates, "PreviousPacket:quantity");
        assert_signal_number_close(&runtime, "PreviousPacket:quantity", 5.0);
    }

    #[test]
    fn captures_values_produced_during_before_end_of_packet_propagation() {
        let mut runtime = accumulator_runtime();

        apply_trade(&mut runtime, 1, 2.0);
        let updates = runtime.on_before_end_of_packet();
        assert_notification(&updates, "Accumulator:quantity");
        assert_signal_number_close(&runtime, "Accumulator:quantity", 2.0);
        assert!(!runtime.is_valid(&SignalId::from("PreviousPacket:accumulated_quantity")));

        let updates = runtime.on_after_packet();
        assert_notification(&updates, "PreviousPacket:accumulated_quantity");
        assert_signal_number_close(&runtime, "PreviousPacket:accumulated_quantity", 2.0);

        apply_trade(&mut runtime, 2, 3.0);
        runtime.on_before_end_of_packet();
        assert_signal_number_close(&runtime, "Accumulator:quantity", 5.0);
        assert_signal_number_close(&runtime, "PreviousPacket:accumulated_quantity", 2.0);

        runtime.on_after_packet();
        assert_signal_number_close(&runtime, "PreviousPacket:accumulated_quantity", 5.0);
    }

    #[test]
    fn a_later_capture_can_cancel_an_earlier_change() {
        let mut runtime = trade_packet_runtime();
        apply_trade(&mut runtime, 1, 5.0);
        runtime.on_after_packet();
        apply_trade(&mut runtime, 2, 2.0);
        apply_trade(&mut runtime, 3, 3.0);
        runtime.on_before_end_of_packet();
        let updates = runtime.on_after_packet();
        assert!(
            updates
                .iter()
                .all(|n| n.id.as_str() != "PreviousPacket:quantity")
        );
        assert_signal_number_close(&runtime, "PreviousPacket:quantity", 5.0);
        assert!(runtime.on_after_packet().is_empty());
        assert_signal_number_close(&runtime, "PreviousPacket:quantity", 5.0);
    }

    #[test]
    fn quiet_packets_publish_zero_for_reset_impulses() {
        let mut runtime = trade_packet_runtime();

        apply_trade(&mut runtime, 1, 2.0);
        runtime.on_before_end_of_packet();
        runtime.on_after_packet();
        assert_signal_number_close(&runtime, "PreviousPacket:quantity", 2.0);

        let updates = runtime.on_before_end_of_packet();
        assert!(updates.is_empty());
        assert_signal_number_close(&runtime, "PreviousPacket:quantity", 2.0);

        let updates = runtime.on_after_packet();
        assert_notification(&updates, "PreviousPacket:quantity");
        assert_signal_number_close(&runtime, "PreviousPacket:quantity", 0.0);
    }

    fn trade_packet_runtime() -> SignalGraph {
        SignalGraph::from_configs(
            &[
                packet_quantity_config(),
                signal_config(
                    "PreviousPacket:quantity",
                    "PreviousPacket",
                    vec![(
                        "input_signal",
                        Value::String("TradePacketAccumulatorImpulse:quantity".to_owned()),
                    )],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap()
    }

    fn accumulator_runtime() -> SignalGraph {
        SignalGraph::from_configs(
            &[
                packet_quantity_config(),
                signal_config(
                    "Accumulator:quantity",
                    "Accumulator",
                    vec![
                        (
                            "input_signal",
                            Value::String("TradePacketAccumulatorImpulse:quantity".to_owned()),
                        ),
                        (
                            "snap_signal",
                            Value::String("TradePacketAccumulatorImpulse:quantity".to_owned()),
                        ),
                    ],
                ),
                signal_config(
                    "PreviousPacket:accumulated_quantity",
                    "PreviousPacket",
                    vec![(
                        "input_signal",
                        Value::String("Accumulator:quantity".to_owned()),
                    )],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap()
    }

    fn packet_quantity_config() -> SignalConfig {
        signal_config(
            "TradePacketAccumulatorImpulse:quantity",
            "TradePacketAccumulatorImpulse",
            vec![
                ("instrument", Value::String("EX.A".to_owned())),
                ("attr", Value::String("quantity".to_owned())),
            ],
        )
    }

    fn apply_trade(runtime: &mut SignalGraph, sequence: u64, quantity: f64) {
        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(sequence, Side::Buy, 10.0, quantity),
        ));
    }
}
