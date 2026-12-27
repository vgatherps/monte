use crate::prelude::*;

#[derive(Params)]
pub(crate) struct BlockchainSignal {
    instrument: InstrumentId,
}

#[derive(Io)]
pub(crate) struct BlockchainIo<'a> {
    block_number: Output<'a, Number>,
    transaction_index: Output<'a, Number>,
    log_index: Output<'a, Number>,
    transaction_hash: Output<'a, String>,
}

/// Blockchain metadata on the latest book update for an instrument.
#[signal(name = "Blockchain", params = Self)]
impl BlockchainSignal {
    #[on(book(instrument))]
    fn update(&mut self, io: BlockchainIo<'_>, event: &FeedBookUpdate<'_>) {
        let feed = event.feed;
        io.block_number.set_or_invalidate(feed.block_number().map(|n| Number::Integer(n.into())));
        io.transaction_index.set_or_invalidate(feed.transaction_index().map(|n| Number::Integer(n.into())));
        io.log_index.set_or_invalidate(feed.log_index().map(|n| Number::Integer(n.into())));
        io.transaction_hash.set_or_invalidate(feed.transaction_hash().map(str::to_owned));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_notification, signal_config},
    };
    use monte_core::{Side, SignalId};
    use monte_feed::{BlockchainAttrs, BookUpdate, Feed, FeedBookLevel, FeedBookUpdate};

    #[test]
    fn one_book_update_publishes_all_available_chain_attributes() {
        let mut runtime = SignalGraph::from_configs(
            &[signal_config("chain", "Blockchain", vec![("instrument", "EX.A".into())])],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        let mut feed = Feed::from_levels(
            "EX.A",
            vec![FeedBookLevel::aggregate(9.0, 5.0)],
            vec![FeedBookLevel::aggregate(10.0, 7.0)],
        );
        let update = BookUpdate::new(1, Side::Buy, 9.0, 5.0, 6.0).with_blockchain_attrs(
            BlockchainAttrs::new(77_013_785, 12, 34).with_transaction_hash("0xabcdef"),
        );
        feed.apply_book_update(&update);
        runtime.apply_feed_subscriptions(&mut feed);
        let updates = runtime.on_book_update(&FeedBookUpdate::new(&feed, update));

        assert_notification(&updates, "chain.block_number", true, true);
        assert_notification(&updates, "chain.transaction_index", true, true);
        assert_notification(&updates, "chain.log_index", true, true);
        assert_notification(&updates, "chain.transaction_hash", true, true);
        assert_eq!(
            runtime.signal_value(&SignalId::from("chain.block_number")),
            Some(SignalValue::Integer(77_013_785))
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from("chain.transaction_index")),
            Some(SignalValue::Integer(12))
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from("chain.log_index")),
            Some(SignalValue::Integer(34))
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from("chain.transaction_hash")),
            Some(SignalValue::Text("0xabcdef".to_owned()))
        );
    }
}
