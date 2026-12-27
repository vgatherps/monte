use crate::prelude::*;

#[derive(Params)]
struct BlockchainParams {
    instrument: InstrumentId,
}

pub(crate) struct BlockchainSignal {
    instrument: InstrumentId,
    transaction_hash: Option<String>,
}

#[derive(Io)]
pub(crate) struct BlockchainIo<'a> {
    block_number: Output<'a, Number>,
    transaction_index: Output<'a, Number>,
    log_index: Output<'a, Number>,
    transaction_hash: Output<'a, String>,
}

/// Blockchain metadata on the latest book update for an instrument.
#[signal(name = "Blockchain")]
impl BlockchainSignal {
    #[init]
    fn init(params: BlockchainParams) -> Result<Self, BuildError> {
        Ok(Self { instrument: params.instrument, transaction_hash: None })
    }

    #[on(book(instrument))]
    fn update(&mut self, io: BlockchainIo<'_>, event: &FeedBookUpdate<'_>) {
        let feed = event.feed;
        io.block_number.set_or_invalidate(feed.block_number().map(|n| Number::Integer(n.into())));
        io.transaction_index.set_or_invalidate(feed.transaction_index().map(|n| Number::Integer(n.into())));
        io.log_index.set_or_invalidate(feed.log_index().map(|n| Number::Integer(n.into())));
        // Copying the text on every update is slow, and one transaction spans many.
        if self.transaction_hash.as_deref() == feed.transaction_hash() { return; }
        if let Some(hash) = feed.transaction_hash() {
            hash.clone_into(self.transaction_hash.get_or_insert_default());
            io.transaction_hash.set(hash.to_owned());
        } else {
            self.transaction_hash = None;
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
        use crate::author::{Io, Storage};
        use std::cell::Cell;

        let mut signal = BlockchainSignal::init(BlockchainParams { instrument: "EX.A".into() }).unwrap();
        let mut feed = Feed::new("EX.A");
        let ctx = crate::SignalContext::new(Default::default(), vec![]);
        let mut storage = Storage::new(4);
        let mut publish = |log, hash: &str| {
            let update = BookUpdate::new(1, Side::Buy, 9., 0., 1.).with_blockchain_attrs(
                BlockchainAttrs::new(77, 12, log).with_transaction_hash(hash),
            );
            feed.apply_book_update(&update);
            let flags = [const { Cell::new(0) }; 4];
            let call = storage.call(&ctx, &[0, 1, 2, 3], &flags);
            signal.update(BlockchainIo::view(&call), &FeedBookUpdate::new(&feed, update));
            flags[3].get() != 0
        };
        assert!(publish(34, "0xa"));
        assert!(!publish(35, "0xa"));
        assert!(publish(35, "0xb"));
    }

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

        let mut publish = |attrs| {
            let update = BookUpdate::new(2, Side::Buy, 9., 6., 7.).with_blockchain_attrs(attrs);
            feed.apply_book_update(&update);
            runtime.on_book_update(&FeedBookUpdate::new(&feed, update))
        };
        assert!(publish(BlockchainAttrs::new(77_013_785, 12, 34).with_transaction_hash("0xabcdef")).is_empty());
        let next = publish(BlockchainAttrs::new(77_013_785, 12, 35).with_transaction_hash("0xabcdef"));
        assert_eq!(next.len(), 1);
        assert_notification(&next, "chain.log_index", true, false);
        let missing = publish(BlockchainAttrs::new_optional(77_013_785, None, 35));
        assert_eq!(missing.len(), 2);
        assert_notification(&missing, "chain.transaction_hash", false, true);
        assert_notification(&missing, "chain.transaction_index", false, true);
    }
}
