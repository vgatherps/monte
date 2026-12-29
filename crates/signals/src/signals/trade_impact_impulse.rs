use super::side_sign;
use crate::prelude::*;
use monte_feed::Feed;

#[derive(Params)]
struct ImpactParams {
    instrument: InstrumentId,
    #[param(default = 0.5, min = 0)]
    power: f64,
}

#[derive(Io)]
pub(crate) struct ImpactIo<'a> {
    total: Output<'a, f64>,
}

fn weight(event: &FeedTradeUpdate<'_>, power: f64) -> Option<f64> {
    let notional = event.update.price * event.update.size;
    if !notional.is_finite() || notional <= 0.0 {
        return None;
    }
    let weight = if power == 0.0 {
        1.0
    } else if (power - 0.5).abs() < f64::EPSILON {
        notional.sqrt()
    } else if (power - 1.0).abs() < f64::EPSILON {
        notional
    } else {
        libm::pow(notional, power)
    };
    weight.is_finite().then_some(weight)
}

fn accumulate(total: &mut f64, contribution: f64, out: Output<'_, f64>) {
    if contribution.is_finite() {
        *total += contribution;
        // Even a trade at the midpoint wakes readers. Overflow invalidates until cleanup.
        out.write_noeq(*total);
    }
}

pub(crate) struct SignedPowerNotionalImpulseSignal {
    instrument: InstrumentId,
    power: f64,
    total: f64,
}

/// Sum signed trade notionals raised to a power within each packet.
#[signal(name = "SignedPowerNotionalImpulse")]
impl SignedPowerNotionalImpulseSignal {
    #[init]
    fn init(params: ImpactParams) -> Result<Self, BuildError> {
        Ok(Self {
            instrument: params.instrument,
            power: params.power,
            total: 0.0,
        })
    }

    #[on(trade(instrument))]
    fn trade(&mut self, io: ImpactIo<'_>, event: &FeedTradeUpdate<'_>) {
        if self.total.is_finite()
            && let Some(w) = weight(event, self.power)
        {
            accumulate(&mut self.total, side_sign(event.update.side) * w, io.total);
        }
    }

    #[on(startup, after_packet)]
    fn reset(&mut self, io: ImpactIo<'_>) {
        self.total = 0.0;
        io.total.write(0.0);
    }
}

#[derive(Io)]
pub(crate) struct TradeImpactIo<'a> {
    after: AfterPacket<'a>,
    total: Output<'a, f64>,
}

pub(crate) struct TradeImpactBpsImpulseSignal {
    instrument: InstrumentId,
    power: f64,
    total: f64,
    pre_mid: Option<f64>,
    // A linked removal may leave one side empty, so its new midpoint can be absent.
    pending_post_fill_mid: Option<Option<f64>>,
}

/// Sum weighted distances from each trade's pre-trade midpoint in basis points.
#[signal(name = "TradeImpactBpsImpulse")]
impl TradeImpactBpsImpulseSignal {
    #[init]
    fn init(params: ImpactParams) -> Result<Self, BuildError> {
        Ok(Self {
            instrument: params.instrument,
            power: params.power,
            total: 0.0,
            pre_mid: None,
            pending_post_fill_mid: None,
        })
    }

    #[on(book(instrument))]
    fn book(&mut self, event: &FeedBookUpdate<'_>) {
        if event.is_trade_order {
            self.pending_post_fill_mid = Some(feed_midpoint(event.feed));
        } else if !event.is_synthetic {
            self.pre_mid = feed_midpoint(event.feed);
        }
    }

    #[on(trade(instrument))]
    fn trade(&mut self, io: TradeImpactIo<'_>, event: &FeedTradeUpdate<'_>) {
        let pre_mid = self.pre_mid;
        if let Some(post_fill_mid) = self.pending_post_fill_mid.take() {
            self.pre_mid = post_fill_mid;
        }
        if let Some(mid) = pre_mid
            && self.total.is_finite()
            && let Some(w) = weight(event, self.power)
        {
            let bps = ((event.update.price - mid) / mid) * 10_000.0;
            accumulate(&mut self.total, bps * w, io.total);
            if self.total != 0. {
                io.after.schedule();
            }
        }
    }

    #[on(startup, after_packet(manual))]
    fn reset(&mut self, io: TradeImpactIo<'_>) {
        self.total = 0.0;
        io.total.write(0.0);
    }
}

fn feed_midpoint(feed: &Feed) -> Option<f64> {
    let bid = feed.buy_book().best()?.price;
    let ask = feed.sell_book().best()?.price;
    if !bid.is_finite() || !ask.is_finite() || bid <= 0.0 || ask <= 0.0 || bid > ask {
        return None;
    }
    let mid = 0.5 * (bid + ask);
    (mid.is_finite() && mid > 0.0).then_some(mid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{apply_book, assert_signal_number_close, signal_config},
    };
    use monte_core::{Side, SignalId};
    use monte_feed::{BookUpdate, FeedBookLevel, TradeUpdate};
    use serde_json::Value;

    #[test]
    fn signed_power_notional_accumulates_and_resets_after_packet() {
        let mut runtime = SignalGraph::from_configs(
            &[signal_config(
                "flow",
                "SignedPowerNotionalImpulse",
                vec![("instrument", "EX.A".into())],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        runtime.on_trade_update(&FeedTradeUpdate {
            feed: &feed,
            book_reduction: 0.0,
            book_trade: true,
            update: TradeUpdate {
                timestamp: 1,
                price: 100.0,
                size: 4.0, // notional 400 -> sqrt = 20
                side: Side::Buy,
            },
        });
        assert_signal_number_close(&runtime, "flow", 20.0);

        runtime.on_trade_update(&FeedTradeUpdate {
            feed: &feed,
            book_reduction: 0.0,
            book_trade: true,
            update: TradeUpdate {
                timestamp: 1,
                price: 100.0,
                size: 1.0, // notional 100 -> -sqrt = -10
                side: Side::Sell,
            },
        });
        assert_signal_number_close(&runtime, "flow", 10.0);

        runtime.on_after_packet();
        assert_signal_number_close(&runtime, "flow", 0.0);
    }

    #[test]
    fn packet_overflow_invalidates_until_cleanup() {
        let mut runtime = SignalGraph::from_configs(
            &[signal_config(
                "imp",
                "SignedPowerNotionalImpulse",
                vec![("instrument", "EX.A".into()), ("power", 154.0.into())],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let id = SignalId::from("imp");
        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        let buy = FeedTradeUpdate::new(&feed, TradeUpdate::new(1, Side::Buy, 100.0, 1.0));
        // Each buy contributes 1e308, but the pair exceeds f64::MAX.
        runtime.on_trade_update(&buy);
        assert!(runtime.is_valid(&id));
        runtime.on_trade_update(&buy);
        assert!(!runtime.is_valid(&id));
        runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(1, Side::Sell, 100.0, 1.0),
        ));
        assert!(!runtime.is_valid(&id));
        runtime.on_after_packet();
        assert!(runtime.is_valid(&id));
        assert_signal_number_close(&runtime, "imp", 0.0);
        runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(2, Side::Buy, 1.0, 1.0),
        ));
        assert_signal_number_close(&runtime, "imp", 1.0);
    }

    fn impact_runtime() -> SignalGraph {
        SignalGraph::from_configs(
            &[signal_config(
                "impact",
                "TradeImpactBpsImpulse",
                vec![("instrument", "EX.A".into()), ("power", Value::from(0.0))],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap()
    }

    #[test]
    fn impact_bps_uses_pre_trade_non_synthetic_mid() {
        let mut runtime = impact_runtime();
        // Set pre_mid = 100.0
        apply_book(&mut runtime, "EX.A", 99.9, 100.1);

        // Synthetic book update should NOT overwrite pre_mid.
        let mut moved = Feed::from_levels(
            "EX.A",
            vec![FeedBookLevel::aggregate(100.4, 1.0)],
            vec![FeedBookLevel::aggregate(100.6, 1.0)],
        );
        runtime.apply_feed_subscriptions(&mut moved);
        let mut syn_ev =
            FeedBookUpdate::new(&moved, BookUpdate::new(2, Side::Sell, 100.6, 1.0, 0.0));
        syn_ev.is_synthetic = true;
        runtime.on_book_update(&syn_ev);

        // Trade sweeps up to 100.05 -> +5.0 bps above pre_mid 100.0.
        runtime.on_trade_update(&FeedTradeUpdate {
            feed: &moved,
            book_reduction: 0.0,
            book_trade: true,
            update: TradeUpdate {
                timestamp: 2,
                price: 100.05,
                size: 2.0,
                side: Side::Buy,
            },
        });
        assert_signal_number_close(&runtime, "impact", 5.0);

        runtime.on_after_packet();
        assert_signal_number_close(&runtime, "impact", 0.0);
    }

    #[test]
    fn linked_fills_use_the_midpoint_before_each_removal() {
        let mut runtime = impact_runtime();
        crate::test_support::apply_book_from_levels(
            &mut runtime,
            "EX.A",
            vec![(99.0, 1.0)],
            vec![(101.0, 1.0), (105.0, 1.0)],
        );
        for (price, remaining_asks) in [
            (101.0, vec![FeedBookLevel::aggregate(105.0, 1.0)]),
            (105.0, vec![]),
        ] {
            let mut feed = Feed::from_levels(
                "EX.A",
                vec![FeedBookLevel::aggregate(99.0, 1.0)],
                remaining_asks,
            );
            runtime.apply_feed_subscriptions(&mut feed);
            let mut removal =
                FeedBookUpdate::new(&feed, BookUpdate::new(2, Side::Sell, price, 1.0, 0.0));
            removal.is_trade_order = true;
            runtime.on_book_update(&removal);
            runtime.on_trade_update(&FeedTradeUpdate::new(
                &feed,
                TradeUpdate::new(2, Side::Buy, price, 1.0),
            ));
        }
        assert_signal_number_close(&runtime, "impact", 100.0 + 3.0 / 102.0 * 10_000.0);
    }
}
