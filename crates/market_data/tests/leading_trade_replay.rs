//! Levels the Engine lowers for leading trades, over recorded market data.

use anyhow::Result;
use monte_core::{BookLevel, InstrumentId};
use monte_engine::MarketDataEngine;
use monte_market_data::replay::HistoricalMarketDataReader;
use monte_signals::SignalRegistry;
use std::path::Path;

/// Two sells take the 0.001 bid at 79594.9 and an order for 0.001 joins it, so
/// Bybit's next messages leave that price out. The next one shares the sells'
/// millisecond and settles nothing. The one after it is stamped later, so the
/// bid is back 77 ms before a third sell trades against it.
#[test]
fn a_bid_refilled_between_book_messages_returns_with_the_next_one() -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/market_data");
    let instrument = InstrumentId::from("BYBIT.BTCUSDTP");
    let packets = HistoricalMarketDataReader::new(Some(root))?.load_packets(
        &instrument,
        1_792_981_807_693_882_737,
        1_792_981_879_701_831_527,
    )?;
    let feeds = [serde_json::from_value(
        serde_json::json!({"instrument": instrument.as_str()}),
    )?];
    let mut engine = MarketDataEngine::from_signal_configs_and_feeds(
        &[],
        &feeds,
        &SignalRegistry::with_builtins(),
    )?;

    let mut best_bids = Vec::new();
    for packet in packets {
        let timestamp = packet.timestamp();
        for update in packet.into_updates() {
            engine.on_update(update);
        }
        if timestamp >= 1_792_981_879_604_635_038 {
            best_bids.push((timestamp, engine.feeds[&instrument].best_bid().unwrap()));
        }
    }

    assert_eq!(
        best_bids,
        [
            (1_792_981_879_604_635_038, BookLevel::new(79594.5, 0.001)),
            (1_792_981_879_604_745_719, BookLevel::new(79594.5, 0.001)),
            (1_792_981_879_604_819_228, BookLevel::new(79594.8, 0.002)),
            (1_792_981_879_624_539_040, BookLevel::new(79594.9, 0.001)),
        ]
    );
    Ok(())
}
