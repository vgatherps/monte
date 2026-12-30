//! Uniform top-N book additions and cancellations. All views of the same
//! window share one book, one packet matcher and the three unit totals.
use super::passive_flow::{
    Execution, Level, PendingLevels, consume_quantity, valid_book_bbo, visit_levels,
};
use crate::prelude::*;
use monte_core::Side;
use monte_feed::{
    BookUpdate, Feed, FeedBookUpdate, FeedMultiLevelBookUpdate, FeedTradeUpdate,
    MIN_RETAINED_LEVELS,
};

/// The feed's depth cap can drop any level past this many on a side, which
/// would look like a cancellation. A window no deeper never sees that.
const MAX_LEVELS: usize = MIN_RETAINED_LEVELS;

#[derive(Default, Clone, Copy, PartialEq)]
struct BookAmount {
    base: f64,
    notional: f64,
    normalized: f64,
}

impl BookAmount {
    fn accumulate(&mut self, price: f64, qty: f64, depth: f64) {
        self.base += qty;
        self.notional += price * qty;
        if depth > 0. {
            self.normalized += price * qty / depth;
        }
    }
}

impl Value for BookAmount {
    const NAME: &'static str = "BookAmount";
}

#[derive(Io)]
pub(crate) struct AmountIo<'a> {
    amounts: Inputs<'a, BookAmount>,
    value: Output<'a, f64>,
}

macro_rules! amount_signal {
    ($node:ident, $name:literal, $unit:ident) => {
        pub(crate) struct $node;

        #[signal(name = $name)]
        impl $node {
            #[init]
            fn init(_: (), setup: &Setup) -> Result<Self, BuildError> {
                if setup.count("amounts") == 0 {
                    return Err(setup.invalid("amounts", "expected at least one book amount"));
                }
                Ok(Self)
            }

            #[on(change, cleanup)]
            fn read(&mut self, io: AmountIo<'_>) {
                let mut total = 0.;
                for amount in io.amounts.iter() {
                    let Some(amount) = amount else {
                        return io.value.invalidate();
                    };
                    // Matching a later trade can leave a small negative remainder on one side.
                    total += amount.$unit.max(0.);
                }
                io.value.write(total);
            }
        }
    };
}

amount_signal!(AmountBaseSignal, "AmountBase", base);
amount_signal!(AmountNotionalSignal, "AmountNotional", notional);
amount_signal!(AmountNormalizedSignal, "AmountNormalized", normalized);

#[derive(Default, PartialEq)]
struct Flow {
    add: BookAmount,
    cancel: BookAmount,
}

#[derive(Default, PartialEq)]
struct Activity {
    bid: Flow,
    ask: Flow,
}

impl Activity {
    fn side(&mut self, side: Side) -> &mut Flow {
        match side {
            Side::Buy => &mut self.bid,
            Side::Sell => &mut self.ask,
        }
    }
}

#[derive(Default)]
struct Packet {
    activity: Activity,
    // An early execution has no published contribution. A later execution
    // needs the original book depth to reverse exactly the matched quantity.
    trades: PendingLevels<()>,
    removals: PendingLevels<f64>,
    linked: Option<Linked>,
}

struct Linked {
    side: Side,
    price: f64,
    before: f64,
    removed: f64,
    depth: f64,
}

impl Packet {
    fn clear(&mut self) {
        self.activity = Activity::default();
        self.trades.clear();
        self.removals.clear();
        self.linked = None;
    }

    fn change(
        &mut self,
        side: Side,
        price: f64,
        before: f64,
        after: f64,
        depth: f64,
        passive: bool,
    ) {
        if after > before {
            self.activity
                .side(side)
                .add
                .accumulate(price, after - before, depth);
            return;
        }
        let qty = before - after;
        if let Some(pair) = &mut self.linked
            && pair.side == side
            && pair.price == price
        {
            // The next callback supplies the execution size. Keep the removal
            // private until then so even intra-packet consumers see no false pull.
            pair.before = before;
            pair.removed = qty;
            pair.depth = depth;
            return;
        }
        self.cancel(side, price, before, qty, depth, passive);
    }

    fn cancel(
        &mut self,
        side: Side,
        price: f64,
        before: f64,
        mut qty: f64,
        depth: f64,
        passive: bool,
    ) {
        if passive {
            let level = Level::new(side, price);
            self.trades.consume(level, &mut qty, before, |_, _, _| {});
            if qty > 0. {
                self.removals.push(level, false, before, qty, depth);
            }
        }
        self.activity
            .side(side)
            .cancel
            .accumulate(price, qty, depth);
    }

    fn trade(&mut self, event: &FeedTradeUpdate, mut execution: Execution) {
        if let Some(pair) = self.linked.take() {
            // A linked trade outside the window cannot offset a later visible reduction.
            if pair.removed == 0. {
                return;
            }
            let level = Level::new(pair.side, pair.price);
            let removed = execution.residual(level, pair.before, pair.removed);
            if removed > 0. {
                self.cancel(
                    pair.side,
                    pair.price,
                    pair.before,
                    removed,
                    pair.depth,
                    true,
                );
            }
        }
        let price = event.update.price;
        let level = execution.level;
        let mut qty = execution.remaining;
        if !qty.is_finite() || qty <= 0. || !price.is_finite() || price <= 0. {
            return;
        }
        let side = match event.update.side {
            Side::Buy => Side::Sell,
            Side::Sell => Side::Buy,
        };
        let cancel = &mut self.activity.side(side).cancel;
        self.removals
            .consume(level, &mut qty, 0., |depth, original, remaining| {
                cancel.accumulate(price, remaining - original, *depth);
            });
        if qty > 0. {
            self.trades.push(level, false, qty, qty, ());
        }
    }
}

#[derive(Default)]
struct Window {
    previous: Vec<(f64, f64)>,
    current: Vec<(f64, f64)>,
    depth: f64,
}

impl Window {
    fn load(&mut self, levels: impl Iterator<Item = (f64, f64)>, n: usize) {
        self.current.clear();
        self.depth = 0.;
        self.current.extend(levels.take(n).inspect(|(p, q)| {
            self.depth += p * q;
        }));
    }

    fn advance<const BID: bool>(
        &mut self,
        n: usize,
        sync: bool,
        explicit: &[BookUpdate],
        mut change: impl FnMut(Side, f64, f64, f64),
    ) {
        if !sync {
            let side = if BID { Side::Buy } else { Side::Sell };
            // Ignore levels exposed or displaced solely by the moving boundary.
            let outside = |levels: &[(f64, f64)], price: f64| {
                levels.len() == n
                    && if BID {
                        price < levels[n - 1].0
                    } else {
                        price > levels[n - 1].0
                    }
            };
            visit_levels::<BID>(
                &self.previous,
                self.current.iter().copied(),
                |p, mut before, mut after| {
                    // A missing price outside a full window may still be resting.
                    // Only explicit changes count, from a batch or an order
                    // move. Repeated prices in one batch contribute once, from
                    // their first quantity to their last.
                    let matches = |u: &&BookUpdate| u.side == side && u.price == p;
                    if before == 0. && outside(&self.previous, p) {
                        let Some(first) = explicit.iter().find(matches) else {
                            return;
                        };
                        before = first.qty_before;
                    } else if after == 0. && outside(&self.current, p) {
                        let Some(last) = explicit.iter().rfind(matches) else {
                            return;
                        };
                        after = last.qty_after.max(0.);
                    }
                    if before != after {
                        change(side, p, before, after);
                    }
                },
            );
        }
        std::mem::swap(&mut self.previous, &mut self.current);
    }
}

#[derive(Default)]
struct Book {
    seeded: bool,
    levels: usize,
    passive: bool,
    bid: Window,
    ask: Window,
    packet: Packet,
}

impl Book {
    fn update(
        &mut self,
        feed: &Feed,
        touched: Option<(Side, f64)>,
        explicit: &[BookUpdate],
        snapshot: bool,
        mut execution: Option<&mut Execution>,
    ) {
        if snapshot {
            self.packet.clear();
        }
        let sync = snapshot || !self.seeded;
        let n = self.levels;
        if !sync && let Some((side, price)) = touched {
            let old = match side {
                Side::Buy => &self.bid.previous,
                Side::Sell => &self.ask.previous,
            };
            if old.len() == n
                && match side {
                    Side::Buy => price < old[n - 1].0,
                    Side::Sell => price > old[n - 1].0,
                }
            {
                return;
            }
        }
        let Some((_, bbo)) = valid_book_bbo(feed)
            .filter(|(_, bbo)| bbo.ask_price.is_finite() && bbo.bid_qty > 0. && bbo.ask_qty > 0.)
        else {
            self.seeded = false;
            self.packet.clear();
            return;
        };
        // Trade impact only removes a prefix and reduces the printed level.
        // An unchanged touch therefore means the entire side is unchanged.
        let (bids, asks) = if execution.is_some() {
            (
                self.bid.previous.first() != Some(&(bbo.bid_price, bbo.bid_qty)),
                self.ask.previous.first() != Some(&(bbo.ask_price, bbo.ask_qty)),
            )
        } else {
            (
                sync || !matches!(touched, Some((Side::Sell, _))),
                sync || !matches!(touched, Some((Side::Buy, _))),
            )
        };
        if !bids && !asks {
            return;
        }
        let previous = self.bid.depth + self.ask.depth;
        if bids {
            self.bid.load(
                feed.buy_book()
                    .levels()
                    .iter()
                    .map(|l| (l.price, l.quantity())),
                n,
            );
        }
        if asks {
            self.ask.load(
                feed.sell_book()
                    .levels()
                    .iter()
                    .map(|l| (l.price, l.quantity())),
                n,
            );
        }
        let depth = previous.max(self.bid.depth + self.ask.depth);
        let mut change = |side, price, before, after| {
            if let Some(print) = execution.as_deref_mut() {
                if before > after {
                    let residual = print.residual(Level::new(side, price), before, before - after);
                    self.packet
                        .activity
                        .side(side)
                        .cancel
                        .accumulate(price, residual, depth);
                }
            } else {
                self.packet
                    .change(side, price, before, after, depth, self.passive);
            }
        };
        if bids {
            self.bid.advance::<true>(n, sync, explicit, &mut change);
        }
        if asks {
            self.ask.advance::<false>(n, sync, explicit, change);
        }
        self.seeded = true;
    }
}

#[derive(Params)]
struct ActivityParams {
    instrument: InstrumentId,
    #[param(default = 3, min = 1, lt = (MAX_LEVELS + 1) as f64)]
    levels: usize,
    #[param(default = true)]
    passive_only: bool,
}

pub(crate) struct BookActivitySignal {
    instrument: InstrumentId,
    trades: Option<InstrumentId>,
    book: Book,
}

#[derive(Io)]
pub(crate) struct ActivityIo<'a> {
    after: AfterPacket<'a>,
    bid_add: Output<'a, BookAmount>,
    ask_add: Output<'a, BookAmount>,
    bid_cancel: Output<'a, BookAmount>,
    ask_cancel: Output<'a, BookAmount>,
}

/// Packet additions and cancellations across a uniform top-of-book window.
#[signal(name = "BookActivity")]
impl BookActivitySignal {
    #[init]
    fn init(params: ActivityParams) -> Result<Self, BuildError> {
        let passive = params.passive_only;
        let instrument = params.instrument;
        let book = Book {
            passive,
            levels: params.levels,
            packet: Packet {
                trades: PendingLevels::with_capacity(if passive { 64 } else { 0 }),
                ..Packet::default()
            },
            ..Book::default()
        };
        Ok(Self {
            trades: passive.then(|| instrument.clone()),
            instrument,
            book,
        })
    }

    fn publish(&self, io: ActivityIo<'_>) {
        let packet = &self.book.packet;
        let activity = &packet.activity;
        if packet.linked.is_some()
            || !packet.trades.is_empty()
            || !packet.removals.is_empty()
            || *activity != Activity::default()
        {
            io.after.schedule();
        }
        io.bid_add
            .write_or_invalidate(self.book.seeded.then_some(activity.bid.add));
        io.ask_add
            .write_or_invalidate(self.book.seeded.then_some(activity.ask.add));
        io.bid_cancel
            .write_or_invalidate(self.book.seeded.then_some(activity.bid.cancel));
        io.ask_cancel
            .write_or_invalidate(self.book.seeded.then_some(activity.ask.cancel));
    }

    #[on(book(instrument, BookReach::levels(self.book.levels)))]
    fn book(&mut self, io: ActivityIo<'_>, event: &FeedBookUpdate<'_>) {
        let b = &mut self.book;
        if event.is_synthetic && b.passive && b.seeded {
            // The trade callback already compared and advanced the windows.
            return;
        }
        let touched = event.update.as_ref().map(|u| (u.side, u.price));
        if b.passive && event.is_trade_order {
            b.packet.linked = touched.map(|(side, price)| Linked {
                side,
                price,
                before: 0.,
                removed: 0.,
                depth: 0.,
            });
        }
        b.update(
            event.feed,
            touched.filter(|_| !event.changed_other_levels),
            event.order_move.as_ref().map_or(&[], |levels| levels),
            false,
            None,
        );
        self.publish(io);
    }

    #[on(multi_book(instrument))]
    fn batch(&mut self, io: ActivityIo<'_>, event: &FeedMultiLevelBookUpdate<'_>) {
        self.book
            .update(event.feed, None, &event.updates, event.is_snapshot, None);
        self.publish(io);
    }

    #[on(trade(trades))]
    fn trade(&mut self, io: ActivityIo<'_>, event: &FeedTradeUpdate<'_>) {
        if !event.book_trade {
            return;
        }
        let b = &mut self.book;
        if b.seeded {
            let mut execution = Execution::new(&event.update);
            if b.packet.linked.is_none() {
                b.update(event.feed, None, &[], false, Some(&mut execution));
                // The window never held the printed price, but the feed
                // did. That part of the print is already accounted for.
                if execution.remaining == event.update.size {
                    let mut reduction = event.book_reduction;
                    consume_quantity(
                        &mut reduction,
                        &mut execution.remaining,
                        event.book_reduction,
                    );
                }
            }
            if b.seeded {
                b.packet.trade(event, execution);
            }
        }
        self.publish(io);
    }

    #[on(after_packet)]
    fn reset(&mut self, io: ActivityIo<'_>) {
        self.book.packet.clear();
        if self.book.seeded {
            self.publish(io);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::signal_config;
    use crate::{SignalGraph, SignalRegistry};
    use monte_core::SignalId;
    use monte_feed::{FeedBookLevel, MultiLevelBookUpdate, TradeUpdate};
    use serde_json::json;

    const INST: &str = "EX.A";

    fn build(n: usize) -> (SignalGraph, Feed) {
        let mut configs = Vec::new();
        for (id, passive) in [("passive", true), ("all", false)] {
            configs.push(signal_config(
                id,
                "BookActivity",
                vec![
                    ("instrument", json!(INST)),
                    ("levels", json!(n)),
                    ("passive_only", json!(passive)),
                ],
            ));
            for (unit, kind) in [
                ("base", "AmountBase"),
                ("normalized", "AmountNormalized"),
                ("notional", "AmountNotional"),
            ] {
                for action in ["add", "cancel"] {
                    let sides = ["bid", "ask"].map(|side| {
                        let name = format!("{id}_{side}_{action}_{unit}");
                        let amount = format!("{id}.{side}_{action}");
                        configs.push(signal_config(
                            &name,
                            kind,
                            vec![("amounts", json!([amount]))],
                        ));
                        amount
                    });
                    configs.push(signal_config(
                        &format!("{id}_gross_{action}_{unit}"),
                        kind,
                        vec![("amounts", json!(sides))],
                    ));
                }
            }
        }
        configs.push(signal_config(
            "passive_net_liquidity_notional",
            "Expression",
            vec![
                (
                    "signals",
                    json!([
                        "passive_gross_add_notional",
                        "passive_gross_cancel_notional"
                    ]),
                ),
                ("expression", json!("s0 - s1")),
            ],
        ));
        let mut g = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let mut f = Feed::from_levels(
            INST,
            vec![
                FeedBookLevel::aggregate(100., 10.),
                FeedBookLevel::aggregate(99., 10.),
            ],
            vec![
                FeedBookLevel::aggregate(101., 10.),
                FeedBookLevel::aggregate(102., 10.),
            ],
        );
        g.apply_feed_subscriptions(&mut f);
        assert!(!g.is_valid(&SignalId::from("passive_gross_cancel_base")));
        g.set_now_ns(1);
        g.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&f, 1));
        assert_eq!(num(&g, "passive_gross_cancel_base"), 0.);
        g.on_after_packet();
        g.set_now_ns(2);
        (g, f)
    }

    fn num(g: &SignalGraph, id: &str) -> f64 {
        let id = SignalId::from(id);
        assert!(g.is_valid(&id));
        let Some(SignalValue::Number(x)) = g.signal_value(&id) else {
            panic!("expected number")
        };
        x
    }

    fn ask(g: &mut SignalGraph, f: &mut Feed, p: f64, q: f64) {
        let u = f.update_level_quantity(2, Side::Sell, p, q);
        g.on_book_update(&FeedBookUpdate::new(f, u));
    }

    fn buy(g: &mut SignalGraph, f: &Feed, q: f64) {
        g.on_trade_update(&FeedTradeUpdate::new(
            f,
            TradeUpdate::new(2, Side::Buy, 101., q),
        ));
    }

    #[test]
    fn two_sided_pull_uses_each_transitions_depth_and_resets() {
        let (mut g, mut f) = build(2);
        let u = f.update_level_quantity(2, Side::Buy, 100., 6.);
        g.on_book_update(&FeedBookUpdate::new(&f, u));
        ask(&mut g, &mut f, 101., 6.);
        g.on_before_end_of_packet();
        assert_eq!(num(&g, "passive_bid_cancel_base"), 4.);
        assert_eq!(num(&g, "passive_ask_cancel_base"), 4.);
        assert_eq!(num(&g, "passive_gross_cancel_base"), 8.);
        assert_eq!(num(&g, "passive_net_liquidity_notional"), -804.);
        assert!(
            (num(&g, "passive_gross_cancel_normalized") - 400. / 4020. - 404. / 3620.).abs()
                < 1e-12
        );
        g.on_after_packet();
        assert_eq!(num(&g, "passive_gross_cancel_base"), 0.);
        assert_eq!(num(&g, "passive_net_liquidity_notional"), 0.);
    }

    #[test]
    fn split_fills_survive_other_prices_in_both_arrival_orders() {
        for trade_first in [false, true] {
            let (mut g, mut f) = build(2);
            if trade_first {
                buy(&mut g, &f, 2.);
                buy(&mut g, &f, 1.);
                assert_eq!(num(&g, "passive_gross_cancel_base"), 0.);
            } else {
                ask(&mut g, &mut f, 101., 5.);
                assert_eq!(num(&g, "passive_gross_cancel_base"), 5.);
            }
            ask(&mut g, &mut f, 102., 12.);
            if trade_first {
                ask(&mut g, &mut f, 101., 5.);
            } else {
                buy(&mut g, &f, 2.);
                buy(&mut g, &f, 1.);
            }
            assert_eq!(num(&g, "passive_gross_cancel_base"), 2.);
            assert_eq!(num(&g, "all_gross_cancel_base"), 5.);
            assert_eq!(num(&g, "passive_gross_add_base"), 2.);
            assert_eq!(num(&g, "passive_net_liquidity_notional"), 2.);
            let depth = if trade_first { 4224. } else { 4020. };
            assert!((num(&g, "passive_gross_cancel_normalized") - 202. / depth).abs() < 1e-12);
        }
    }

    #[test]
    fn trades_expire_even_when_no_metric_fired_and_snapshots_restart_the_packet() {
        let (mut g, mut f) = build(2);
        buy(&mut g, &f, 3.);
        g.on_after_packet();
        ask(&mut g, &mut f, 101., 7.);
        assert_eq!(num(&g, "passive_gross_cancel_base"), 3.);
        buy(&mut g, &f, 1.);
        assert_eq!(num(&g, "passive_gross_cancel_base"), 2.);
        g.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&f, 2));
        assert_eq!(num(&g, "passive_gross_cancel_base"), 0.);
        buy(&mut g, &f, 1.);
        ask(&mut g, &mut f, 101., 5.);
        assert_eq!(num(&g, "passive_gross_cancel_base"), 1.);
    }

    #[test]
    fn linked_wipe_matches_its_own_fill_and_keeps_only_the_tail() {
        let (mut g, mut f) = build(2);
        ask(&mut g, &mut f, 101., 8.);
        let u = f.update_level_quantity(2, Side::Sell, 101., 0.);
        let mut event = FeedBookUpdate::new(&f, u);
        event.is_trade_order = true;
        g.on_book_update(&event);
        assert_eq!(num(&g, "passive_gross_cancel_base"), 2.);
        buy(&mut g, &f, 7.);
        assert_eq!(num(&g, "passive_gross_cancel_base"), 3.);
        assert_eq!(num(&g, "all_gross_cancel_base"), 10.);
        assert!(
            (num(&g, "passive_gross_cancel_normalized") - 202. / 4020. - 101. / 3818.).abs()
                < 1e-12
        );
    }

    fn linked_ask(g: &mut SignalGraph, f: &mut Feed, p: f64, q: f64) {
        let update = f.update_level_quantity(2, Side::Sell, p, q);
        let mut event = FeedBookUpdate::new(f, update);
        event.is_trade_order = true;
        g.on_book_update(&event);
    }

    #[test]
    fn consecutive_linked_fills_match_each_others_remainders() {
        let (mut g, mut f) = build(2);
        for (remaining, size) in [(7., 5.), (2., 3.)] {
            linked_ask(&mut g, &mut f, 101., remaining);
            buy(&mut g, &f, size);
            assert_eq!(num(&g, "passive_ask_cancel_base"), 0.);
        }
        ask(&mut g, &mut f, 101., 1.);
        assert_eq!(num(&g, "passive_ask_cancel_base"), 1.);
        assert_eq!(num(&g, "passive_gross_cancel_normalized"), 101. / 3212.);
    }

    #[test]
    fn mismatched_link_uses_the_original_depth_and_matches_earlier_prints() {
        let (mut g, mut f) = build(2);
        buy(&mut g, &f, 1.);
        linked_ask(&mut g, &mut f, 101., 7.);
        assert_eq!(num(&g, "passive_ask_cancel_base"), 0.);
        let trade = TradeUpdate::new(2, Side::Buy, 102., 2.);
        g.on_trade_update(&FeedTradeUpdate::new(&f, trade));
        assert_eq!(num(&g, "passive_ask_cancel_base"), 2.);
        assert_eq!(num(&g, "passive_gross_cancel_normalized"), 202. / 4020.);
        ask(&mut g, &mut f, 102., 8.);
        buy(&mut g, &f, 2.);
        assert_eq!(num(&g, "passive_gross_cancel_normalized"), 0.);
        assert_eq!(num(&g, "all_gross_cancel_base"), 5.);
    }

    #[test]
    fn linked_fill_outside_the_window_does_not_offset_a_later_pull() {
        let (mut g, mut f) = build(1);
        linked_ask(&mut g, &mut f, 102., 7.);
        let trade = TradeUpdate::new(2, Side::Buy, 102., 3.);
        g.on_trade_update(&FeedTradeUpdate::new(&f, trade));
        ask(&mut g, &mut f, 101., 0.);
        ask(&mut g, &mut f, 102., 5.);
        assert_eq!(num(&g, "passive_ask_cancel_base"), 12.);
    }

    #[test]
    fn sweep_counts_only_unmatched_prices_even_when_print_is_outside_window() {
        for n in [1, 2] {
            let (mut g, mut f) = build(n);
            let t = TradeUpdate::new(2, Side::Buy, 102., 3.);
            assert!(f.apply_trade_impact(&t));
            g.on_trade_update(&FeedTradeUpdate::new(&f, t));
            assert_eq!(num(&g, "passive_ask_cancel_base"), 10.);
            g.on_book_update(&FeedBookUpdate::synthetic(&f, 2));
            assert_eq!(num(&g, "passive_ask_cancel_base"), 10.);
            assert_eq!(
                num(&g, "all_gross_cancel_base"),
                if n == 1 { 10. } else { 13. }
            );
            let depth = if n == 1 { 2010. } else { 4020. };
            assert!((num(&g, "passive_gross_cancel_normalized") - 1010. / depth).abs() < 1e-12);
            g.on_after_packet();
            ask(&mut g, &mut f, 102., 5.);
            assert_eq!(num(&g, "passive_ask_cancel_base"), 2.);
        }
    }

    #[test]
    fn synthetic_impact_is_counted_once_and_loss_of_the_last_ask_invalidates() {
        let (mut g, mut f) = build(2);
        let t = TradeUpdate::new(2, Side::Buy, 101., 3.);
        assert!(f.apply_trade_impact(&t));
        g.on_trade_update(&FeedTradeUpdate::new(&f, t));
        g.on_book_update(&FeedBookUpdate::synthetic(&f, 2));
        assert_eq!(num(&g, "passive_gross_cancel_base"), 0.);
        assert_eq!(num(&g, "all_gross_cancel_base"), 3.);
        ask(&mut g, &mut f, 101., 5.);
        assert_eq!(num(&g, "passive_gross_cancel_base"), 2.);
        ask(&mut g, &mut f, 102., 0.);
        let t = TradeUpdate::new(2, Side::Buy, 101., 5.);
        assert!(f.apply_trade_impact(&t));
        g.on_trade_update(&FeedTradeUpdate::new(&f, t));
        g.on_book_update(&FeedBookUpdate::synthetic(&f, 2));
        assert!(!g.is_valid(&SignalId::from("passive_gross_cancel_base")));
        assert!(!g.is_valid(&SignalId::from("passive_gross_add_base")));
        g.on_after_packet();
        assert!(!g.is_valid(&SignalId::from("passive_gross_cancel_base")));
        ask(&mut g, &mut f, 101., 5.);
        assert_eq!(num(&g, "passive_gross_cancel_base"), 0.);
        assert_eq!(num(&g, "passive_gross_add_base"), 0.);
    }

    fn batch(g: &mut SignalGraph, f: &mut Feed, changes: &[(Side, f64, f64)]) {
        // Absolute-size sources leave qty_before at zero even for resting prices.
        let mut batch = MultiLevelBookUpdate::new(
            2,
            changes
                .iter()
                .map(|&(side, price, qty)| BookUpdate::new(2, side, price, 0., qty))
                .collect(),
        );
        f.apply_multi_level_book_update(&mut batch);
        g.on_multi_level_book_update(&FeedMultiLevelBookUpdate::new(f, batch));
    }

    #[test]
    fn displaced_bid_counts_only_its_explicit_change() {
        for (remaining, removed) in [(None, 0.), (Some(0.), 10.), (Some(4.), 6.)] {
            let (mut g, mut f) = build(1);
            let mut changes = vec![(Side::Buy, 100.5, 10.)];
            if let Some(qty) = remaining {
                changes.push((Side::Buy, 100., qty));
            }
            batch(&mut g, &mut f, &changes);
            assert_eq!(num(&g, "passive_bid_cancel_base"), removed);
            assert_eq!(num(&g, "passive_gross_add_base"), 10.);
            assert!(
                (num(&g, "passive_gross_cancel_normalized") - 100. * removed / 2015.).abs() < 1e-12
            );
        }
    }

    #[test]
    fn boundary_changes_use_first_and_last_quantities_and_match_trades() {
        let (mut g, mut f) = build(1);
        batch(
            &mut g,
            &mut f,
            &[
                (Side::Sell, 101., 2.),
                (Side::Sell, 100.5, 10.),
                (Side::Sell, 101., 4.),
            ],
        );
        assert_eq!(num(&g, "passive_ask_cancel_base"), 6.);
        assert_eq!(num(&g, "passive_gross_add_base"), 10.);
        buy(&mut g, &f, 5.);
        assert_eq!(num(&g, "passive_ask_cancel_base"), 1.);
        assert_eq!(num(&g, "all_gross_cancel_base"), 6.);
        assert!((num(&g, "passive_gross_cancel_normalized") - 101. / 2010.).abs() < 1e-12);
        g.on_after_packet();
        batch(
            &mut g,
            &mut f,
            &[
                (Side::Sell, 101., 1.),
                (Side::Sell, 100.5, 0.),
                (Side::Sell, 101., 7.),
            ],
        );
        assert_eq!(num(&g, "passive_ask_cancel_base"), 10.);
        assert_eq!(num(&g, "passive_gross_add_base"), 3.);
    }

    #[test]
    fn window_motion_does_not_create_flow_and_batch_uses_one_depth() {
        let (mut g, mut f) = build(1);
        ask(&mut g, &mut f, 101., 0.);
        assert_eq!(num(&g, "passive_gross_cancel_base"), 10.);
        assert_eq!(num(&g, "passive_gross_add_base"), 0.);
        ask(&mut g, &mut f, 101., 10.);
        assert_eq!(num(&g, "passive_gross_cancel_base"), 10.);
        assert_eq!(num(&g, "passive_gross_add_base"), 10.);
        g.on_after_packet();
        let bid = f.update_level_quantity(2, Side::Buy, 100., 6.);
        let ask = f.update_level_quantity(2, Side::Sell, 101., 6.);
        g.on_multi_level_book_update(&FeedMultiLevelBookUpdate::new(
            &f,
            MultiLevelBookUpdate::new(2, vec![bid, ask]),
        ));
        assert!((num(&g, "passive_gross_cancel_normalized") - 804. / 2010.).abs() < 1e-12);
    }

    #[test]
    fn a_total_needs_at_least_one_amount_and_all_must_be_valid() {
        use crate::test_support::apply_book;

        let registry = SignalRegistry::with_builtins();
        for kind in ["AmountBase", "AmountNotional", "AmountNormalized"] {
            let empty = signal_config("total", kind, vec![("amounts", json!([]))]);
            let err = SignalGraph::from_configs(&[empty], &registry).unwrap_err();
            assert!(err.to_string().contains("at least one book amount"));
        }
        let configs = [
            signal_config("a", "BookActivity", vec![("instrument", json!(INST))]),
            signal_config("b", "BookActivity", vec![("instrument", json!("EX.B"))]),
            signal_config(
                "total",
                "AmountBase",
                vec![(
                    "amounts",
                    json!(["a.ask_cancel", "a.bid_cancel", "b.bid_cancel"]),
                )],
            ),
        ];
        let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
        apply_book(&mut graph, INST, 100., 101.);
        assert!(!graph.is_valid(&SignalId::from("total")));
        apply_book(&mut graph, "EX.B", 100., 101.);
        assert_eq!(num(&graph, "total"), 0.);
    }

    #[test]
    fn validates_activity_settings() {
        let factory = SignalRegistry::with_builtins();
        let base = signal_config("test", "BookActivity", vec![("instrument", json!(INST))]);
        assert!(factory.build(&base, &mut Default::default()).is_ok());
        for (key, value) in [
            ("levels", json!(3)),
            ("levels", json!(1)),
            ("instrument", json!("EX.B")),
            ("passive_only", json!(false)),
        ] {
            let mut config = base.clone();
            config.params.insert(key.into(), value);
            assert!(factory.build(&config, &mut Default::default()).is_ok());
        }
        let mut deepest = base.clone();
        deepest.params.insert("levels".into(), json!(20));
        let graph = SignalGraph::from_configs(&[deepest], &factory).unwrap();
        assert_eq!(graph.book_reads().next().unwrap().2, BookReach::levels(20));
        for (key, value) in [
            ("metric", json!("bad")),
            ("unit", json!(false)),
            ("levels", json!(0)),
            ("levels", json!(21)),
            ("passive_only", json!(1)),
        ] {
            let mut config = base.clone();
            config.params.insert(key.into(), value);
            assert!(factory.build(&config, &mut Default::default()).is_err());
        }
    }
}
