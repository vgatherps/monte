//! `TradePacketAccumulatorImpulse` signal.
//!
//! Parameters:
//! - `instrument`: feed instrument to observe.
//! - `attr`: one of `count`, `quantity`, `signed_quantity`, `average_price`,
//!   `notional`, `buy_notional`, `sell_notional`, `min_price`, or
//!   `max_price`.
//!
//! Behavior:
//! - Subscribes to trade updates for `instrument`.
//! - Accumulates values within one market data packet.
//! - `count` emits the number of trades seen in the packet.
//! - `quantity` emits the sum of trade sizes.
//! - `signed_quantity` emits the sum of trade size multiplied by side sign.
//! - `average_price` emits the size-weighted average trade price in the packet.
//! - `notional` emits the sum of trade size multiplied by price;
//!   `buy_notional` and `sell_notional` sum it over buys and over sells.
//! - `min_price` and `max_price` emit the lowest and highest trade price in
//!   the packet. They are invalid until the packet's first trade, and again
//!   after it, since a packet without a trade has no price range.
//! - Every other attr starts valid at `0.0`.
//! - After the packet, resets its accumulator and value to `0.0`, or to
//!   invalid for `min_price` and `max_price`.

use crate::prelude::*;
use monte_core::Side;

struct TradePacket {
    trade_count: u64,
    signed_quantity: f64,
    total_quantity: f64,
    total_notional: f64,
    buy_notional: f64,
    sell_notional: f64,
    min_price: f64,
    max_price: f64,
}

impl Default for TradePacket {
    fn default() -> Self {
        Self {
            trade_count: 0,
            signed_quantity: 0.0,
            total_quantity: 0.0,
            total_notional: 0.0,
            buy_notional: 0.0,
            sell_notional: 0.0,
            min_price: f64::INFINITY,
            max_price: f64::NEG_INFINITY,
        }
    }
}

impl TradePacket {
    fn update(&mut self, event: &FeedTradeUpdate<'_>) {
        self.trade_count += 1;
        self.signed_quantity += side_sign(event.update.side) * event.update.size;
        self.total_quantity += event.update.size;
        let notional = event.update.price * event.update.size;
        self.total_notional += notional;
        match event.update.side {
            Side::Buy => self.buy_notional += notional,
            Side::Sell => self.sell_notional += notional,
        }
        self.min_price = self.min_price.min(event.update.price);
        self.max_price = self.max_price.max(event.update.price);
    }

    fn average_price(&self, price: f64) -> f64 {
        if self.total_quantity == 0.0 {
            price
        } else {
            self.total_notional / self.total_quantity
        }
    }
}

#[derive(Signal)]
pub(crate) struct TradePacketAccumulatorImpulse {
    instrument: InstrumentId,
    packet: TradePacket,
    #[output(initial = 0.0)]
    count: Output<f64>,
    #[output(initial = 0.0)]
    quantity: Output<f64>,
    #[output(initial = 0.0)]
    signed_quantity: Output<f64>,
    #[output(initial = 0.0)]
    average_price: Output<f64>,
    #[output(initial = 0.0)]
    notional: Output<f64>,
    #[output(initial = 0.0)]
    buy_notional: Output<f64>,
    #[output(initial = 0.0)]
    sell_notional: Output<f64>,
    #[output]
    min_price: Output<f64>,
    #[output]
    max_price: Output<f64>,
}

#[signal(name = "TradePacketAccumulatorImpulse", output = "attr")]
impl TradePacketAccumulatorImpulse {
    #[init]
    fn init(config: &SignalConfig) -> Result<TradePacketAccumulatorImpulseFields, BuildError> {
        Ok(TradePacketAccumulatorImpulseFields {
            instrument: required_string_param(config, "instrument")?.into(),
            packet: TradePacket::default(),
        })
    }

    #[on(trade(instrument))]
    fn trade(&mut self, _: Io<'_>, event: &FeedTradeUpdate<'_>) {
        let packet = &mut self.packet;
        packet.update(event);
        self.count.set(packet.trade_count as f64);
        self.quantity.set(packet.total_quantity);
        self.signed_quantity.set(packet.signed_quantity);
        self.average_price.set(packet.average_price(event.update.price));
        self.notional.set(packet.total_notional);
        self.buy_notional.set(packet.buy_notional);
        self.sell_notional.set(packet.sell_notional);
        self.min_price.set(packet.min_price);
        self.max_price.set(packet.max_price);
    }

    #[on(after_packet)]
    fn reset(&mut self, _: Io<'_>) {
        if self.packet.trade_count == 0 {
            return;
        }
        self.packet = TradePacket::default();
        self.count.set(0.0);
        self.quantity.set(0.0);
        self.signed_quantity.set(0.0);
        self.average_price.set(0.0);
        self.notional.set(0.0);
        self.buy_notional.set(0.0);
        self.sell_notional.set(0.0);
        self.min_price.invalidate();
        self.max_price.invalidate();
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
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_notification, assert_signal_number_close, signal_config},
    };
    use monte_config::SignalConfig;
    use monte_core::{Side, SignalId};
    use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};
    use serde_json::Value;

    #[test]
    fn packet_outputs_do_not_share_trades_across_instruments() {
        let configs: Vec<SignalConfig> = serde_json::from_value(serde_json::json!([
            {"id":"count", "type":"TradePacketAccumulatorImpulse", "instrument":"EX.A", "attr":"count"},
            {"id":"quantity", "type":"TradePacketAccumulatorImpulse", "instrument":"EX.B", "attr":"quantity"}
        ]))
        .unwrap();
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let mut feed = Feed::new("EX.A");
        graph.apply_feed_subscriptions(&mut feed);
        let trade = TradeUpdate::new(1, Side::Buy, 10.0, 3.0);
        let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        assert_signal_number_close(&graph, "count", 1.0);
        assert_zero_and_valid(&graph, "quantity");
        assert!(!notes.iter().any(|note| note.id.as_str() == "quantity"));
    }

    #[test]
    fn packet_outputs_notify_in_graph_order_around_other_subscribers() {
        let configs: Vec<SignalConfig> = serde_json::from_value(serde_json::json!([
            {"id":"a", "type":"TradePacketAccumulatorImpulse", "instrument":"EX.A", "attr":"count"},
            {"id":"b", "type":"TradeAttrImpulse", "instrument":"EX.A", "attr":"price"},
            {"id":"c", "type":"Expression", "expression":"s0 * 2", "signals":["a"]},
            {"id":"d", "type":"TradePacketAccumulatorImpulse", "instrument":"EX.A", "attr":"quantity"}
        ]))
        .unwrap();
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let mut feed = Feed::new("EX.A");
        graph.apply_feed_subscriptions(&mut feed);
        let trade = TradeUpdate::new(1, Side::Buy, 10.0, 3.0);
        let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        // Both direct phases finish before the dependent of count runs.
        assert_eq!(
            notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            ["a", "b", "d", "c"]
        );
        let reset = graph.on_after_packet();
        assert_eq!(
            reset.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
            ["a", "b", "d", "c"]
        );
    }

    #[test]
    fn accumulates_trade_packet_values_until_after_packet_cleanup() {
        let mut runtime = SignalGraph::from_configs(
            &[
                signal_config(
                    "TradePacketAccumulatorImpulse:count",
                    "TradePacketAccumulatorImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String("count".to_owned())),
                    ],
                ),
                signal_config(
                    "TradePacketAccumulatorImpulse:quantity",
                    "TradePacketAccumulatorImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String("quantity".to_owned())),
                    ],
                ),
                signal_config(
                    "TradePacketAccumulatorImpulse:signed_quantity",
                    "TradePacketAccumulatorImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String("signed_quantity".to_owned())),
                    ],
                ),
                signal_config(
                    "TradePacketAccumulatorImpulse:average_price",
                    "TradePacketAccumulatorImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String("average_price".to_owned())),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        assert_zero_and_valid(&runtime, "TradePacketAccumulatorImpulse:count");
        assert_zero_and_valid(&runtime, "TradePacketAccumulatorImpulse:quantity");
        assert_zero_and_valid(&runtime, "TradePacketAccumulatorImpulse:signed_quantity");
        assert_zero_and_valid(&runtime, "TradePacketAccumulatorImpulse:average_price");

        apply_trade(&mut runtime, 1, Side::Buy, 10.0, 2.0);
        assert_signal_number_close(&runtime, "TradePacketAccumulatorImpulse:count", 1.0);
        assert_signal_number_close(&runtime, "TradePacketAccumulatorImpulse:quantity", 2.0);
        assert_signal_number_close(
            &runtime,
            "TradePacketAccumulatorImpulse:signed_quantity",
            2.0,
        );
        assert_signal_number_close(
            &runtime,
            "TradePacketAccumulatorImpulse:average_price",
            10.0,
        );

        apply_trade(&mut runtime, 1, Side::Sell, 20.0, 3.0);
        assert_signal_number_close(&runtime, "TradePacketAccumulatorImpulse:count", 2.0);
        assert_signal_number_close(&runtime, "TradePacketAccumulatorImpulse:quantity", 5.0);
        assert_signal_number_close(
            &runtime,
            "TradePacketAccumulatorImpulse:signed_quantity",
            -1.0,
        );
        assert_signal_number_close(
            &runtime,
            "TradePacketAccumulatorImpulse:average_price",
            16.0,
        );

        let updates = runtime.on_after_packet();
        assert_notification(&updates, "TradePacketAccumulatorImpulse:count", true, false);
        assert_zero_and_valid(&runtime, "TradePacketAccumulatorImpulse:count");
        assert_zero_and_valid(&runtime, "TradePacketAccumulatorImpulse:quantity");
        assert_zero_and_valid(&runtime, "TradePacketAccumulatorImpulse:signed_quantity");
        assert_zero_and_valid(&runtime, "TradePacketAccumulatorImpulse:average_price");

        apply_trade(&mut runtime, 2, Side::Buy, 30.0, 4.0);
        assert_signal_number_close(&runtime, "TradePacketAccumulatorImpulse:count", 1.0);
        assert_signal_number_close(&runtime, "TradePacketAccumulatorImpulse:quantity", 4.0);
        assert_signal_number_close(
            &runtime,
            "TradePacketAccumulatorImpulse:signed_quantity",
            4.0,
        );
        assert_signal_number_close(
            &runtime,
            "TradePacketAccumulatorImpulse:average_price",
            30.0,
        );
    }

    #[test]
    fn rejects_unknown_attr() {
        let err = SignalGraph::from_configs(
            &[signal_config(
                "TradePacketAccumulatorImpulse:bad",
                "TradePacketAccumulatorImpulse",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("attr", Value::String("price".to_owned())),
                ],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap_err();

        assert!(format!("{err}").contains("must be count, quantity, signed_quantity"));
    }

    #[test]
    fn splits_notional_by_side_and_tracks_the_price_range() {
        let attrs = [
            "notional",
            "buy_notional",
            "sell_notional",
            "min_price",
            "max_price",
        ];
        let configs = attrs
            .iter()
            .map(|attr| {
                signal_config(
                    &format!("TradePacketAccumulatorImpulse:{attr}"),
                    "TradePacketAccumulatorImpulse",
                    vec![
                        ("instrument", Value::String("EX.A".to_owned())),
                        ("attr", Value::String((*attr).to_owned())),
                    ],
                )
            })
            .collect::<Vec<_>>();
        let mut runtime =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let id = |attr: &str| format!("TradePacketAccumulatorImpulse:{attr}");

        assert_zero_and_valid(&runtime, &id("notional"));
        assert!(!runtime.is_valid(&SignalId::from(id("min_price").as_str())));
        assert!(!runtime.is_valid(&SignalId::from(id("max_price").as_str())));

        apply_trade(&mut runtime, 1, Side::Buy, 10.0, 2.0);
        apply_trade(&mut runtime, 1, Side::Sell, 20.0, 3.0);
        apply_trade(&mut runtime, 1, Side::Buy, 15.0, 1.0);
        assert_signal_number_close(&runtime, &id("notional"), 95.0);
        assert_signal_number_close(&runtime, &id("buy_notional"), 35.0);
        assert_signal_number_close(&runtime, &id("sell_notional"), 60.0);
        assert_signal_number_close(&runtime, &id("min_price"), 10.0);
        assert_signal_number_close(&runtime, &id("max_price"), 20.0);

        let updates = runtime.on_after_packet();
        assert_notification(&updates, &id("min_price"), false, true);
        assert_zero_and_valid(&runtime, &id("buy_notional"));
        assert!(!runtime.is_valid(&SignalId::from(id("min_price").as_str())));
        assert!(!runtime.is_valid(&SignalId::from(id("max_price").as_str())));

        // The next packet's range starts over.
        apply_trade(&mut runtime, 2, Side::Sell, 30.0, 1.0);
        assert_signal_number_close(&runtime, &id("min_price"), 30.0);
        assert_signal_number_close(&runtime, &id("max_price"), 30.0);
        assert_signal_number_close(&runtime, &id("buy_notional"), 0.0);
    }

    fn assert_zero_and_valid(runtime: &SignalGraph, id: &str) {
        assert!(runtime.is_valid(&SignalId::from(id)));
        assert_signal_number_close(runtime, id, 0.0);
    }

    fn apply_trade(
        runtime: &mut SignalGraph,
        timestamp_ns: u64,
        side: Side,
        price: f64,
        size: f64,
    ) {
        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(timestamp_ns, side, price, size),
        ));
    }
}
