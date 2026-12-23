//! Applies trades to a feed's book before the venue's depth shows them.
//!
//! Each level a trade lowers keeps the quantity depth last stated, and the
//! trades depth has not included yet. The book shows one less the other.

use crate::{BookUpdate, CrossingEvidence, Feed, TradeUpdate, quantity_at};
use monte_core::{Side, Timestamp};

const QTY_EPSILON: f64 = 1e-9;

/// A level lowered by trades depth has not shown yet.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoweredLevel {
    side: Side,
    price: f64,
    /// The quantity depth last stated.
    stated: f64,
    trades: Vec<LeadingTrade>,
}

#[derive(Clone, Debug, PartialEq)]
struct LeadingTrade {
    /// What it took: infinite for a level it printed through.
    size: f64,
    venue_timestamp_ns: Option<Timestamp>,
}

impl LoweredLevel {
    fn is_at(&self, side: Side, price: f64) -> bool {
        self.side == side && self.price == price
    }

    /// Take depth's `stated` quantity. A new quantity stands as stated. The
    /// same one may predate a trade, so only depth stamped later settles it.
    fn settle(&mut self, venue_timestamp_ns: Option<Timestamp>, stated: f64) {
        let unchanged = stated == self.stated;
        self.stated = stated;
        self.trades.retain(|trade| {
            unchanged
                && matches!(
                    (venue_timestamp_ns, trade.venue_timestamp_ns),
                    (Some(depth), Some(trade)) if depth <= trade
                )
        });
    }

    fn remaining(&self) -> f64 {
        self.trades.iter().fold(self.stated, |quantity, trade| {
            let left = quantity - trade.size;
            if left <= QTY_EPSILON { 0.0 } else { left }
        })
    }
}

impl Feed {
    /// Apply a trade the venue printed before the book message showing it.
    ///
    /// The trade reduces the level at its price. It also proves every level
    /// it printed through is gone: a buy at 101 lifted all the offers below
    /// 101, whatever size the print itself shows. Those levels are not
    /// reported as `remove_stale_orders` reports its own, since on a venue
    /// whose trades lead its book a trade through the touch is the expected
    /// gap rather than a missed removal. Returns whether the book changed.
    ///
    /// The next depth messages settle it: see `settle_leading_trades`.
    pub fn apply_trade_impact(
        &mut self,
        trade: &TradeUpdate,
        venue_timestamp_ns: Option<Timestamp>,
    ) -> bool {
        if trade.size <= 0.0 {
            return false;
        }
        let evidence = CrossingEvidence::Trade { price: trade.price };
        let taken = |side: Side, price: f64| {
            if evidence.crosses(side, price) {
                Some(f64::INFINITY)
            } else {
                (side != trade.side && price == trade.price).then_some(trade.size)
            }
        };
        let mut lowered = std::mem::take(&mut self.lowered);
        for side in [Side::Buy, Side::Sell] {
            for level in self.levels(side) {
                if taken(side, level.price).is_none() {
                    break;
                }
                if !lowered.iter().any(|known| known.is_at(side, level.price)) {
                    lowered.push(LoweredLevel {
                        side,
                        price: level.price,
                        stated: level.quantity(),
                        trades: Vec::new(),
                    });
                }
            }
        }
        let mut changed = false;
        // Includes levels earlier trades emptied, which this one also took from.
        for level in &mut lowered {
            if let Some(size) = taken(level.side, level.price) {
                level.trades.push(LeadingTrade {
                    size,
                    venue_timestamp_ns,
                });
                changed |= self.show_lowered(level);
            }
        }
        self.lowered = lowered;
        changed
    }

    /// Settle the lowered levels against a depth message just applied. A level
    /// it leaves out is as if named at the quantity depth last stated.
    pub(crate) fn settle_leading_trades(
        &mut self,
        venue_timestamp_ns: Option<Timestamp>,
        changes: &[BookUpdate],
    ) {
        if self.lowered.is_empty() {
            return;
        }
        let mut lowered = std::mem::take(&mut self.lowered);
        lowered.retain_mut(|level| {
            let stated = changes
                .iter()
                .rfind(|change| level.is_at(change.side, change.price))
                .map_or(level.stated, |change| change.qty_after);
            level.settle(venue_timestamp_ns, stated);
            // An order resting through the level proves it gone.
            let other = level.side.opposite();
            let gone = self.levels(other).front().is_some_and(|best| {
                let (side, price) = (other, best.price);
                CrossingEvidence::RestingOrder { side, price }.crosses(level.side, level.price)
            });
            if !gone {
                self.show_lowered(level);
            }
            !gone && !level.trades.is_empty()
        });
        self.lowered = lowered;
    }

    /// Rest what remains of `level` on the book. Returns whether that changed it.
    fn show_lowered(&mut self, level: &LoweredLevel) -> bool {
        let remaining = level.remaining();
        if quantity_at(self.levels(level.side), level.side, level.price) == remaining {
            return false;
        }
        match level.side {
            Side::Buy => self.buy_book.set_level_quantity(level.price, remaining),
            Side::Sell => self.sell_book.set_level_quantity(level.price, remaining),
        };
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FeedBookLevel, MultiLevelBookUpdate};

    const MS: Timestamp = 1_000_000;

    /// Bids 100x10 and 99x4, asks 101x10, 102x5, and 103x7.
    fn feed() -> Feed {
        Feed::from_levels(
            "BYBIT.MONUSDTP",
            vec![
                FeedBookLevel::aggregate(100.0, 10.0),
                FeedBookLevel::aggregate(99.0, 4.0),
            ],
            vec![
                FeedBookLevel::aggregate(101.0, 10.0),
                FeedBookLevel::aggregate(102.0, 5.0),
                FeedBookLevel::aggregate(103.0, 7.0),
            ],
        )
    }

    /// A buy received and stamped `at` milliseconds.
    fn buy(feed: &mut Feed, at: u64, price: f64, size: f64) {
        feed.apply_trade_impact(
            &TradeUpdate::new(at * MS, Side::Buy, price, size),
            Some(at * MS),
        );
    }

    /// A book message received at `at` and stamped `venue`, in milliseconds.
    fn book(feed: &mut Feed, at: u64, venue: Option<u64>, changes: &[(Side, f64, f64)]) {
        let changes = changes
            .iter()
            .map(|&(side, price, quantity)| BookUpdate::new(at * MS, side, price, 0.0, quantity))
            .collect::<Vec<_>>();
        feed.apply_multi_level_book_update_uncrossed(
            &MultiLevelBookUpdate::new(at * MS, changes),
            venue.map(|venue| venue * MS),
        );
    }

    fn asks(feed: &Feed) -> Vec<(f64, f64)> {
        feed.sell_book()
            .levels()
            .iter()
            .map(|level| (level.price, level.quantity()))
            .collect()
    }

    const ELSEWHERE: (Side, f64, f64) = (Side::Buy, 99.0, 6.0);

    #[test]
    fn a_later_message_that_leaves_out_a_traded_level_restores_it() {
        let mut feed = feed();
        buy(&mut feed, 100, 101.0, 10.0);
        assert_eq!(feed.best_ask().unwrap().price, 102.0);

        book(&mut feed, 110, Some(101), &[ELSEWHERE]);

        assert_eq!(asks(&feed), [(101.0, 10.0), (102.0, 5.0), (103.0, 7.0)]);
        assert!(feed.lowered.is_empty());
    }

    /// Leaving the ask at 101 out reads the same as naming it at its last 10.
    #[test]
    fn an_omitted_level_settles_as_if_named_unchanged() {
        for (venue, expected) in [
            (Some(99), 6.0),
            (Some(100), 6.0),
            (Some(101), 10.0),
            (None, 10.0),
        ] {
            for changes in [&[ELSEWHERE][..], &[ELSEWHERE, (Side::Sell, 101.0, 10.0)]] {
                let mut feed = feed();
                buy(&mut feed, 100, 101.0, 4.0);
                book(&mut feed, 110, venue, changes);
                assert_eq!(feed.sell_book().quantity_at(101.0), expected, "{venue:?}");
            }
        }
    }

    #[test]
    fn a_new_quantity_stands_as_stated() {
        for venue in [Some(99), Some(100), Some(101), None] {
            for stated in [12.0, 7.0, 0.0] {
                let mut feed = feed();
                buy(&mut feed, 100, 101.0, 4.0);
                book(&mut feed, 110, venue, &[(Side::Sell, 101.0, stated)]);
                assert_eq!(feed.sell_book().quantity_at(101.0), stated, "{venue:?}");
            }
        }
    }

    #[test]
    fn each_trade_settles_on_its_own_time() {
        let mut feed = feed();
        buy(&mut feed, 100, 101.0, 3.0);
        buy(&mut feed, 120, 101.0, 4.0);
        assert_eq!(feed.sell_book().quantity_at(101.0), 3.0);

        book(&mut feed, 121, Some(110), &[ELSEWHERE]);
        assert_eq!(feed.sell_book().quantity_at(101.0), 6.0);

        book(&mut feed, 131, Some(130), &[ELSEWHERE]);
        assert_eq!(feed.sell_book().quantity_at(101.0), 10.0);
    }

    /// The first trade empties the ask at 101 and the second prints through
    /// it. A message between them must not bring back what the second took.
    #[test]
    fn a_later_trade_through_an_emptied_level_keeps_it_off() {
        let mut feed = feed();
        buy(&mut feed, 100, 101.0, 10.0);
        buy(&mut feed, 120, 102.0, 1.0);

        book(&mut feed, 121, Some(110), &[ELSEWHERE]);

        assert_eq!(asks(&feed), [(102.0, 4.0), (103.0, 7.0)]);
    }

    #[test]
    fn every_level_a_sweep_took_is_restored_unless_the_message_names_it() {
        let mut feed = feed();
        buy(&mut feed, 100, 102.0, 5.0);
        assert_eq!(asks(&feed), [(103.0, 7.0)]);

        book(&mut feed, 110, Some(110), &[(Side::Sell, 101.0, 0.0)]);
        assert_eq!(asks(&feed), [(102.0, 5.0), (103.0, 7.0)]);
    }

    /// A bid now rests at 101.5, so the offer at 101 is gone although no
    /// message says so, then or later.
    #[test]
    fn a_level_the_other_side_now_rests_through_is_not_restored() {
        for venue in [Some(100), Some(110)] {
            let mut feed = feed();
            buy(&mut feed, 100, 101.0, 10.0);
            book(&mut feed, 110, venue, &[(Side::Buy, 101.5, 2.0)]);
            book(&mut feed, 120, Some(120), &[(Side::Buy, 101.5, 0.0)]);
            assert_eq!(asks(&feed), [(102.0, 5.0), (103.0, 7.0)], "{venue:?}");
        }
    }

    #[test]
    fn a_single_level_update_restores_as_a_batch_does() {
        let mut feed = feed();
        buy(&mut feed, 100, 101.0, 10.0);
        feed.apply_book_update_uncrossed(
            &BookUpdate::new(110 * MS, Side::Buy, 99.0, 4.0, 6.0),
            Some(110 * MS),
        );
        assert_eq!(feed.sell_book().quantity_at(101.0), 10.0);
    }

    /// A restored level past the depth cap is trimmed as any other is.
    #[test]
    fn a_restored_level_past_the_depth_cap_is_trimmed() {
        let level = |price| FeedBookLevel::aggregate(price, 1.0);
        let mut feed = Feed::from_levels(
            "BYBIT.MONUSDTP",
            vec![level(100.0)],
            (0..30)
                .map(|i| level(101.0 + f64::from(i)))
                .collect::<Vec<_>>(),
        )
        .with_max_book_depth_bps(Some(50.0));
        let kept = feed.sell_book().levels().len();
        // Prints through the whole side, then the venue shows it untouched.
        buy(&mut feed, 100, 200.0, 1.0);
        assert!(feed.sell_book().levels().is_empty());
        book(&mut feed, 2_000, None, &[(Side::Sell, 100.5, 1.0)]);
        assert_eq!(feed.sell_book().levels().len(), kept);
        assert_eq!(feed.best_ask().unwrap().price, 100.5);
    }
}
