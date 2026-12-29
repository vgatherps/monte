use crate::prelude::*;

#[derive(Params)]
pub(crate) struct BlockchainSignal {
    instrument: InstrumentId,
}

#[derive(Io)]
pub(crate) struct BlockchainIo<'a> {
    block_number: Output<'a, i128>,
    transaction_index: Output<'a, i128>,
    log_index: Output<'a, i128>,
    transaction_hash: Output<'a, String>,
}

/// Blockchain metadata on the latest book update for an instrument.
#[signal(name = "Blockchain", params = Self)]
impl BlockchainSignal {
    #[on(book(instrument))]
    fn update(&mut self, io: BlockchainIo<'_>, event: &FeedBookUpdate<'_>) {
        let feed = event.feed;
        io.block_number
            .write_or_invalidate(feed.block_number().map(Into::into));
        io.transaction_index
            .write_or_invalidate(feed.transaction_index().map(Into::into));
        io.log_index
            .write_or_invalidate(feed.log_index().map(Into::into));
        if let Some(hash) = feed.transaction_hash() {
            io.transaction_hash.write_str(hash);
        } else {
            io.transaction_hash.invalidate();
        }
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
    fn repeated_book_updates_do_not_write_the_same_hash_again() {
        let mut graph = SignalGraph::from_configs(
            &[signal_config(
                "chain",
                "Blockchain",
                vec![("instrument", "EX.A".into())],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        let mut feed = Feed::new("EX.A");
        graph.apply_feed_subscriptions(&mut feed);
        let mut publish = |log, hash: &str| {
            let update = BookUpdate::new(1, Side::Buy, 9., 0., 1.).with_blockchain_attrs(
                BlockchainAttrs::new(77, 12, log).with_transaction_hash(hash),
            );
            feed.apply_book_update(&update);
            graph
                .on_book_update(&FeedBookUpdate::new(&feed, update))
                .iter()
                .any(|note| note.id.as_str() == "chain.transaction_hash")
        };
        assert!(publish(34, "0xa"));
        assert!(!publish(35, "0xa"));
        assert!(publish(35, "0xb"));
    }

    #[test]
    fn one_book_update_publishes_all_available_chain_attributes() {
        let mut runtime = SignalGraph::from_configs(
            &[signal_config(
                "chain",
                "Blockchain",
                vec![("instrument", "EX.A".into())],
            )],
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

        assert_notification(&updates, "chain.block_number");
        assert_notification(&updates, "chain.transaction_index");
        assert_notification(&updates, "chain.log_index");
        assert_notification(&updates, "chain.transaction_hash");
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

        let mut publish = |attrs| {
            let update = BookUpdate::new(2, Side::Buy, 9., 6., 7.).with_blockchain_attrs(attrs);
            feed.apply_book_update(&update);
            runtime.on_book_update(&FeedBookUpdate::new(&feed, update))
        };
        assert!(
            publish(BlockchainAttrs::new(77_013_785, 12, 34).with_transaction_hash("0xabcdef"))
                .is_empty()
        );
        let next =
            publish(BlockchainAttrs::new(77_013_785, 12, 35).with_transaction_hash("0xabcdef"));
        assert_eq!(next.len(), 1);
        assert_notification(&next, "chain.log_index");
        let missing = publish(BlockchainAttrs::new_optional(77_013_785, None, 35));
        assert_eq!(missing.len(), 2);
        assert_notification(&missing, "chain.transaction_hash");
        assert_notification(&missing, "chain.transaction_index");

        let recovered = publish(
            BlockchainAttrs::new_optional(77_013_785, None, 35).with_transaction_hash("0xabcdef"),
        );
        assert_notification(&recovered, "chain.transaction_hash");
        assert!(runtime.is_valid(&"chain.transaction_hash".into()));
    }
}
