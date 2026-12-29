use crate::prelude::*;

#[derive(Params)]
struct CountParams {
    instrument: InstrumentId,
}

pub(crate) struct MarketDataCountsSignal {
    instrument: InstrumentId,
    packets: i128,
    updates: i128,
    counted_packet: bool,
}

#[derive(Io)]
pub(crate) struct CountsIo<'a> {
    after: AfterPacket<'a>,
    packets: Output<'a, i128>,
    updates: Output<'a, i128>,
}

/// Count source book and trade updates and the packets that carried them.
#[signal(name = "MarketDataCounts")]
impl MarketDataCountsSignal {
    #[init]
    fn init(params: CountParams) -> Result<Self, BuildError> {
        Ok(Self {
            instrument: params.instrument,
            packets: 0,
            updates: 0,
            counted_packet: false,
        })
    }

    #[on(startup)]
    fn start(&mut self, io: CountsIo<'_>) {
        io.packets.write(0);
        io.updates.write(0);
    }

    #[on(book(instrument))]
    fn book(&mut self, io: CountsIo<'_>, event: &FeedBookUpdate<'_>) {
        if !event.is_synthetic {
            self.count(io);
        }
    }

    #[on(trade(instrument))]
    fn trade(&mut self, io: CountsIo<'_>, _: &FeedTradeUpdate<'_>) {
        self.count(io);
    }

    fn count(&mut self, io: CountsIo<'_>) {
        if !self.counted_packet {
            io.after.schedule();
            self.counted_packet = true;
            self.packets += 1;
            io.packets.write(self.packets);
        }
        self.updates += 1;
        io.updates.write(self.updates);
    }

    #[on(after_packet(manual))]
    fn rearm(&mut self) {
        self.counted_packet = false;
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        SignalGraph, SignalRegistry, SignalValue,
        test_support::{apply_book, assert_notification, signal_config},
    };
    use monte_core::{Side, SignalId};
    use monte_feed::{
        Feed, FeedBookUpdate, FeedMultiLevelBookUpdate, FeedTradeUpdate, TradeUpdate,
    };

    fn graph() -> SignalGraph {
        SignalGraph::from_configs(
            &[signal_config(
                "counts",
                "MarketDataCounts",
                vec![("instrument", "EX.A".into())],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap()
    }

    fn assert_counts(runtime: &SignalGraph, packets: i128, updates: i128) {
        for (id, count) in [("counts.packets", packets), ("counts.updates", updates)] {
            let id = SignalId::from(id);
            assert!(runtime.is_valid(&id));
            assert_eq!(runtime.signal_value(&id), Some(SignalValue::Integer(count)));
        }
    }

    #[test]
    fn only_the_first_update_in_each_packet_wakes_packet_readers() {
        let mut runtime = graph();
        assert_counts(&runtime, 0, 0);
        let updates = apply_book(&mut runtime, "EX.A", 10.0, 12.0);
        assert_notification(&updates, "counts.packets");
        assert_notification(&updates, "counts.updates");
        assert_counts(&runtime, 1, 1);

        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        let updates = runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(1, Side::Buy, 10.25, 7.5),
        ));
        assert_eq!(updates.len(), 1);
        assert_notification(&updates, "counts.updates");
        assert_counts(&runtime, 1, 2);

        assert!(runtime.on_after_packet().is_empty());
        let updates =
            runtime.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&feed, 2));
        assert_notification(&updates, "counts.packets");
        assert_notification(&updates, "counts.updates");
        assert_counts(&runtime, 2, 3);
    }

    #[test]
    fn synthetic_and_unrelated_updates_do_not_start_a_packet() {
        let mut runtime = graph();
        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        assert!(
            runtime
                .on_book_update(&FeedBookUpdate::synthetic(&feed, 1))
                .is_empty()
        );
        apply_book(&mut runtime, "EX.B", 10.0, 12.0);
        assert_counts(&runtime, 0, 0);
        apply_book(&mut runtime, "EX.A", 10.0, 12.0);
        assert_counts(&runtime, 1, 1);
    }
}
