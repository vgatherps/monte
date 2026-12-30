//! `AggressorTrade` signal.
//!
//! Groups fills by aggressor using the venue's raw [`MarketDataUpdate`]:
//! `taker_order_id` on Coinbase and Lighter, `(tx_hash, taker_user)` on
//! Hyperliquid, transaction and taker details on `TradeOrder` venues, or
//! `(venue_timestamp_ns, side)` on timestamp-keyed venues.
//!
//! Each print emits the running totals. A new key starts a new total.
//! Packet cleanup resets the outputs but keeps the open aggressor.

use super::side_sign;
use crate::prelude::*;
use monte_core::Side;
use monte_feed::{
    BlockchainAttrs, MarketDataUpdatePayload, PublicTradeUpdate, TradeOrderUpdate, TradeUpdate,
};

#[derive(Default)]
struct Aggressor {
    key: u64,
    side: Option<Side>,
    count: u64,
    quantity: f64,
    notional: f64,
    min_price: f64,
    max_price: f64,
}

impl Aggressor {
    fn fold(&mut self, update: &MarketDataUpdate) -> Option<TradeUpdate> {
        let (key, trade) = extract_aggressor_trade(update)?;
        let notional = trade.price * trade.size;
        if !notional.is_finite() {
            return None;
        }
        if self.key == key && self.side == Some(trade.side) {
            self.count += 1;
            self.quantity += trade.size;
            self.notional += notional;
            self.min_price = self.min_price.min(trade.price);
            self.max_price = self.max_price.max(trade.price);
        } else {
            self.key = key;
            self.side = Some(trade.side);
            self.count = 1;
            self.quantity = trade.size;
            self.notional = notional;
            self.min_price = trade.price;
            self.max_price = trade.price;
        }
        Some(trade)
    }
}

pub(crate) struct AggressorTradeSignal {
    instrument: InstrumentId,
    open: Aggressor,
}

#[derive(Params)]
struct TradeParams {
    instrument: InstrumentId,
}

#[derive(Io)]
pub(crate) struct AggressorIo<'a> {
    after: AfterPacket<'a>,
    count: Output<'a, f64>,
    quantity: Output<'a, f64>,
    signed_quantity: Output<'a, f64>,
    average_price: Output<'a, f64>,
    notional: Output<'a, f64>,
    buy_notional: Output<'a, f64>,
    sell_notional: Output<'a, f64>,
    min_price: Output<'a, f64>,
    max_price: Output<'a, f64>,
    side: Output<'a, f64>,
    aggressor_key: Output<'a, String>,
}

/// Combine trade prints that share an aggressor key.
#[signal(name = "AggressorTrade")]
impl AggressorTradeSignal {
    #[init]
    fn init(params: TradeParams) -> Result<Self, BuildError> {
        Ok(Self {
            instrument: params.instrument,
            open: Aggressor::default(),
        })
    }

    #[on(market_data(instrument, MarketDataUpdateFilter::TRADES))]
    fn print(&mut self, io: AggressorIo<'_>, update: &MarketDataUpdate) {
        let Some(trade) = self.open.fold(update) else {
            return;
        };
        io.after.schedule();
        let sign = side_sign(trade.side);
        io.side.write_noeq(sign);
        let a = &self.open;
        io.count.write_noeq(a.count as f64);
        io.quantity.write_noeq(a.quantity);
        io.signed_quantity.write_noeq(sign * a.quantity);
        io.average_price.write_noeq(if a.quantity == 0.0 {
            trade.price
        } else {
            a.notional / a.quantity
        });
        io.notional.write_noeq(a.notional);
        io.buy_notional
            .write_noeq(if sign > 0.0 { a.notional } else { 0.0 });
        io.sell_notional
            .write_noeq(if sign < 0.0 { a.notional } else { 0.0 });
        io.min_price.write_noeq(a.min_price);
        io.max_price.write_noeq(a.max_price);
        let hex = format_u64_hex(a.key);
        let text = std::str::from_utf8(&hex).expect("ascii hex");
        io.aggressor_key.write_str_noeq(text);
    }

    #[on(startup, after_packet)]
    fn reset(&mut self, io: AggressorIo<'_>) {
        io.count.write(0.0);
        io.quantity.write(0.0);
        io.signed_quantity.write(0.0);
        io.average_price.invalidate();
        io.notional.write(0.0);
        io.buy_notional.write(0.0);
        io.sell_notional.write(0.0);
        io.min_price.invalidate();
        io.max_price.invalidate();
        io.side.invalidate();
        io.aggressor_key.invalidate();
    }
}

#[inline]
fn format_u64_hex(mut v: u64) -> [u8; 16] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 16];
    for slot in out.iter_mut().rev() {
        *slot = HEX[(v & 0xf) as usize];
        v >>= 4;
    }
    out
}

fn extract_aggressor_trade(event: &MarketDataUpdate) -> Option<(u64, TradeUpdate)> {
    let fallback_ts = event
        .header
        .venue_timestamp_ns
        .unwrap_or(event.header.timestamp_ns);
    match &event.payload {
        MarketDataUpdatePayload::PublicTrade(public_trade) => {
            let trade = *public_trade.trade_update();
            let key = match public_trade {
                PublicTradeUpdate::Coinbase(u) => {
                    if let Some(taker_order_id) = u.taker_order_id {
                        fnv1a_key(1, trade.side, &taker_order_id.to_le_bytes(), &[])
                    } else {
                        fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[])
                    }
                }
                PublicTradeUpdate::Hyperliquid(u) => {
                    // System/liquidation fills on Hyperliquid can carry an all-zero
                    // hash; treat [0u8; 32] as absent so unrelated fills don't merge.
                    if let Some(tx_hash) = u.tx_hash.filter(|h| *h != [0u8; 32]) {
                        let taker = match trade.side {
                            Side::Buy => u.buyer.as_ref().map(|a| a.as_slice()).unwrap_or(&[]),
                            Side::Sell => u.seller.as_ref().map(|a| a.as_slice()).unwrap_or(&[]),
                        };
                        fnv1a_key(2, trade.side, &tx_hash, taker)
                    } else {
                        fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[])
                    }
                }
                PublicTradeUpdate::Gum(u) => {
                    // Several independent transactions can share a chain second.
                    let taker = match trade.side {
                        Side::Buy => &u.buyer,
                        Side::Sell => &u.seller,
                    };
                    fnv1a_key(7, trade.side, u.trade_id.as_bytes(), taker.as_bytes())
                }
                PublicTradeUpdate::Lighter(u) => {
                    let taker_order_id = match trade.side {
                        Side::Buy => u.bid_order_id,
                        Side::Sell => u.ask_order_id,
                    };
                    if let Some(oid) = taker_order_id {
                        fnv1a_key(3, trade.side, &oid.to_le_bytes(), &[])
                    } else if let Some(tx_hash) = u.tx_hash.filter(|h| *h != [0u8; 40]) {
                        fnv1a_key(4, trade.side, &tx_hash, &[])
                    } else {
                        fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[])
                    }
                }
                PublicTradeUpdate::AftermathPerps(u) => onchain_key(
                    trade.side,
                    Some(&u.blockchain_attrs),
                    &u.taker_account_id.to_le_bytes(),
                    fallback_ts,
                ),
                PublicTradeUpdate::Binance(_)
                | PublicTradeUpdate::Bybit(_)
                | PublicTradeUpdate::Okx(_)
                | PublicTradeUpdate::KalshiBlock(_)
                | PublicTradeUpdate::Rpi(_)
                | PublicTradeUpdate::TradeUpdate(_) => {
                    fnv1a_key(0, trade.side, &fallback_ts.to_le_bytes(), &[])
                }
            };
            Some((key, trade))
        }
        MarketDataUpdatePayload::TradeOrder(trade_order) => {
            let (trade, key) = match trade_order {
                TradeOrderUpdate::AftermathPerps(u) => (
                    u.trade_update,
                    onchain_key(
                        u.trade_update.side,
                        u.order_book_update.book_update.blockchain_attrs.as_ref(),
                        &u.taker_account_id.to_le_bytes(),
                        fallback_ts,
                    ),
                ),
                TradeOrderUpdate::Kuru(u) => (
                    u.trade_update,
                    onchain_key(
                        u.trade_update.side,
                        u.order_book_update.book_update.blockchain_attrs.as_ref(),
                        u.taker.as_bytes(),
                        fallback_ts,
                    ),
                ),
                TradeOrderUpdate::Kuru2(u) => (
                    u.trade_update,
                    onchain_key(
                        u.trade_update.side,
                        u.order_book_update.book_update.blockchain_attrs.as_ref(),
                        &u.taker_account_id.to_le_bytes(),
                        fallback_ts,
                    ),
                ),
                TradeOrderUpdate::Crystal(u) => (
                    u.trade_update,
                    onchain_key(
                        u.trade_update.side,
                        u.order_book_update.book_update.blockchain_attrs.as_ref(),
                        &[],
                        fallback_ts,
                    ),
                ),
            };
            Some((key, trade))
        }
        _ => None,
    }
}

fn onchain_key(side: Side, attrs: Option<&BlockchainAttrs>, taker: &[u8], fallback_ts: u64) -> u64 {
    if let Some(attrs) = attrs {
        if let Some(tx_hash) = attrs.transaction_hash.as_deref().filter(|h| !h.is_empty()) {
            return fnv1a_key(5, side, tx_hash.as_bytes(), taker);
        }
        if let Some(tx_idx) = attrs.transaction_index {
            let mut buf = [0u8; 16];
            buf[..8].copy_from_slice(&attrs.block_number.to_le_bytes());
            buf[8..].copy_from_slice(&tx_idx.to_le_bytes());
            return fnv1a_key(6, side, &buf, taker);
        }
    }
    fnv1a_key(0, side, &fallback_ts.to_le_bytes(), taker)
}

fn fnv1a_key(tag: u8, side: Side, primary: &[u8], secondary: &[u8]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET;
    for byte in std::iter::once(tag)
        .chain(std::iter::once(match side {
            Side::Buy => 1u8,
            Side::Sell => 2u8,
        }))
        .chain(primary.iter().copied())
        .chain(secondary.iter().copied())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SignalGraph, test_support::assert_signal_number_close};
    use monte_core::SignalId;
    use monte_feed::{
        BinanceTradeUpdate, BookUpdate, CoinbaseTradeUpdate, HyperliquidTradeUpdate,
        Kuru2TradeOrderUpdate, LighterTradeUpdate, OrderBookUpdate,
    };
    use serde_json::{Map, json};

    fn cfg(id: &str, instrument: &str) -> SignalConfig {
        let mut params = Map::new();
        params.insert("instrument".to_owned(), json!(instrument));
        SignalConfig {
            id: Some(SignalId::from(id)),
            signal_type: Some("AggressorTrade".to_owned()),
            params,
        }
    }

    #[test]
    fn dependents_of_every_aggressor_output_see_each_print() {
        let configs: Vec<SignalConfig> = serde_json::from_value(json!([
            {"id":"trade", "type":"AggressorTrade", "instrument":"EX.A"},
            {"id":"fills", "type":"Expression", "expression":"s0 * 2", "signals":["trade.count"]},
            {"id":"size", "type":"Expression", "expression":"s0 * 2", "signals":["trade.quantity"]}
        ]))
        .unwrap();
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let print = MarketDataUpdate::public_trade_update(
            "EX.A",
            PublicTradeUpdate::TradeUpdate(TradeUpdate::new(1, Side::Buy, 10.0, 3.0)),
        );
        graph.on_market_data_update(&print);
        assert_signal_number_close(&graph, "fills", 2.0);
        assert_signal_number_close(&graph, "size", 6.0);
    }

    #[test]
    fn overflowing_average_is_invalid_on_the_same_print() {
        let configs = [cfg("trade", "EX.A")];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let print = MarketDataUpdate::public_trade_update(
            "EX.A",
            PublicTradeUpdate::TradeUpdate(TradeUpdate::new(1, Side::Buy, 1.0, 1e308)),
        );
        graph.on_market_data_update(&print);
        assert!(graph.is_valid(&"trade.average_price".into()));
        graph.on_market_data_update(&print);
        assert_eq!(graph.signal(&"trade.average_price".into()), None);
    }

    #[test]
    fn identical_prints_count_once_each_across_outputs_and_graphs() {
        let inst = "BINANCE.MONUSDT";
        let configs = [cfg("trade", inst)];
        let registry = SignalRegistry::with_builtins();
        let mut first = SignalGraph::from_configs(&configs, &registry).unwrap();
        let mut second = SignalGraph::from_configs(&configs, &registry).unwrap();
        let event = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::TradeUpdate(TradeUpdate::new(1, Side::Buy, 10.0, 3.0)),
        );
        let mut feed = monte_feed::Feed::new(inst);
        first.apply_feed_subscriptions(&mut feed);
        first.on_market_data_update(&event);
        first.on_market_data_update_for_feed_into(Some(&feed), &event, &mut Vec::new());
        second.on_market_data_update(&event);
        for (graph, count) in [(&first, 2.0), (&second, 1.0)] {
            assert_eq!(
                graph.signal_value(&SignalId::from("trade.count")),
                Some(SignalValue::Number(count))
            );
            assert_eq!(
                graph.signal_value(&SignalId::from("trade.quantity")),
                Some(SignalValue::Number(count * 3.0))
            );
        }
    }

    #[test]
    fn combines_coinbase_fills_across_packets_and_resets_published_value_after_packet() {
        let inst = "COINBASE.MONUSD";
        let configs = vec![cfg("trade", inst)];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).expect("graph");

        // Count/quantity/notional start valid at 0.0; key/avg/min/max start invalid.
        assert!(graph.is_valid(&SignalId::from("trade.quantity")));
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(0.0))
        );
        assert!(!graph.is_valid(&SignalId::from("trade.aggressor_key")));
        assert!(!graph.is_valid(&SignalId::from("trade.min_price")));

        let taker_a = 0x1111_2222_3333_4444_5555_6666_7777_8888u128;
        let taker_b = 0x9999_aaaa_bbbb_cccc_dddd_eeee_ffff_0000u128;

        let u1 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Coinbase(CoinbaseTradeUpdate {
                trade_update: TradeUpdate::new(1_000, Side::Buy, 10.0, 2.0),
                taker_order_id: Some(taker_a),
                maker_order_id: Some(1),
            }),
        );
        graph.on_market_data_update(&u1);

        assert!(graph.is_valid(&SignalId::from("trade.aggressor_key")));
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(2.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.count")),
            Some(SignalValue::Number(1.0))
        );
        let key_a = graph
            .signal_value(&SignalId::from("trade.aggressor_key"))
            .unwrap();
        assert!(matches!(key_a, SignalValue::Text(ref s) if s.len() == 16));

        // After-packet resets published value to 0.0 / invalid, but keeps internal running state.
        graph.on_after_packet();
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(0.0))
        );
        assert!(!graph.is_valid(&SignalId::from("trade.aggressor_key")));
        assert!(!graph.is_valid(&SignalId::from("trade.min_price")));

        // Second fill of same taker_order_id in a subsequent packet accumulates onto running state.
        let u2 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Coinbase(CoinbaseTradeUpdate {
                trade_update: TradeUpdate::new(2_000, Side::Buy, 12.0, 3.0),
                taker_order_id: Some(taker_a),
                maker_order_id: Some(2),
            }),
        );
        graph.on_market_data_update(&u2);
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(5.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.notional")),
            Some(SignalValue::Number(56.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.count")),
            Some(SignalValue::Number(2.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.average_price")),
            Some(SignalValue::Number(56.0 / 5.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.min_price")),
            Some(SignalValue::Number(10.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.max_price")),
            Some(SignalValue::Number(12.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.aggressor_key")),
            Some(key_a.clone())
        );

        // Different taker_order_id resets to the new aggressor.
        let u3 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Coinbase(CoinbaseTradeUpdate {
                trade_update: TradeUpdate::new(3_000, Side::Buy, 12.0, 4.0),
                taker_order_id: Some(taker_b),
                maker_order_id: Some(3),
            }),
        );
        graph.on_market_data_update(&u3);
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(4.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.count")),
            Some(SignalValue::Number(1.0))
        );
        assert_ne!(
            graph.signal_value(&SignalId::from("trade.aggressor_key")),
            Some(key_a)
        );
    }

    #[test]
    fn combines_binance_fills_by_venue_timestamp_and_side() {
        let inst = "BINANCE.MONUSDT";
        let configs = vec![cfg("trade", inst)];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).expect("graph");

        let mut u1 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Binance(BinanceTradeUpdate {
                trade_update: TradeUpdate::new(10_000, Side::Buy, 2.0, 10.0),
                buyer_is_maker: Some(false),
            }),
        );
        u1.header.venue_timestamp_ns = Some(9_000);
        graph.on_market_data_update(&u1);

        let mut u2 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Binance(BinanceTradeUpdate {
                trade_update: TradeUpdate::new(10_500, Side::Buy, 2.5, 20.0),
                buyer_is_maker: Some(false),
            }),
        );
        u2.header.venue_timestamp_ns = Some(9_000);
        graph.on_market_data_update(&u2);

        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(30.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.buy_notional")),
            Some(SignalValue::Number(70.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.sell_notional")),
            Some(SignalValue::Number(0.0))
        );

        // Same venue_timestamp_ns but opposite side starts a new aggressor.
        let mut u3 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Binance(BinanceTradeUpdate {
                trade_update: TradeUpdate::new(10_600, Side::Sell, 2.0, 5.0),
                buyer_is_maker: Some(true),
            }),
        );
        u3.header.venue_timestamp_ns = Some(9_000);
        graph.on_market_data_update(&u3);

        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(5.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.buy_notional")),
            Some(SignalValue::Number(0.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.sell_notional")),
            Some(SignalValue::Number(10.0))
        );
    }

    /// A KuCoin taker order can fill ordinary orders, then RPI ones.
    #[test]
    fn combines_ordinary_and_rpi_fills_of_one_kucoin_order() {
        let inst = "KUCOIN.XRPUSDTP";
        let configs = vec![cfg("trade", inst)];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).expect("graph");
        let trade = |quantity| TradeUpdate::new(10_000, Side::Sell, 0.80147, quantity);
        for fill in [
            PublicTradeUpdate::TradeUpdate(trade(7.0)),
            PublicTradeUpdate::Rpi(trade(6.0)),
        ] {
            let mut update = MarketDataUpdate::public_trade_update(inst, fill);
            update.header.venue_timestamp_ns = Some(9_000);
            graph.on_market_data_update(&update);
        }
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(13.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.count")),
            Some(SignalValue::Number(2.0))
        );
    }

    #[test]
    fn handles_hyperliquid_zero_hash_lighter_40b_hash_and_non_finite_trades() {
        let hl_inst = "HYPERLIQUID.MONUSDCP";
        let lt_inst = "LIGHTER.MONUSDCP";
        let configs = vec![cfg("hl", hl_inst), cfg("lt", lt_inst)];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).expect("graph");

        // All-zero Hyperliquid tx_hash falls back to timestamp so distinct times do not merge.
        let mut h1 = MarketDataUpdate::public_trade_update(
            hl_inst,
            PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                trade_update: TradeUpdate::new(1_000, Side::Sell, 0.01, 100.0),
                tx_hash: Some([0u8; 32]),
                buyer: None,
                seller: Some([0x11u8; 20]),
            }),
        );
        h1.header.venue_timestamp_ns = Some(1_000);
        graph.on_market_data_update(&h1);

        let mut h2 = MarketDataUpdate::public_trade_update(
            hl_inst,
            PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                trade_update: TradeUpdate::new(2_000, Side::Sell, 0.01, 200.0),
                tx_hash: Some([0u8; 32]),
                buyer: None,
                seller: Some([0x11u8; 20]),
            }),
        );
        h2.header.venue_timestamp_ns = Some(2_000);
        graph.on_market_data_update(&h2);
        assert_eq!(
            graph.signal_value(&SignalId::from("hl.quantity")),
            Some(SignalValue::Number(200.0))
        );

        // Non-finite trade is ignored and does not poison state.
        let bad = MarketDataUpdate::public_trade_update(
            hl_inst,
            PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                trade_update: TradeUpdate::new(2_000, Side::Sell, f64::NAN, 50.0),
                tx_hash: Some([0u8; 32]),
                buyer: None,
                seller: Some([0x11u8; 20]),
            }),
        );
        assert!(graph.on_market_data_update(&bad).is_empty());
        assert_eq!(
            graph.signal_value(&SignalId::from("hl.quantity")),
            Some(SignalValue::Number(200.0))
        );

        // Lighter 40-byte tx_hash fallback when order IDs are absent.
        let tx40 = [0xabu8; 40];
        for sz in [50.0, 75.0] {
            let u = MarketDataUpdate::public_trade_update(
                lt_inst,
                PublicTradeUpdate::Lighter(LighterTradeUpdate {
                    trade_type: None,
                    trade_id: None,
                    trade_update: TradeUpdate::new(3_000, Side::Sell, 0.01, sz),
                    tx_hash: Some(tx40),
                    is_maker_ask: Some(false),
                    ask_account_id: None,
                    bid_account_id: None,
                    ask_order_id: None,
                    bid_order_id: None,
                }),
            );
            graph.on_market_data_update(&u);
        }
        assert_eq!(
            graph.signal_value(&SignalId::from("lt.quantity")),
            Some(SignalValue::Number(125.0))
        );
    }

    #[test]
    fn separates_onchain_trade_orders_by_tx_hash_within_same_block() {
        let inst = "KURU2.MONUSDC";
        let configs = vec![cfg("trade", inst)];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).expect("graph");

        let make_kuru2 = |tx_hash: &str, size: f64| {
            let mut book_update = BookUpdate::new(10_000, Side::Sell, 0.01, size, 0.0);
            book_update.blockchain_attrs = Some(BlockchainAttrs {
                block_number: 100,
                transaction_index: None,
                log_index: 0,
                transaction_hash: Some(tx_hash.to_owned()),
            });
            MarketDataUpdate::new(
                monte_feed::MarketUpdateHeader::new(
                    10_000,
                    inst,
                    monte_feed::SourceEventType::Kuru2(monte_feed::Kuru2SourceEventType::Trade),
                ),
                MarketDataUpdatePayload::TradeOrder(TradeOrderUpdate::Kuru2(
                    Kuru2TradeOrderUpdate {
                        order_book_update: OrderBookUpdate::new(book_update, "1", 0.0),
                        trade_update: TradeUpdate::new(10_000, Side::Buy, 0.01, size),
                        trade_id: 1,
                        order_id: 1,
                        maker_account_id: 10,
                        taker_account_id: 20,
                        maker_side: Side::Sell,
                        taker_side: Side::Buy,
                        price_raw: 100,
                        price: 0.01,
                        filled_size_raw: 10,
                        filled_size: size,
                        remaining_size_raw: 0,
                        remaining_size: 0.0,
                        notional: 0.01 * size,
                        maker_fee_pps: 0,
                        maker_fee_quote: 0.0,
                    },
                )),
            )
        };

        // Two fills in tx1 combine; fill in tx2 (same block timestamp) resets.
        graph.on_market_data_update(&make_kuru2("0xtx1", 10.0));
        graph.on_market_data_update(&make_kuru2("0xtx1", 15.0));
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(25.0))
        );

        graph.on_market_data_update(&make_kuru2("0xtx2", 7.0));
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(7.0))
        );
    }

    #[test]
    fn trades_filter_skips_book_updates_and_merges_with_previous_packet() {
        let inst = "BINANCE.MONUSDTP";
        let mut prev_params = serde_json::Map::new();
        prev_params.insert(
            "input_signal".to_owned(),
            serde_json::json!("trade.quantity"),
        );
        let configs = vec![
            cfg("trade", inst),
            SignalConfig {
                id: Some(SignalId::from("prev_qty")),
                signal_type: Some("PreviousPacket".to_owned()),
                params: prev_params,
            },
        ];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).expect("graph");

        let book =
            MarketDataUpdate::book_update(inst, BookUpdate::new(100, Side::Buy, 0.02, 0.0, 50.0));
        let trade = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Binance(BinanceTradeUpdate {
                trade_update: TradeUpdate::new(200, Side::Buy, 0.02, 12.0),
                buyer_is_maker: Some(false),
            }),
        );
        assert!(!graph.has_market_data_update_subscribers_for(&book));
        assert!(graph.has_market_data_update_subscribers_for(&trade));

        // Packet 1: trade arrives -> before_end_of_packet captures 12.0, on_after_packet resets qty to 0.0 and exposes 12.0 on prev_qty.
        graph.on_market_data_update(&trade);
        graph.on_before_end_of_packet();
        graph.on_after_packet();
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(0.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("prev_qty")),
            Some(SignalValue::Number(12.0))
        );

        // Packet 2: quiet book-only packet -> qty stays 0.0, prev_qty transitions to 0.0.
        assert!(graph.on_market_data_update(&book).is_empty());
        graph.on_before_end_of_packet();
        graph.on_after_packet();
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(0.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("prev_qty")),
            Some(SignalValue::Number(0.0))
        );
    }

    #[test]
    fn hyperliquid_non_zero_tx_hash_selects_taker_by_side() {
        let inst = "HYPERLIQUID.MONUSDCP";
        let configs = vec![cfg("trade", inst)];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).expect("graph");

        let tx_hash = Some([0xabu8; 32]);
        let buyer_a = Some([0x11u8; 20]);
        let seller_x = Some([0x22u8; 20]);
        let seller_y = Some([0x33u8; 20]);

        // Two buy prints with same tx_hash and same buyer (different makers) -> combine.
        let b1 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                trade_update: TradeUpdate::new(100, Side::Buy, 0.04, 10.0),
                tx_hash,
                buyer: buyer_a,
                seller: seller_x,
            }),
        );
        let b2 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                trade_update: TradeUpdate::new(100, Side::Buy, 0.041, 20.0),
                tx_hash,
                buyer: buyer_a,
                seller: seller_y,
            }),
        );
        graph.on_market_data_update(&b1);
        let k1 = graph.signal_value(&SignalId::from("trade.aggressor_key"));
        graph.on_market_data_update(&b2);
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.count")),
            Some(SignalValue::Number(2.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.signed_quantity")),
            Some(SignalValue::Number(30.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.side")),
            Some(SignalValue::Number(1.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.aggressor_key")),
            k1
        );

        // Two sell prints with same tx_hash and same seller (different buyers) -> combine.
        let s1 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                trade_update: TradeUpdate::new(200, Side::Sell, 0.039, 5.0),
                tx_hash,
                buyer: Some([0x44u8; 20]),
                seller: seller_x,
            }),
        );
        let s2 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Hyperliquid(HyperliquidTradeUpdate {
                trade_update: TradeUpdate::new(200, Side::Sell, 0.038, 7.0),
                tx_hash,
                buyer: Some([0x55u8; 20]),
                seller: seller_x,
            }),
        );
        graph.on_market_data_update(&s1);
        let ks1 = graph.signal_value(&SignalId::from("trade.aggressor_key"));
        assert_ne!(ks1, k1);
        graph.on_market_data_update(&s2);
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.count")),
            Some(SignalValue::Number(2.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.signed_quantity")),
            Some(SignalValue::Number(-12.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.side")),
            Some(SignalValue::Number(-1.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.aggressor_key")),
            ks1
        );
    }

    #[test]
    fn lighter_order_id_selects_taker_by_side() {
        let inst = "LIGHTER.MONUSDCP";
        let configs = vec![cfg("trade", inst)];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).expect("graph");

        // Buy aggressor uses bid_order_id; different ask_order_ids still combine.
        let b1 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Lighter(LighterTradeUpdate {
                trade_type: None,
                trade_id: None,
                trade_update: TradeUpdate::new(100, Side::Buy, 0.04, 15.0),
                tx_hash: Some([0x11u8; 40]),
                is_maker_ask: Some(true),
                ask_account_id: Some(1),
                bid_account_id: Some(2),
                ask_order_id: Some(1001),
                bid_order_id: Some(9000),
            }),
        );
        let b2 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Lighter(LighterTradeUpdate {
                trade_type: None,
                trade_id: None,
                trade_update: TradeUpdate::new(101, Side::Buy, 0.041, 25.0),
                tx_hash: Some([0x22u8; 40]),
                is_maker_ask: Some(true),
                ask_account_id: Some(3),
                bid_account_id: Some(2),
                ask_order_id: Some(1002),
                bid_order_id: Some(9000),
            }),
        );
        graph.on_market_data_update(&b1);
        let k_buy = graph.signal_value(&SignalId::from("trade.aggressor_key"));
        graph.on_market_data_update(&b2);
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.count")),
            Some(SignalValue::Number(2.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(40.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.aggressor_key")),
            k_buy
        );

        // Sell aggressor uses ask_order_id; different bid_order_ids still combine.
        let s1 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Lighter(LighterTradeUpdate {
                trade_type: None,
                trade_id: None,
                trade_update: TradeUpdate::new(200, Side::Sell, 0.039, 10.0),
                tx_hash: Some([0x33u8; 40]),
                is_maker_ask: Some(false),
                ask_account_id: Some(5),
                bid_account_id: Some(6),
                ask_order_id: Some(7777),
                bid_order_id: Some(2001),
            }),
        );
        let s2 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::Lighter(LighterTradeUpdate {
                trade_type: None,
                trade_id: None,
                trade_update: TradeUpdate::new(201, Side::Sell, 0.038, 5.0),
                tx_hash: Some([0x44u8; 40]),
                is_maker_ask: Some(false),
                ask_account_id: Some(5),
                bid_account_id: Some(7),
                ask_order_id: Some(7777),
                bid_order_id: Some(2002),
            }),
        );
        graph.on_market_data_update(&s1);
        let k_sell = graph.signal_value(&SignalId::from("trade.aggressor_key"));
        assert_ne!(k_sell, k_buy);
        graph.on_market_data_update(&s2);
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.count")),
            Some(SignalValue::Number(2.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(15.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.aggressor_key")),
            k_sell
        );
    }

    #[test]
    fn aftermath_perps_combines_public_and_trade_order_and_block_tx_fallback() {
        let inst = "AFTERMATH.MONUSDCP";
        let configs = vec![cfg("trade", inst)];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).expect("graph");

        // Block + tx_index fallback (no transaction_hash) combines PublicTrade and TradeOrder.
        let attrs = BlockchainAttrs::new(42, 7, 0);
        let u1 = MarketDataUpdate::public_trade_update(
            inst,
            PublicTradeUpdate::AftermathPerps(monte_feed::AftermathPerpsUnheldOrderFillUpdate {
                trade_update: TradeUpdate::new(100, Side::Buy, 0.04, 0.0),
                blockchain_attrs: attrs.clone(),
                fill_index: 0,
                order_id: 10,
                maker_account_id: 1,
                taker_account_id: 99,
                taker_side: Side::Buy,
                price_raw: 40_000_000,
                price: 0.04,
                filled_size_raw: 0,
                filled_size: 0.0,
                notional: 0.0,
                maker_fee_quote: 0.0,
            }),
        );
        let u2 = MarketDataUpdate::aftermath_perps_maker_order_filled(
            inst,
            monte_feed::AftermathPerpsTradeOrderUpdate {
                order_book_update: monte_feed::OrderBookUpdate::new(
                    BookUpdate::new(100, Side::Sell, 0.05, 10.0, 0.0).with_blockchain_attrs(attrs),
                    "11",
                    0.0,
                ),
                trade_update: TradeUpdate::new(100, Side::Buy, 0.05, 10.0),
                fill_index: 1,
                order_id: 11,
                maker_account_id: 2,
                taker_account_id: 99,
                maker_side: Side::Sell,
                taker_side: Side::Buy,
                price_raw: 50_000_000,
                price: 0.05,
                filled_size_raw: 10_000_000_000,
                filled_size: 10.0,
                remaining_size_raw: 0,
                remaining_size: 0.0,
                notional: 0.5,
                maker_fee_quote: 0.0,
            },
        );

        // First print has size 0.0 -> average_price falls back to trade.price (0.04).
        graph.on_market_data_update(&u1);
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.average_price")),
            Some(SignalValue::Number(0.04))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.count")),
            Some(SignalValue::Number(1.0))
        );

        // Second print shares (block_number, tx_index, taker_account_id, side) -> combines.
        graph.on_market_data_update(&u2);
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.count")),
            Some(SignalValue::Number(2.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.quantity")),
            Some(SignalValue::Number(10.0))
        );
        assert_eq!(
            graph.signal_value(&SignalId::from("trade.average_price")),
            Some(SignalValue::Number(0.05))
        );
    }
}
