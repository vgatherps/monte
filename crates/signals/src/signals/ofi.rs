//! `BookDiff` compares successive books for `OFIAdd`, `OFICancel`, and `OFINet`.
//!
//! The three OFI signals are packet-level impulses measuring passive (non-trade)
//! order flow imbalance near the touch. They compose with `EMA`, `Accumulator`,
//! `Aggregate`, and `EOPSignalSampler`.
//!
//! `BookDiff` parameters:
//! - `instrument`: feed instrument to observe.
//! - `band_bps`: non-negative width in basis points around the pre-update
//!   midpoint (default `15.0`). `0.0` selects canonical BBO mode
//!   (Cont–Kukanov–Stoikov 2014); positive values sum signed level quantity
//!   changes for all levels within `±band_bps` of the pre-update midpoint.
//!   Ignored when `levels` is set.
//! - `levels`: optional positive integer `N`. When set, diffs the top `N`
//!   price levels on each side weighted by harmonic rank `1 / (1 + rank)`,
//!   making the signal invariant to tick size and spread.
//! - `decay_bps`: optional positive exponential distance decay in basis points
//!   for `band_bps > 0` mode.
//! - `unit`: `"notional"` (default, `Δq * p`), `"base"` (`Δq`), or
//!   `"normalized"` (`ΔOFI_notional / max(prev_depth_notional, new_depth_notional)`).
//! - `passive_only`: boolean (default `true`). When `true`, excludes
//!   trade-induced book removals so passive OFI does not double-count
//!   aggressive trade flow.
//!
//! `OFIAdd`, `OFICancel`, and `OFINet` take the diff and one setting:
//! - `power`: non-negative concave compression exponent (default `1.0`),
//!   applying `sign(x) * |x|^power` per book transition (`0.5` = square-root
//!   impact compression, `0.0` = signed event count).

mod matching;

use super::side_sign;
use crate::prelude::*;
use matching::{Level, Packet, Removal, add};
use monte_core::Side;
use monte_feed::{Feed, TradeUpdate};
use smallvec::SmallVec;

const EXTRA_RETAIN_BPS: f64 = 50.0;
const BBO_PRICE_EPS_REL: f64 = 1e-9;

#[derive(Choice, Clone, Copy, Default)]
enum OfiUnit {
    #[default]
    Notional,
    Base,
    Normalized,
}

impl OfiUnit {
    fn price_weight(self, price: f64) -> f64 {
        match self {
            Self::Base => 1.0,
            Self::Notional | Self::Normalized => price,
        }
    }
}

fn apply_power(x: f64, power: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return 0.0;
    }
    if (power - 1.0).abs() < 1e-12 {
        x
    } else if power == 0.0 {
        x.signum()
    } else if (power - 0.5).abs() < 1e-12 {
        x.signum() * x.abs().sqrt()
    } else {
        x.signum() * libm::pow(x.abs(), power)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct OfiDelta {
    queue_add: f64,
    queue_cancel: f64,
    reprice_add: f64,
    reprice_cancel: f64,
    prev_depth_notional: f64,
    new_depth_notional: f64,
}

impl OfiDelta {
    fn add(self) -> f64 {
        self.queue_add + self.reprice_add
    }

    fn cancel(self) -> f64 {
        self.queue_cancel + self.reprice_cancel
    }

    fn norm_denom(self) -> f64 {
        self.prev_depth_notional.max(self.new_depth_notional)
    }
}

#[derive(Clone, Copy, Debug)]
struct BboState {
    bid_price: f64,
    bid_qty: f64,
    ask_price: f64,
    ask_qty: f64,
}

fn paired_level(event: &FeedBookUpdate<'_>) -> Option<Level> {
    event
        .update
        .as_ref()
        .filter(|_| event.is_trade_order)
        .map(|u| Level::new(u.side, u.price))
}

// Seed keeps pending trade matches. Snapshot discards them.
#[derive(Clone, Copy)]
enum ChangeKind {
    Seed,
    Snapshot,
    Book(OfiDelta, Option<Level>),
    Trade {
        trade: TradeUpdate,
        delta: OfiDelta,
        weight: f64,
        in_scope: bool,
        resting: f64,
    },
}

type Removals = SmallVec<[Removal; 1]>;

struct BookChange {
    kind: ChangeKind,
    unit: OfiUnit,
    removals: Removals,
}

impl Value for BookChange {
    const NAME: &'static str = "BookChange";
}

#[derive(Default)]
struct OfiBook {
    removals: Removals,
    band_bps: f64,
    retain_bps: f64,
    decay_bps: Option<f64>,
    levels: Option<usize>,
    unit: OfiUnit,
    prev_mid: f64,
    prev_bbo: Option<BboState>,
    prev_bids: Vec<(f64, f64)>,
    prev_asks: Vec<(f64, f64)>,
    /// Cached `distance_weight(price)` per side for `cached_dw_mid`, used by
    /// `compute_band_delta` when `unit == Normalized` and `decay_bps` is set.
    cached_dw_mid: f64,
    cached_bid_dw: Vec<(f64, f64)>,
    cached_ask_dw: Vec<(f64, f64)>,
    dw_scratch: Vec<(f64, f64)>,
}

#[derive(Params)]
struct BookParams {
    instrument: InstrumentId,
    #[param(default = 15.0, min = 0)]
    band_bps: f64,
    #[param(default = OfiUnit::Notional)]
    unit: OfiUnit,
    #[param(default = true)]
    passive_only: bool,
    #[param(gt = 0)]
    decay_bps: Option<f64>,
    #[param(min = 1)]
    levels: Option<usize>,
}

pub(crate) struct BookDiffSignal {
    instrument: InstrumentId,
    trades: Option<InstrumentId>,
    book: OfiBook,
}

#[derive(Io)]
pub(crate) struct BookDiffIo<'a> {
    diff: Output<'a, BookChange>,
}

/// Compare successive books once for all OFI signals on this instrument.
#[signal(name = "BookDiff")]
impl BookDiffSignal {
    #[init]
    fn init(params: BookParams) -> Result<Self, BuildError> {
        Ok(Self {
            trades: params.passive_only.then(|| params.instrument.clone()),
            instrument: params.instrument,
            book: OfiBook {
                unit: params.unit,
                band_bps: params.band_bps,
                retain_bps: (params.band_bps * 2.0).max(params.band_bps + EXTRA_RETAIN_BPS),
                decay_bps: params.decay_bps,
                levels: params.levels,
                ..OfiBook::default()
            },
        })
    }

    #[on(book(instrument, self.book.levels.map_or_else(|| BookReach::bps(Some(self.book.band_bps)), BookReach::levels)))]
    fn book(&mut self, io: BookDiffIo<'_>, event: &FeedBookUpdate<'_>) {
        io.publish(if event.is_synthetic && self.trades.is_some() {
            self.book.resync(event.feed)
        } else {
            self.book
                .level_change(event.feed, paired_level(event), self.trades.is_some())
        });
    }

    #[on(multi_book(instrument))]
    fn multi_book(&mut self, io: BookDiffIo<'_>, event: &FeedMultiLevelBookUpdate<'_>) {
        io.publish(if event.is_snapshot {
            self.book.snapshot(event.feed)
        } else {
            self.book
                .level_change(event.feed, None, self.trades.is_some())
        });
    }

    #[on(trade(trades))]
    fn trade(&mut self, io: BookDiffIo<'_>, event: &FeedTradeUpdate<'_>) {
        io.publish(self.book.trade(event.feed, event.update));
    }
}

enum Update {
    Invalid,
    Skip,
    Change(BookChange),
}

impl BookDiffIo<'_> {
    #[inline(always)]
    fn publish(self, update: Update) {
        match update {
            Update::Invalid => self.diff.invalidate(),
            Update::Skip => {}
            Update::Change(change) => self.diff.emit(change),
        }
    }
}

#[derive(Params)]
struct PowerParams {
    #[param(default = 1.0, min = 0)]
    power: f64,
}

#[derive(Io)]
pub(crate) struct FlowIo<'a> {
    diff: Input<'a, BookChange>,
    total: Output<'a, f64>,
    queue: Output<'a, f64>,
    reprice: Output<'a, f64>,
}

impl FlowIo<'_> {
    #[inline(always)]
    fn accumulate(self, sums: &mut [f64; 3], change: [f64; 3], seed: bool) {
        for ((sum, inc), out) in
            sums.iter_mut()
                .zip(change)
                .zip([self.total, self.queue, self.reprice])
        {
            if inc != 0. && inc.is_finite() {
                *sum += inc;
                out.set(*sum);
            } else if seed {
                out.set(*sum);
            }
        }
    }

    #[inline(always)]
    fn reset(self, sums: &mut [f64; 3]) {
        let valid = self.diff.is_valid();
        for (sum, out) in sums.iter_mut().zip([self.total, self.queue, self.reprice]) {
            if !valid {
                out.invalidate();
            } else if *sum != 0. {
                out.set(0.);
            }
            *sum = 0.;
        }
    }
}

#[derive(Default)]
pub(crate) struct OfiAddSignal {
    power: f64,
    sums: [f64; 3],
}

/// Signed additions within the packet, without trade matching.
#[signal(name = "OFIAdd")]
impl OfiAddSignal {
    #[init]
    fn init(params: PowerParams) -> Result<Self, BuildError> {
        Ok(Self {
            power: params.power,
            ..Self::default()
        })
    }

    #[on(change, ignore_cleanup)]
    fn change(&mut self, io: FlowIo<'_>) {
        let Some(diff) = io.diff.fired() else {
            return self.reset(io);
        };
        let ChangeKind::Book(delta, _) = diff.kind else {
            if !matches!(diff.kind, ChangeKind::Trade { .. }) {
                io.accumulate(&mut self.sums, [0.; 3], true);
            }
            return;
        };
        let denom = diff.denominator(delta);
        if denom > 0. {
            let adds = [delta.add(), delta.queue_add, delta.reprice_add];
            let change = adds.map(|x| {
                if x == 0. {
                    0.
                } else {
                    apply_power(x / denom, self.power)
                }
            });
            io.accumulate(&mut self.sums, change, false);
        }
    }

    #[on(after_packet)]
    fn reset(&mut self, io: FlowIo<'_>) {
        io.reset(&mut self.sums);
    }
}

#[derive(Default)]
pub(crate) struct OfiCancelSignal {
    power: f64,
    packet: Packet<3>,
    sums: [f64; 3],
}

/// Signed removals within the packet, excluding matched trades by default.
#[signal(name = "OFICancel")]
impl OfiCancelSignal {
    #[init]
    fn init(params: PowerParams) -> Result<Self, BuildError> {
        Ok(Self {
            power: params.power,
            ..Self::default()
        })
    }

    #[on(change, ignore_cleanup)]
    fn change(&mut self, io: FlowIo<'_>) {
        let Some(diff) = io.diff.fired() else {
            return self.reset(io);
        };
        let change = self.packet.change(
            diff,
            self.power,
            |d| ([d.cancel(), d.queue_cancel, d.reprice_cancel], 0.),
            Removal::cancels,
        );
        io.accumulate(
            &mut self.sums,
            change,
            matches!(diff.kind, ChangeKind::Seed | ChangeKind::Snapshot),
        );
    }

    #[on(after_packet)]
    fn reset(&mut self, io: FlowIo<'_>) {
        self.packet.clear();
        io.reset(&mut self.sums);
    }
}

#[derive(Default)]
pub(crate) struct OfiNetSignal {
    power: f64,
    packet: Packet<1>,
    net: f64,
}

#[derive(Io)]
pub(crate) struct NetIo<'a> {
    diff: Input<'a, BookChange>,
    net: Output<'a, f64>,
}

/// Apply the signed power to each net change before summing it for the packet.
#[signal(name = "OFINet")]
impl OfiNetSignal {
    #[init]
    fn init(params: PowerParams) -> Result<Self, BuildError> {
        Ok(Self {
            power: params.power,
            ..Self::default()
        })
    }

    #[on(change, ignore_cleanup)]
    fn change(&mut self, io: NetIo<'_>) {
        let Some(diff) = io.diff.fired() else {
            return self.reset(io);
        };
        // Trades can revise removals, but the original additions stay fixed.
        let [change] = self.packet.change(
            diff,
            self.power,
            |d| {
                let adds = d.add();
                ([adds + d.cancel()], adds)
            },
            |r| [r.signed],
        );
        if change.is_finite() {
            self.net += change;
        }
        io.net.set(self.net);
    }

    #[on(after_packet)]
    fn reset(&mut self, io: NetIo<'_>) {
        self.packet.clear();
        self.net = 0.;
        io.net.set_or_invalidate(io.diff.is_valid().then_some(0.));
    }
}

impl<const N: usize> Packet<N> {
    #[inline(always)]
    fn change(
        &mut self,
        diff: &BookChange,
        power: f64,
        // Returns the raw changes and the part that trades cannot revise.
        contribution: fn(OfiDelta) -> ([f64; N], f64),
        select: fn(Removal) -> [f64; N],
    ) -> [f64; N] {
        let (trade, delta, weight, in_scope, resting) = match diff.kind {
            ChangeKind::Snapshot => {
                self.clear();
                return [0.; N];
            }
            ChangeKind::Seed => return [0.; N],
            ChangeKind::Book(delta, paired) => {
                let (raw, fixed) = contribution(delta);
                let denom = diff.denominator(delta);
                return if !diff.removals.is_empty() {
                    self.book(&diff.removals, select, raw, fixed, denom, power, paired)
                } else if denom > 0. && raw.iter().any(|x| *x != 0.) {
                    raw.map(|amount| apply_power(amount / denom, power))
                } else {
                    [0.; N]
                };
            }
            ChangeKind::Trade {
                trade,
                delta,
                weight,
                in_scope,
                resting,
            } => (trade, delta, weight, in_scope, resting),
        };
        let level = Level::execution(trade.side, trade.price);
        let mut qty = trade.size;
        let mut change = [0.; N];
        if in_scope && !diff.removals.is_empty() {
            // Leading feeds can sweep stale levels en route to the print.
            // Only the executed price participates in the synthetic match.
            let mut passive = [0.; N];
            for &removal in &diff.removals {
                let mut residual = removal.qty;
                if removal.level == level {
                    matching::consume_quantity(&mut residual, &mut qty, removal.before);
                }
                let fraction = residual / removal.qty;
                passive = add(passive, select(removal).map(|x| x * fraction));
            }
            let denom = diff.denominator(delta);
            if denom > 0. {
                change = passive.map(|x| apply_power(x / denom, power));
            }
        }
        // A prior reduction can move the price out of the current band.
        // Its original scope and weight still apply.
        change = add(change, self.match_book(level, &mut qty, power));
        if in_scope && qty > 0. {
            let signed =
                -side_sign(trade.side) * qty * diff.unit.price_weight(trade.price) * weight;
            let provisional = Removal {
                before: qty,
                level,
                qty,
                signed,
                wipe: resting > 0. && qty + resting * 1e-9 >= resting,
            };
            let denom = if matches!(diff.unit, OfiUnit::Normalized) {
                delta.norm_denom().max(qty * trade.price * weight)
            } else {
                1.
            };
            if signed.is_finite() {
                change = add(
                    change,
                    self.provisional(level, qty, select(provisional), denom, power),
                );
            }
        }
        change
    }
}

impl BookChange {
    fn denominator(&self, delta: OfiDelta) -> f64 {
        if matches!(self.unit, OfiUnit::Normalized) {
            delta.norm_denom()
        } else {
            1.
        }
    }
}

impl OfiBook {
    fn level_change(&mut self, feed: &Feed, paired: Option<Level>, match_trades: bool) -> Update {
        self.update(feed, |book, bbo| {
            if book.prev_bbo.is_none() {
                return Some(ChangeKind::Seed);
            }
            Some(ChangeKind::Book(
                book.compute_delta(feed, bbo, match_trades),
                paired,
            ))
        })
    }

    fn snapshot(&mut self, feed: &Feed) -> Update {
        self.update(feed, |_, _| Some(ChangeKind::Snapshot))
    }

    fn resync(&mut self, feed: &Feed) -> Update {
        self.update(feed, |_, _| Some(ChangeKind::Seed))
    }

    fn trade(&mut self, feed: &Feed, trade: TradeUpdate) -> Update {
        self.update(feed, |book, bbo| {
            if book.prev_bbo.is_none() {
                return Some(ChangeKind::Seed);
            }
            if !trade.price.is_finite()
                || !trade.size.is_finite()
                || trade.price <= 0.
                || trade.size <= 0.
            {
                return None;
            }
            let delta = book.compute_delta(feed, bbo, true);
            let in_scope = book.trade_in_scope(trade.side, trade.price);
            // Each output classifies the residual against the pre-trade quantity.
            let (weight, resting) = if in_scope {
                (
                    book.distance_weight(trade.price),
                    book.resting_quantity(trade.side, trade.price),
                )
            } else {
                (0., 0.)
            };
            Some(ChangeKind::Trade {
                trade,
                delta,
                weight,
                in_scope,
                resting,
            })
        })
    }

    fn update(
        &mut self,
        feed: &Feed,
        diff: impl FnOnce(&mut Self, BboState) -> Option<ChangeKind>,
    ) -> Update {
        let Some((mid, bbo)) = valid_book_bbo(feed) else {
            self.prev_bbo = None;
            self.prev_mid = 0.0;
            self.prev_bids.clear();
            self.prev_asks.clear();
            self.cached_dw_mid = 0.0;
            self.cached_bid_dw.clear();
            self.cached_ask_dw.clear();
            return Update::Invalid;
        };
        let kind = diff(self, bbo);
        self.seed_from_feed(feed, mid, bbo);
        let Some(kind) = kind else {
            return Update::Skip;
        };
        Update::Change(BookChange {
            kind,
            unit: self.unit,
            removals: std::mem::take(&mut self.removals),
        })
    }

    #[inline(never)]
    fn seed_from_feed(&mut self, feed: &Feed, mid: f64, bbo: BboState) {
        self.prev_mid = mid;
        self.prev_bbo = Some(bbo);
        if let Some(n) = self.levels {
            let keep = n * 2 + 4;
            self.prev_bids.clear();
            self.prev_bids.extend(
                feed.buy_book()
                    .levels()
                    .iter()
                    .take(keep)
                    .map(|l| (l.price, l.quantity())),
            );
            self.prev_asks.clear();
            self.prev_asks.extend(
                feed.sell_book()
                    .levels()
                    .iter()
                    .take(keep)
                    .map(|l| (l.price, l.quantity())),
            );
        } else if self.band_bps > 0.0 {
            let low = mid * (1.0 - self.retain_bps / 10_000.0);
            let high = mid * (1.0 + self.retain_bps / 10_000.0);
            // Bids never exceed the midpoint and asks never fall below it.
            self.prev_bids.clear();
            for level in feed.buy_book().levels() {
                if level.price < low {
                    break;
                }
                self.prev_bids.push((level.price, level.quantity()));
            }
            self.prev_asks.clear();
            for level in feed.sell_book().levels() {
                if level.price > high {
                    break;
                }
                self.prev_asks.push((level.price, level.quantity()));
            }
        }
    }

    fn distance_weight(&self, price: f64) -> f64 {
        let Some(decay_bps) = self.decay_bps else {
            return 1.0;
        };
        if self.levels.is_some() || self.band_bps == 0.0 || self.prev_mid <= 0.0 {
            return 1.0;
        }
        let dist_bps = ((price - self.prev_mid).abs() / self.prev_mid) * 10_000.0;
        libm::exp(-dist_bps / decay_bps)
    }

    fn trade_in_scope(&self, side: Side, price: f64) -> bool {
        if let Some(n) = self.levels {
            match side {
                Side::Buy => {
                    let cutoff = top_n_cutoff(&self.prev_asks, n);
                    cutoff.is_some_and(|c| price <= c * (1.0 + BBO_PRICE_EPS_REL))
                }
                Side::Sell => {
                    let cutoff = top_n_cutoff(&self.prev_bids, n);
                    cutoff.is_some_and(|c| price >= c * (1.0 - BBO_PRICE_EPS_REL))
                }
            }
        } else if self.band_bps > 0.0 {
            if self.prev_mid <= 0.0 {
                return false;
            }
            ((price - self.prev_mid).abs() / self.prev_mid) * 10_000.0 <= self.band_bps
        } else {
            let Some(prev) = self.prev_bbo else {
                return false;
            };
            match side {
                Side::Buy => price <= prev.ask_price * (1.0 + BBO_PRICE_EPS_REL),
                Side::Sell => price >= prev.bid_price * (1.0 - BBO_PRICE_EPS_REL),
            }
        }
    }

    fn resting_quantity(&self, side: Side, price: f64) -> f64 {
        if self.levels.is_none() && self.band_bps == 0.0 {
            let Some(prev) = self.prev_bbo else {
                return 0.;
            };
            let (level_price, level_qty) = match side {
                Side::Buy => (prev.ask_price, prev.ask_qty),
                Side::Sell => (prev.bid_price, prev.bid_qty),
            };
            return if level_qty > 0.0
                && (price - level_price).abs() <= level_price * BBO_PRICE_EPS_REL
            {
                level_qty
            } else {
                0.
            };
        }
        let levels = match side {
            Side::Buy => &self.prev_asks,
            Side::Sell => &self.prev_bids,
        };
        levels
            .iter()
            .find(|(p, _)| (*p - price).abs() <= p.abs() * BBO_PRICE_EPS_REL)
            .map_or(0., |(_, qty)| *qty)
    }

    fn compute_delta(&mut self, feed: &Feed, new_bbo: BboState, match_trades: bool) -> OfiDelta {
        if let Some(n) = self.levels {
            self.compute_top_n_delta(feed, n, match_trades)
        } else if self.band_bps == 0.0 {
            self.compute_bbo_delta(new_bbo, match_trades)
        } else {
            self.compute_band_delta(feed, match_trades)
        }
    }

    fn compute_bbo_delta(&mut self, new_bbo: BboState, match_trades: bool) -> OfiDelta {
        let Some(prev) = self.prev_bbo else {
            return OfiDelta::default();
        };
        let mut record = removal_recorder(&mut self.removals, match_trades);
        let mut d = OfiDelta {
            prev_depth_notional: prev.bid_price * prev.bid_qty + prev.ask_price * prev.ask_qty,
            new_depth_notional: new_bbo.bid_price * new_bbo.bid_qty
                + new_bbo.ask_price * new_bbo.ask_qty,
            ..Default::default()
        };

        // Bid side (Cont-Kukanov-Stoikov 2014):
        // P_new^b > P_prev^b => +q_new^b (reprice_add)
        // P_new^b < P_prev^b => -q_prev^b (reprice_cancel)
        // P_new^b == P_prev^b => q_new^b - q_prev^b (queue_add / queue_cancel)
        if new_bbo.bid_price > prev.bid_price {
            d.reprice_add += new_bbo.bid_qty * self.unit.price_weight(new_bbo.bid_price);
        } else if new_bbo.bid_price < prev.bid_price {
            let mag = prev.bid_qty * self.unit.price_weight(prev.bid_price);
            d.reprice_cancel -= mag;
            record(Side::Buy, prev.bid_price, prev.bid_qty, 0., -mag);
        } else {
            let dq = new_bbo.bid_qty - prev.bid_qty;
            let w = self.unit.price_weight(new_bbo.bid_price);
            if dq > 0.0 {
                d.queue_add += dq * w;
            } else if dq < 0.0 {
                d.queue_cancel += dq * w;
                record(
                    Side::Buy,
                    prev.bid_price,
                    prev.bid_qty,
                    new_bbo.bid_qty,
                    dq * w,
                );
            }
        }

        // Ask side (negated so ask add is bearish and ask cancel is bullish):
        // P_new^a < P_prev^a => -q_new^a (reprice_add)
        // P_new^a > P_prev^a => +q_prev^a (reprice_cancel)
        // P_new^a == P_prev^a => -(q_new^a - q_prev^a) (queue_add / queue_cancel)
        if new_bbo.ask_price < prev.ask_price {
            d.reprice_add -= new_bbo.ask_qty * self.unit.price_weight(new_bbo.ask_price);
        } else if new_bbo.ask_price > prev.ask_price {
            let mag = prev.ask_qty * self.unit.price_weight(prev.ask_price);
            d.reprice_cancel += mag;
            record(Side::Sell, prev.ask_price, prev.ask_qty, 0., mag);
        } else {
            let dq = new_bbo.ask_qty - prev.ask_qty;
            let w = self.unit.price_weight(new_bbo.ask_price);
            if dq > 0.0 {
                d.queue_add -= dq * w;
            } else if dq < 0.0 {
                d.queue_cancel -= dq * w;
                record(
                    Side::Sell,
                    prev.ask_price,
                    prev.ask_qty,
                    new_bbo.ask_qty,
                    -dq * w,
                );
            }
        }

        d
    }

    fn compute_top_n_delta(&mut self, feed: &Feed, n: usize, match_trades: bool) -> OfiDelta {
        let mut record = removal_recorder(&mut self.removals, match_trades);
        let mut d = OfiDelta::default();

        // Anchor the top-N price cutoffs on the pre-update book so a small move
        // does not pop resting tail levels in and out of the diff.
        let bid_low = top_n_cutoff(&self.prev_bids, n).unwrap_or(0.0);
        let ask_high = top_n_cutoff(&self.prev_asks, n).unwrap_or(f64::INFINITY);

        let prev_bids = &self.prev_bids;
        let new_bids = feed.buy_book().levels();
        let (mut i, mut j, mut rank) = (0usize, 0usize, 0usize);
        loop {
            let prev_item = prev_bids.get(i).copied().filter(|(p, _)| *p >= bid_low);
            let new_item = new_bids
                .get(j)
                .map(|l| (l.price, l.quantity()))
                .filter(|(p, _)| *p >= bid_low);
            let (price, pq, nq) = match (prev_item, new_item) {
                (Some((pp, pq)), Some((np, nq))) if pp == np => {
                    i += 1;
                    j += 1;
                    (pp, pq, nq)
                }
                (Some((pp, pq)), Some((np, _))) if pp > np => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (Some(_), Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (Some((pp, pq)), None) => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (None, Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (None, None) => break,
            };
            let rw = 1.0 / (1.0 + rank as f64);
            rank += 1;
            d.prev_depth_notional += price * pq * rw;
            d.new_depth_notional += price * nq * rw;
            let weighted = (nq - pq) * self.unit.price_weight(price) * rw;
            if pq == 0.0 && nq > 0.0 {
                d.reprice_add += weighted;
            } else if pq > 0.0 && nq == 0.0 {
                d.reprice_cancel += weighted;
                record(Side::Buy, price, pq, nq, weighted);
            } else if weighted > 0.0 {
                d.queue_add += weighted;
            } else if weighted < 0.0 {
                d.queue_cancel += weighted;
                record(Side::Buy, price, pq, nq, weighted);
            }
        }

        let prev_asks = &self.prev_asks;
        let new_asks = feed.sell_book().levels();
        let (mut i, mut j, mut rank) = (0usize, 0usize, 0usize);
        loop {
            let prev_item = prev_asks.get(i).copied().filter(|(p, _)| *p <= ask_high);
            let new_item = new_asks
                .get(j)
                .map(|l| (l.price, l.quantity()))
                .filter(|(p, _)| *p <= ask_high);
            let (price, pq, nq) = match (prev_item, new_item) {
                (Some((pp, pq)), Some((np, nq))) if pp == np => {
                    i += 1;
                    j += 1;
                    (pp, pq, nq)
                }
                (Some((pp, pq)), Some((np, _))) if pp < np => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (Some(_), Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (Some((pp, pq)), None) => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (None, Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (None, None) => break,
            };
            let rw = 1.0 / (1.0 + rank as f64);
            rank += 1;
            d.prev_depth_notional += price * pq * rw;
            d.new_depth_notional += price * nq * rw;
            let weighted = (nq - pq) * self.unit.price_weight(price) * rw;
            if pq == 0.0 && nq > 0.0 {
                d.reprice_add -= weighted;
            } else if pq > 0.0 && nq == 0.0 {
                d.reprice_cancel -= weighted;
                record(Side::Sell, price, pq, nq, -weighted);
            } else if weighted > 0.0 {
                d.queue_add -= weighted;
            } else if weighted < 0.0 {
                d.queue_cancel -= weighted;
                record(Side::Sell, price, pq, nq, -weighted);
            }
        }

        d
    }

    fn compute_band_delta(&mut self, feed: &Feed, match_trades: bool) -> OfiDelta {
        let prev_mid = self.prev_mid;
        let low = prev_mid * (1.0 - self.band_bps / 10_000.0);
        let high = prev_mid * (1.0 + self.band_bps / 10_000.0);
        let needs_depth = matches!(self.unit, OfiUnit::Normalized);
        let decay_bps = self.decay_bps.filter(|_| prev_mid > 0.0);
        let use_cache = needs_depth && decay_bps.is_some();
        if use_cache && self.cached_dw_mid != prev_mid {
            self.cached_bid_dw.clear();
            self.cached_ask_dw.clear();
            self.cached_dw_mid = prev_mid;
        }
        let mut record = removal_recorder(&mut self.removals, match_trades);
        let mut d = OfiDelta::default();

        // Bid side: sorted descending by price.
        let prev_bids = &self.prev_bids;
        let new_bids = feed.buy_book().levels();
        let mut i = 0;
        let mut j = 0;
        let mut k = 0;
        while i < prev_bids.len() && prev_bids[i].0 > high {
            i += 1;
        }
        while j < new_bids.len() && new_bids[j].price > high {
            j += 1;
        }
        if use_cache {
            self.dw_scratch.clear();
        }
        loop {
            let prev_item = prev_bids.get(i).copied().filter(|(p, _)| *p >= low);
            let new_item = new_bids
                .get(j)
                .map(|l| (l.price, l.quantity()))
                .filter(|(p, _)| *p >= low);
            let (price, pq, nq) = match (prev_item, new_item) {
                (Some((pp, pq)), Some((np, nq))) if pp == np => {
                    i += 1;
                    j += 1;
                    (pp, pq, nq)
                }
                (Some((pp, pq)), Some((np, _))) if pp > np => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (Some(_), Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (Some((pp, pq)), None) => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (None, Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (None, None) => break,
            };
            if !needs_depth && pq == nq {
                continue;
            }
            let dw = band_distance_weight(
                price,
                prev_mid,
                decay_bps,
                use_cache,
                true,
                &self.cached_bid_dw,
                &mut k,
                &mut self.dw_scratch,
            );
            if needs_depth {
                d.prev_depth_notional += price * pq * dw;
                d.new_depth_notional += price * nq * dw;
            }
            if pq == nq {
                continue;
            }
            let weighted = (nq - pq) * self.unit.price_weight(price) * dw;
            if pq == 0.0 && nq > 0.0 {
                d.reprice_add += weighted;
            } else if pq > 0.0 && nq == 0.0 {
                d.reprice_cancel += weighted;
                record(Side::Buy, price, pq, nq, weighted);
            } else if weighted > 0.0 {
                d.queue_add += weighted;
            } else if weighted < 0.0 {
                d.queue_cancel += weighted;
                record(Side::Buy, price, pq, nq, weighted);
            }
        }
        if use_cache {
            std::mem::swap(&mut self.cached_bid_dw, &mut self.dw_scratch);
            self.dw_scratch.clear();
        }

        // Ask side: sorted ascending by price.
        let prev_asks = &self.prev_asks;
        let new_asks = feed.sell_book().levels();
        let mut i = 0;
        let mut j = 0;
        let mut k = 0;
        while i < prev_asks.len() && prev_asks[i].0 < low {
            i += 1;
        }
        while j < new_asks.len() && new_asks[j].price < low {
            j += 1;
        }
        loop {
            let prev_item = prev_asks.get(i).copied().filter(|(p, _)| *p <= high);
            let new_item = new_asks
                .get(j)
                .map(|l| (l.price, l.quantity()))
                .filter(|(p, _)| *p <= high);
            let (price, pq, nq) = match (prev_item, new_item) {
                (Some((pp, pq)), Some((np, nq))) if pp == np => {
                    i += 1;
                    j += 1;
                    (pp, pq, nq)
                }
                (Some((pp, pq)), Some((np, _))) if pp < np => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (Some(_), Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (Some((pp, pq)), None) => {
                    i += 1;
                    (pp, pq, 0.0)
                }
                (None, Some((np, nq))) => {
                    j += 1;
                    (np, 0.0, nq)
                }
                (None, None) => break,
            };
            if !needs_depth && pq == nq {
                continue;
            }
            let dw = band_distance_weight(
                price,
                prev_mid,
                decay_bps,
                use_cache,
                false,
                &self.cached_ask_dw,
                &mut k,
                &mut self.dw_scratch,
            );
            if needs_depth {
                d.prev_depth_notional += price * pq * dw;
                d.new_depth_notional += price * nq * dw;
            }
            if pq == nq {
                continue;
            }
            let weighted = (nq - pq) * self.unit.price_weight(price) * dw;
            if pq == 0.0 && nq > 0.0 {
                d.reprice_add -= weighted;
            } else if pq > 0.0 && nq == 0.0 {
                d.reprice_cancel -= weighted;
                record(Side::Sell, price, pq, nq, -weighted);
            } else if weighted > 0.0 {
                d.queue_add -= weighted;
            } else if weighted < 0.0 {
                d.queue_cancel -= weighted;
                record(Side::Sell, price, pq, nq, -weighted);
            }
        }
        if use_cache {
            std::mem::swap(&mut self.cached_ask_dw, &mut self.dw_scratch);
            self.dw_scratch.clear();
        }

        d
    }
}

#[inline]
fn band_distance_weight(
    price: f64,
    prev_mid: f64,
    decay_bps: Option<f64>,
    use_cache: bool,
    descending: bool,
    cached: &[(f64, f64)],
    cursor: &mut usize,
    scratch: &mut Vec<(f64, f64)>,
) -> f64 {
    let Some(decay) = decay_bps else {
        return 1.0;
    };
    if !use_cache {
        return libm::exp(-(((price - prev_mid).abs() / prev_mid) * 10_000.0) / decay);
    }
    while *cursor < cached.len()
        && if descending {
            cached[*cursor].0 > price
        } else {
            cached[*cursor].0 < price
        }
    {
        *cursor += 1;
    }
    let w = if *cursor < cached.len() && cached[*cursor].0 == price {
        let w = cached[*cursor].1;
        *cursor += 1;
        w
    } else {
        libm::exp(-(((price - prev_mid).abs() / prev_mid) * 10_000.0) / decay)
    };
    scratch.push((price, w));
    w
}

// Scope the print and the associated book diff identically on thin books.
fn top_n_cutoff(levels: &[(f64, f64)], n: usize) -> Option<f64> {
    levels[..levels.len().min(n)]
        .last()
        .map(|(price, _)| *price)
}

fn removal_recorder(
    removals: &mut Removals,
    enabled: bool,
) -> impl FnMut(Side, f64, f64, f64, f64) {
    move |side, price, before, after, signed| {
        if enabled {
            removals.push(Removal {
                level: Level::new(side, price),
                before,
                qty: before - after,
                signed,
                wipe: after == 0.,
            });
        }
    }
}

fn valid_book_bbo(feed: &Feed) -> Option<(f64, BboState)> {
    if !feed.is_valid() {
        return None;
    }
    let bid = feed.best_bid()?;
    let ask = feed.best_ask()?;
    if bid.price > 0.0 && ask.price > 0.0 && bid.price <= ask.price {
        Some((
            (bid.price + ask.price) * 0.5,
            BboState {
                bid_price: bid.price,
                bid_qty: bid.quantity,
                ask_price: ask.price,
                ask_qty: ask.quantity,
            },
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_signal_number_close, signal_config},
    };
    use monte_config::SignalConfig;
    use monte_core::{Side, SignalId};
    use monte_feed::{
        BookUpdate, Feed, FeedBookLevel, FeedBookUpdate, FeedMultiLevelBookUpdate, FeedTradeUpdate,
        MultiLevelBookUpdate, TradeUpdate,
    };
    use serde_json::{Value, json};

    fn seeded_feed(graph: &SignalGraph, bids: &[(f64, f64)], asks: &[(f64, f64)]) -> Feed {
        let mut feed = Feed::from_levels(
            "EX.A",
            bids.iter()
                .map(|&(p, q)| FeedBookLevel::aggregate(p, q))
                .collect::<Vec<_>>(),
            asks.iter()
                .map(|&(p, q)| FeedBookLevel::aggregate(p, q))
                .collect::<Vec<_>>(),
        );
        graph.apply_feed_subscriptions(&mut feed);
        feed
    }

    fn book_upd(side: Side, price: f64, qty: f64, ts: u64) -> BookUpdate {
        BookUpdate::new(ts, side, price, 0.0, qty)
    }

    fn send_snapshot(graph: &mut SignalGraph, feed: &Feed, ts: u64) {
        graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(feed, ts));
        graph.on_after_packet();
    }

    fn send_book_delta(
        graph: &mut SignalGraph,
        feed: &Feed,
        side: Side,
        price: f64,
        qty: f64,
        ts: u64,
    ) {
        graph.on_book_update(&FeedBookUpdate::new(feed, book_upd(side, price, qty, ts)));
    }

    #[test]
    fn sibling_outputs_preserve_values_validity_and_notifications() {
        let configs = [
            signal_config(
                "diff",
                "BookDiff",
                vec![("instrument", json!("EX.A")), ("band_bps", json!(300))],
            ),
            signal_config("add", "OFIAdd", vec![("diff", json!("diff"))]),
            signal_config("net", "OFINet", vec![("diff", json!("diff"))]),
            signal_config(
                "sqrt",
                "OFINet",
                vec![("diff", json!("diff")), ("power", json!(0.5))],
            ),
            signal_config(
                "count",
                "OFICancel",
                vec![("diff", json!("diff")), ("power", json!(0.0))],
            ),
            signal_config("cancel", "OFICancel", vec![("diff", json!("diff"))]),
        ];
        let registry = SignalRegistry::with_builtins();
        let trace = |configs: &[SignalConfig], id: &SignalId| {
            let mut graph = SignalGraph::from_configs(configs, &registry).unwrap();
            let mut feed = seeded_feed(&graph, &[(100., 10.)], &[(101., 5.), (102., 10.)]);
            let mut trace = Vec::new();
            let mut record =
                |graph: &SignalGraph, notifications: Vec<crate::SignalNotification>| {
                    let updates = notifications
                        .into_iter()
                        .filter(|n| &n.id == id)
                        .collect::<Vec<_>>();
                    trace.push((graph.signal_snapshot(id).unwrap(), updates));
                };
            let updates =
                graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&feed, 1));
            record(&graph, updates);
            // A partial reduction, two identical prints, a wipe and a fresh addition.
            let trade = TradeUpdate::new(2, Side::Buy, 101., 1.);
            for qty in [Some(4.), None, None, Some(0.), Some(3.)] {
                let updates = if let Some(qty) = qty {
                    let update = book_upd(Side::Sell, 101., qty, 2);
                    feed.apply_book_update(&update);
                    graph.on_book_update(&FeedBookUpdate::new(&feed, update))
                } else {
                    graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade))
                };
                record(&graph, updates);
            }
            let updates = graph.on_after_packet();
            record(&graph, updates);
            let empty = seeded_feed(&graph, &[], &[]);
            for state in [&empty, &feed] {
                let updates =
                    graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(state, 3));
                record(&graph, updates);
            }
            trace
        };
        for (index, output) in [
            (1, "add.total"),
            (2, "net"),
            (3, "sqrt"),
            (4, "count.total"),
            (5, "cancel.queue"),
            (5, "cancel.reprice"),
        ] {
            let id = &SignalId::from(output);
            assert_eq!(
                trace(&configs, id),
                trace(&[configs[0].clone(), configs[index].clone()], id),
                "{id:?}"
            );
        }
    }

    #[test]
    fn sharing_a_diff_preserves_notifications_and_signed_powers() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("unit", json!("base")),
                        ("band_bps", json!(300)),
                    ],
                ),
                signal_config("linear", "OFINet", vec![("diff", json!("diff"))]),
                signal_config(
                    "root",
                    "OFINet",
                    vec![("diff", json!("diff")), ("power", json!(0.5))],
                ),
                signal_config(
                    "count",
                    "OFICancel",
                    vec![("diff", json!("diff")), ("power", json!(0))],
                ),
                signal_config("adds", "OFIAdd", vec![("diff", json!("diff"))]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");
        let mut feed = seeded_feed(&graph, &[(100., 10.)], &[(101., 5.), (102., 10.)]);
        send_snapshot(&mut graph, &feed, 1);
        ask(&mut graph, &mut feed, 101., 1.);
        assert_signal_number_close(&graph, "root", 2.);
        for residual in [3., 2.] {
            let trade = TradeUpdate::new(2, Side::Buy, 101., 1.);
            let notes = graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
            assert_eq!(notes.iter().filter(|n| n.id.as_str() == "root").count(), 1);
            assert!(!notes.iter().any(|n| n.id.as_str().starts_with("adds.")));
            assert_signal_number_close(&graph, "linear", residual);
            assert_signal_number_close(&graph, "root", residual.sqrt());
            assert_signal_number_close(&graph, "count.queue", 1.);
        }
        ask(&mut graph, &mut feed, 101., 0.);
        ask(&mut graph, &mut feed, 101., 3.);
        assert_signal_number_close(&graph, "adds.reprice", -3.);
        let fresh = seeded_feed(&graph, &[(100., 12.)], &[(101., 3.), (102., 10.)]);
        graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&fresh, 2));
        buy(&mut graph, &fresh, 101., 1.);
        assert_signal_number_close(&graph, "count.reprice", 1.);
        assert_signal_number_close(&graph, "linear", -1.);
        graph.on_after_packet();
        assert_signal_number_close(&graph, "linear", 0.);
    }

    #[test]
    fn band_mode_signs_units_and_components() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("notional")),
                    ],
                ),
                signal_config("notional", "OFINet", vec![("diff", json!("diff"))]),
                signal_config(
                    "diff_base",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("base")),
                    ],
                ),
                signal_config("base", "OFINet", vec![("diff", json!("diff_base"))]),
                signal_config(
                    "diff_norm",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("normalized")),
                    ],
                ),
                signal_config("norm", "OFINet", vec![("diff", json!("diff_norm"))]),
                signal_config("add", "OFIAdd", vec![("diff", json!("diff_base"))]),
                signal_config("cancel", "OFICancel", vec![("diff", json!("diff_base"))]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        // Initial snapshot: mid = 100.0, band = [99.8, 100.2].
        // Depth in band: bid 99.9 * 10 = 999, ask 100.1 * 10 = 1001 => total = 2000.
        let mut feed = seeded_feed(
            &graph,
            &[(99.9, 10.0), (99.0, 50.0)],
            &[(100.1, 10.0), (101.0, 50.0)],
        );
        send_snapshot(&mut graph, &feed, 1);
        assert_signal_number_close(&graph, "notional", 0.0);
        assert_signal_number_close(&graph, "base", 0.0);

        // 1. Bid add inside band (+5 @ 99.9) => positive OFI.
        feed.apply_book_update(&book_upd(Side::Buy, 99.9, 15.0, 2));
        send_book_delta(&mut graph, &feed, Side::Buy, 99.9, 15.0, 2);
        assert_signal_number_close(&graph, "base", 5.0);
        assert_signal_number_close(&graph, "notional", 5.0 * 99.9);
        assert_signal_number_close(&graph, "add.total", 5.0);
        assert_signal_number_close(&graph, "cancel.total", 0.0);
        // new_depth = 15 * 99.9 + 10 * 100.1 = 2499.5
        assert_signal_number_close(&graph, "norm", (5.0 * 99.9) / (15.0 * 99.9 + 10.0 * 100.1));
        graph.on_after_packet();
        assert_signal_number_close(&graph, "base", 0.0);

        // 2. Bid cancel inside band (-3 @ 99.9) => negative OFI.
        feed.apply_book_update(&book_upd(Side::Buy, 99.9, 12.0, 3));
        send_book_delta(&mut graph, &feed, Side::Buy, 99.9, 12.0, 3);
        assert_signal_number_close(&graph, "base", -3.0);
        assert_signal_number_close(&graph, "add.total", 0.0);
        assert_signal_number_close(&graph, "cancel.total", -3.0);
        graph.on_after_packet();

        // 3. Ask add inside band (+4 @ 100.1) => negative OFI.
        feed.apply_book_update(&book_upd(Side::Sell, 100.1, 14.0, 4));
        send_book_delta(&mut graph, &feed, Side::Sell, 100.1, 14.0, 4);
        assert_signal_number_close(&graph, "base", -4.0);
        assert_signal_number_close(&graph, "add.total", -4.0);
        assert_signal_number_close(&graph, "cancel.total", 0.0);
        graph.on_after_packet();

        // 4. Ask cancel inside band (-6 @ 100.1) => positive OFI.
        feed.apply_book_update(&book_upd(Side::Sell, 100.1, 8.0, 5));
        send_book_delta(&mut graph, &feed, Side::Sell, 100.1, 8.0, 5);
        assert_signal_number_close(&graph, "base", 6.0);
        assert_signal_number_close(&graph, "add.total", 0.0);
        assert_signal_number_close(&graph, "cancel.total", 6.0);
        graph.on_after_packet();

        // 5. Update outside band (99.0 is 100 bps away > 20 bps) => 0.0 OFI.
        feed.apply_book_update(&book_upd(Side::Buy, 99.0, 200.0, 6));
        send_book_delta(&mut graph, &feed, Side::Buy, 99.0, 200.0, 6);
        assert_signal_number_close(&graph, "base", 0.0);
        graph.on_after_packet();
    }

    #[test]
    fn bbo_mode_step_up_and_down_signs() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(0.0)),
                        ("unit", json!("base")),
                    ],
                ),
                signal_config("bbo", "OFINet", vec![("diff", json!("diff"))]),
                signal_config("add", "OFIAdd", vec![("diff", json!("diff"))]),
                signal_config("cancel", "OFICancel", vec![("diff", json!("diff"))]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        let mut feed = seeded_feed(
            &graph,
            &[(100.0, 10.0), (99.0, 25.0)],
            &[(102.0, 12.0), (103.0, 30.0)],
        );
        send_snapshot(&mut graph, &feed, 1);

        // Bid steps UP to 101.0 (qty 7) => +7 (add).
        feed.apply_book_update(&book_upd(Side::Buy, 101.0, 7.0, 2));
        send_book_delta(&mut graph, &feed, Side::Buy, 101.0, 7.0, 2);
        assert_signal_number_close(&graph, "bbo", 7.0);
        assert_signal_number_close(&graph, "add.total", 7.0);
        assert_signal_number_close(&graph, "cancel.total", 0.0);
        graph.on_after_packet();

        // Bid steps DOWN from 101.0 (qty 7) to 100.0 (qty 10) => -7 (cancel of old BBO).
        feed.apply_book_update(&book_upd(Side::Buy, 101.0, 0.0, 3));
        send_book_delta(&mut graph, &feed, Side::Buy, 101.0, 0.0, 3);
        assert_signal_number_close(&graph, "bbo", -7.0);
        assert_signal_number_close(&graph, "add.total", 0.0);
        assert_signal_number_close(&graph, "cancel.total", -7.0);
        graph.on_after_packet();

        // Ask steps DOWN (undercut) to 101.5 (qty 9) => -9 (add).
        feed.apply_book_update(&book_upd(Side::Sell, 101.5, 9.0, 4));
        send_book_delta(&mut graph, &feed, Side::Sell, 101.5, 9.0, 4);
        assert_signal_number_close(&graph, "bbo", -9.0);
        assert_signal_number_close(&graph, "add.total", -9.0);
        assert_signal_number_close(&graph, "cancel.total", 0.0);
        graph.on_after_packet();

        // Ask steps UP from 101.5 (qty 9) to 102.0 (qty 12) => +9 (cancel of old BBO).
        feed.apply_book_update(&book_upd(Side::Sell, 101.5, 0.0, 5));
        send_book_delta(&mut graph, &feed, Side::Sell, 101.5, 0.0, 5);
        assert_signal_number_close(&graph, "bbo", 9.0);
        assert_signal_number_close(&graph, "add.total", 0.0);
        assert_signal_number_close(&graph, "cancel.total", 9.0);
        graph.on_after_packet();
    }

    #[test]
    fn non_passive_book_diff_counts_the_synthetic_trade_reduction() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("unit", json!("base")),
                        ("band_bps", json!(0)),
                        ("passive_only", json!(false)),
                    ],
                ),
                signal_config("cancel", "OFICancel", vec![("diff", json!("diff"))]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");
        let mut feed = seeded_feed(&graph, &[(100., 5.)], &[(101., 5.)]);
        assert!(feed.subscriptions().trade_update_subscribers().is_empty());
        send_snapshot(&mut graph, &feed, 1);
        let trade = TradeUpdate::new(2, Side::Buy, 101., 2.);
        assert!(feed.apply_trade_impact(&trade));
        graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 2));
        assert_signal_number_close(&graph, "cancel.queue", 2.);
    }

    #[test]
    fn excludes_trade_induced_removals_on_both_leading_and_non_leading_venues() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("base")),
                        ("passive_only", json!(true)),
                    ],
                ),
                signal_config("passive", "OFINet", vec![("diff", json!("diff"))]),
                signal_config(
                    "diff_total",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("base")),
                        ("passive_only", json!(false)),
                    ],
                ),
                signal_config("total", "OFINet", vec![("diff", json!("diff_total"))]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        let mut feed = seeded_feed(&graph, &[(99.9, 20.0)], &[(100.1, 20.0)]);
        send_snapshot(&mut graph, &feed, 1);

        // Case 1: Order-by-order / non-leading-trade venue (book removal + trade in same packet).
        // Buy trade of size 6 @ 100.1 reduces ask from 20 -> 14.
        feed.apply_book_update(&book_upd(Side::Sell, 100.1, 14.0, 2));
        send_book_delta(&mut graph, &feed, Side::Sell, 100.1, 14.0, 2);
        graph.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(2, Side::Buy, 100.1, 6.0),
        ));
        assert_signal_number_close(&graph, "passive", 0.0);
        assert_signal_number_close(&graph, "total", 6.0);
        graph.on_after_packet();

        // Case 2: Leading-trade venue (Engine applies `apply_trade_impact` before `on_trade_update`,
        // then emits synthetic book callback, then later the venue sends the matching level update).
        let trade = TradeUpdate::new(3, Side::Sell, 99.9, 5.0);
        assert!(feed.apply_trade_impact(&trade));
        graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
        graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 3));
        assert_signal_number_close(&graph, "passive", 0.0);
        assert_signal_number_close(&graph, "total", -5.0);
        graph.on_after_packet();

        // Later venue book update arrives with the exact reduced bid qty (15.0) + a passive ask add (+4.0).
        let mut batch = MultiLevelBookUpdate::new(
            4,
            vec![
                book_upd(Side::Buy, 99.9, 15.0, 4),
                book_upd(Side::Sell, 100.1, 18.0, 4),
            ],
        );
        feed.apply_multi_level_book_update(&mut batch);
        graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::new(&feed, batch));
        // Only the passive ask add (+4 => -4 OFI) should be emitted.
        assert_signal_number_close(&graph, "passive", -4.0);
        assert_signal_number_close(&graph, "total", -4.0);
        graph.on_after_packet();
    }

    #[test]
    fn snapshot_invalidation_and_recovery_emit_no_spurious_spike() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("unit", json!("base")),
                    ],
                ),
                signal_config("net", "OFINet", vec![("diff", json!("diff"))]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        let net_id = SignalId::from("net");

        // Starts invalid before feed is seeded.
        assert!(!graph.signal_snapshot(&net_id).unwrap().is_valid);

        let mut feed = seeded_feed(&graph, &[(99.9, 10.0)], &[(100.1, 10.0)]);
        send_snapshot(&mut graph, &feed, 1);
        assert!(graph.signal_snapshot(&net_id).unwrap().is_valid);
        assert_signal_number_close(&graph, "net", 0.0);

        // Reseed snapshot with completely different quantities must emit 0.0, not a spike.
        let resync_feed = seeded_feed(&graph, &[(99.9, 500.0)], &[(100.1, 2.0)]);
        graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&resync_feed, 2));
        assert_signal_number_close(&graph, "net", 0.0);
        graph.on_after_packet();

        // Crossed / empty book invalidates signal and clears reference state.
        let empty_feed = seeded_feed(&graph, &[], &[(100.1, 2.0)]);
        send_book_delta(&mut graph, &empty_feed, Side::Buy, 99.9, 0.0, 3);
        assert!(!graph.signal_snapshot(&net_id).unwrap().is_valid);
        graph.on_after_packet();
        assert!(!graph.signal_snapshot(&net_id).unwrap().is_valid);

        // Recovery via non-snapshot update re-seeds cleanly at 0.0 without spiking.
        feed = seeded_feed(&graph, &[(99.9, 100.0)], &[(100.1, 100.0)]);
        send_book_delta(&mut graph, &feed, Side::Buy, 99.9, 100.0, 4);
        assert!(graph.signal_snapshot(&net_id).unwrap().is_valid);
        assert_signal_number_close(&graph, "net", 0.0);
    }

    #[test]
    fn decay_bps_weights_levels_by_distance_from_midpoint() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(20.0)),
                        ("decay_bps", json!(10.0)),
                        ("unit", json!("base")),
                    ],
                ),
                signal_config("decayed", "OFINet", vec![("diff", json!("diff"))]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        // Mid = 100.0; level at 99.9 is 10 bps away => exp(-10/10) = exp(-1).
        let mut feed = seeded_feed(&graph, &[(99.9, 10.0)], &[(100.1, 10.0)]);
        send_snapshot(&mut graph, &feed, 1);

        feed.apply_book_update(&book_upd(Side::Buy, 99.9, 20.0, 2));
        send_book_delta(&mut graph, &feed, Side::Buy, 99.9, 20.0, 2);
        assert_signal_number_close(&graph, "decayed", 10.0 * libm::exp(-1.0));
    }

    #[test]
    fn bbo_queue_reprice_and_power_compression() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(0.0)),
                        ("unit", json!("base")),
                    ],
                ),
                signal_config("add", "OFIAdd", vec![("diff", json!("diff"))]),
                signal_config("cancel", "OFICancel", vec![("diff", json!("diff"))]),
                signal_config(
                    "sqrt",
                    "OFINet",
                    vec![("diff", json!("diff")), ("power", json!(0.5))],
                ),
                signal_config(
                    "sign",
                    "OFINet",
                    vec![("diff", json!("diff")), ("power", json!(0.0))],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        let mut feed = seeded_feed(&graph, &[(100.0, 10.0)], &[(101.0, 10.0)]);
        send_snapshot(&mut graph, &feed, 1);

        // Same-price bid add (+9) => queue_add=+9, reprice_add=0, sqrt=+3, sign=+1.
        feed.apply_book_update(&book_upd(Side::Buy, 100.0, 19.0, 2));
        send_book_delta(&mut graph, &feed, Side::Buy, 100.0, 19.0, 2);
        assert_signal_number_close(&graph, "add.queue", 9.0);
        assert_signal_number_close(&graph, "add.reprice", 0.0);
        assert_signal_number_close(&graph, "sqrt", 3.0);
        assert_signal_number_close(&graph, "sign", 1.0);
        graph.on_after_packet();

        // New best bid at 100.5 (qty=16) => reprice_add=+16, queue_add=0, sqrt=+4, sign=+1.
        feed.apply_book_update(&book_upd(Side::Buy, 100.5, 16.0, 3));
        send_book_delta(&mut graph, &feed, Side::Buy, 100.5, 16.0, 3);
        assert_signal_number_close(&graph, "add.queue", 0.0);
        assert_signal_number_close(&graph, "add.reprice", 16.0);
        assert_signal_number_close(&graph, "sqrt", 4.0);
        assert_signal_number_close(&graph, "sign", 1.0);
        graph.on_after_packet();

        // Full wipe of best bid at 100.5 => reprice_cancel=-16, queue_cancel=0, sqrt=-4, sign=-1.
        feed.apply_book_update(&book_upd(Side::Buy, 100.5, 0.0, 4));
        send_book_delta(&mut graph, &feed, Side::Buy, 100.5, 0.0, 4);
        assert_signal_number_close(&graph, "cancel.queue", 0.0);
        assert_signal_number_close(&graph, "cancel.reprice", -16.0);
        assert_signal_number_close(&graph, "sqrt", -4.0);
        assert_signal_number_close(&graph, "sign", -1.0);
        graph.on_after_packet();
    }

    #[test]
    fn top_n_levels_uses_harmonic_weights_and_partitions_queue_vs_reprice() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(0.0)),
                        ("levels", json!(2)),
                        ("unit", json!("base")),
                    ],
                ),
                signal_config("add", "OFIAdd", vec![("diff", json!("diff"))]),
                signal_config("cancel", "OFICancel", vec![("diff", json!("diff"))]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        // Top 2 bids: 100.0 (rank 0, w=1.0), 99.0 (rank 1, w=0.5). 98.0 is outside top 2.
        let mut feed = seeded_feed(
            &graph,
            &[(100.0, 10.0), (99.0, 20.0), (98.0, 30.0)],
            &[(101.0, 10.0), (102.0, 20.0)],
        );
        send_snapshot(&mut graph, &feed, 1);

        // Add +8 at rank-1 bid 99.0 => queue_add = 8 * (1 / 2) = +4.0.
        feed.apply_book_update(&book_upd(Side::Buy, 99.0, 28.0, 2));
        send_book_delta(&mut graph, &feed, Side::Buy, 99.0, 28.0, 2);
        assert_signal_number_close(&graph, "add.queue", 4.0);
        assert_signal_number_close(&graph, "add.reprice", 0.0);
        graph.on_after_packet();

        // Update outside top-2 cutoff (98.0) => 0.0 impulse.
        feed.apply_book_update(&book_upd(Side::Buy, 98.0, 50.0, 3));
        send_book_delta(&mut graph, &feed, Side::Buy, 98.0, 50.0, 3);
        assert_signal_number_close(&graph, "add.queue", 0.0);
        graph.on_after_packet();

        // New inside bid at 100.5 (qty=6, rank 0, w=1.0) => reprice_add=+6.0, queue_add=0.0.
        feed.apply_book_update(&book_upd(Side::Buy, 100.5, 6.0, 4));
        send_book_delta(&mut graph, &feed, Side::Buy, 100.5, 6.0, 4);
        assert_signal_number_close(&graph, "add.reprice", 6.0);
        assert_signal_number_close(&graph, "add.queue", 0.0);
        graph.on_after_packet();

        // Full wipe of rank-0 bid 100.5 (qty 6 -> 0) => reprice_cancel=-6.0.
        feed.apply_book_update(&book_upd(Side::Buy, 100.5, 0.0, 5));
        send_book_delta(&mut graph, &feed, Side::Buy, 100.5, 0.0, 5);
        assert_signal_number_close(&graph, "cancel.reprice", -6.0);
        graph.on_after_packet();
    }

    #[test]
    fn rejects_invalid_parameters() {
        for (field, bad_val) in [
            ("band_bps", json!(-1.0)),
            ("decay_bps", json!(0.0)),
            ("decay_bps", json!(-5.0)),
            ("levels", json!(0)),
            ("levels", json!(1.5)),
            ("levels", json!(-2)),
            ("unit", json!("usd")),
        ] {
            let mut params = vec![("instrument", Value::String("EX.A".to_owned()))];
            params.push((field, bad_val));
            let cfg = signal_config("diff", "BookDiff", params);
            assert!(
                SignalGraph::from_configs(&[cfg], &SignalRegistry::with_builtins()).is_err(),
                "expected error for invalid {field}"
            );
        }
        let diff = signal_config("diff", "BookDiff", vec![("instrument", json!("EX.A"))]);
        let net = signal_config(
            "net",
            "OFINet",
            vec![("diff", json!("diff")), ("power", json!(-0.5))],
        );
        assert!(SignalGraph::from_configs(&[diff, net], &SignalRegistry::with_builtins()).is_err());
    }

    #[test]
    fn trade_deduction_partitions_queue_and_reprice_cancel_without_phantom_impulses() {
        let mut graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(0.0)),
                        ("unit", json!("base")),
                        ("passive_only", json!(true)),
                    ],
                ),
                signal_config("cancel", "OFICancel", vec![("diff", json!("diff"))]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("graph should build");

        let mut feed = seeded_feed(
            &graph,
            &[(100.0, 1.0), (99.0, 2.0)],
            &[(101.0, 1.0), (102.0, 2.0)],
        );
        send_snapshot(&mut graph, &feed, 1);

        // 1. Leading-trade partial fill: Buy 0.4 @ 101.0 leaves 0.6 at 101.0.
        let partial = TradeUpdate::new(2, Side::Buy, 101.0, 0.4);
        assert!(feed.apply_trade_impact(&partial));
        graph.on_trade_update(&FeedTradeUpdate::new(&feed, partial));
        graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 2));
        assert_signal_number_close(&graph, "cancel.total", 0.0);
        assert_signal_number_close(&graph, "cancel.queue", 0.0);
        assert_signal_number_close(&graph, "cancel.reprice", 0.0);
        graph.on_after_packet();

        // 2. Leading-trade full wipe: Buy 0.6 @ 101.0 wipes best ask to 102.0.
        let wipe = TradeUpdate::new(3, Side::Buy, 101.0, 0.6);
        assert!(feed.apply_trade_impact(&wipe));
        graph.on_trade_update(&FeedTradeUpdate::new(&feed, wipe));
        graph.on_book_update(&FeedBookUpdate::synthetic(&feed, 3));
        assert_signal_number_close(&graph, "cancel.total", 0.0);
        assert_signal_number_close(&graph, "cancel.queue", 0.0);
        assert_signal_number_close(&graph, "cancel.reprice", 0.0);
        graph.on_after_packet();

        // 3. Non-leading-trade venue: book wipe followed by matching trade in same packet.
        feed.apply_book_update(&book_upd(Side::Buy, 100.0, 0.0, 4));
        send_book_delta(&mut graph, &feed, Side::Buy, 100.0, 0.0, 4);
        graph.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(4, Side::Sell, 100.0, 1.0),
        ));
        assert_signal_number_close(&graph, "cancel.total", 0.0);
        assert_signal_number_close(&graph, "cancel.queue", 0.0);
        assert_signal_number_close(&graph, "cancel.reprice", 0.0);
        graph.on_after_packet();

        // 4. Non-leading-trade venue: trade arrives before matching book update.
        // Resting ask at 102.0 is 2.0; Buy 2.0 @ 102.0 matches a full wipe.
        graph.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(5, Side::Buy, 102.0, 2.0),
        ));
        let cancel = graph
            .signal_snapshot(&SignalId::from("cancel.total"))
            .unwrap()
            .value
            .as_f64()
            .unwrap();
        let qc = graph
            .signal_snapshot(&SignalId::from("cancel.queue"))
            .unwrap()
            .value
            .as_f64()
            .unwrap();
        let rc = graph
            .signal_snapshot(&SignalId::from("cancel.reprice"))
            .unwrap()
            .value
            .as_f64()
            .unwrap();
        assert!(
            ((qc + rc) - cancel).abs() <= 1e-9,
            "queue_cancel ({qc}) + reprice_cancel ({rc}) must equal cancel ({cancel})"
        );
        assert_signal_number_close(&graph, "cancel.queue", 0.0);
        assert_signal_number_close(&graph, "cancel.reprice", -2.0);
        graph.on_after_packet();

        // 5. Leading-trade crossing stale level in band mode: Sell 2 @ 99.0 clears
        // stale bid 100.0 (qty 5) and consumes 2 of 99.0 (qty 10 -> 8).
        // The stale-level wipe stays in reprice_cancel (-5) while queue_cancel is 0.
        let mut band_graph = SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("band_bps", json!(200.0)),
                        ("unit", json!("base")),
                    ],
                ),
                signal_config("cancel", "OFICancel", vec![("diff", json!("diff"))]),
            ],
            &SignalRegistry::with_builtins(),
        )
        .expect("band graph should build");
        let mut band_feed =
            seeded_feed(&band_graph, &[(100.0, 5.0), (99.0, 10.0)], &[(101.0, 10.0)]);
        send_snapshot(&mut band_graph, &band_feed, 1);
        let crossing = TradeUpdate::new(2, Side::Sell, 99.0, 2.0);
        assert!(band_feed.apply_trade_impact(&crossing));
        band_graph.on_trade_update(&FeedTradeUpdate::new(&band_feed, crossing));
        band_graph.on_book_update(&FeedBookUpdate::synthetic(&band_feed, 2));
        assert_signal_number_close(&band_graph, "cancel.total", -5.0);
        assert_signal_number_close(&band_graph, "cancel.queue", 0.0);
        assert_signal_number_close(&band_graph, "cancel.reprice", -5.0);

        // 6. Second trade in the SAME packet after a crossing trade must not
        // match the stale level cleared by the first trade.
        // Resting bid at 99.0 is now 8.0; unmatched Sell 3 @ 99.0 is a partial fill.
        band_graph.on_trade_update(&FeedTradeUpdate::new(
            &band_feed,
            TradeUpdate::new(2, Side::Sell, 99.0, 3.0),
        ));
        // Book update arrives reducing 99.0 from 8.0 -> 5.0 (queue_cancel = -3.0).
        band_feed.apply_book_update(&book_upd(Side::Buy, 99.0, 5.0, 2));
        send_book_delta(&mut band_graph, &band_feed, Side::Buy, 99.0, 5.0, 2);
        assert_signal_number_close(&band_graph, "cancel.total", -5.0);
        assert_signal_number_close(&band_graph, "cancel.queue", 0.0);
        assert_signal_number_close(&band_graph, "cancel.reprice", -5.0);
        band_graph.on_after_packet();

        // 7. Two opposite-side trades before book updates in one packet must not
        // cross-contaminate via signed debt.
        let mut mixed_feed = seeded_feed(
            &band_graph,
            &[(100.0, 5.0), (99.0, 10.0)],
            &[(101.0, 2.0), (102.0, 10.0)],
        );
        send_snapshot(&mut band_graph, &mixed_feed, 3);
        band_graph.on_trade_update(&FeedTradeUpdate::new(
            &mixed_feed,
            TradeUpdate::new(4, Side::Sell, 100.0, 2.0),
        ));
        band_graph.on_trade_update(&FeedTradeUpdate::new(
            &mixed_feed,
            TradeUpdate::new(4, Side::Buy, 101.0, 2.0),
        ));
        // Matching book updates arrive: bid 100.0 partial (5 -> 3), ask 101.0 wiped (2 -> 0).
        mixed_feed.apply_book_update(&book_upd(Side::Buy, 100.0, 3.0, 4));
        send_book_delta(&mut band_graph, &mixed_feed, Side::Buy, 100.0, 3.0, 4);
        mixed_feed.apply_book_update(&book_upd(Side::Sell, 101.0, 0.0, 4));
        send_book_delta(&mut band_graph, &mixed_feed, Side::Sell, 101.0, 0.0, 4);
        assert_signal_number_close(&band_graph, "cancel.total", 0.0);
        assert_signal_number_close(&band_graph, "cancel.queue", 0.0);
        assert_signal_number_close(&band_graph, "cancel.reprice", 0.0);
        band_graph.on_after_packet();

        // 8. Simultaneous opposite-side cancels in one packet (passive ask wipe +5,
        // trade-induced bid wipe -3). The sell of 3 matches only the bid,
        // leaving the full ask removal of +5.
        let mut sim_feed = seeded_feed(
            &band_graph,
            &[(100.0, 3.0), (99.0, 10.0)],
            &[(101.0, 5.0), (102.0, 10.0)],
        );
        send_snapshot(&mut band_graph, &sim_feed, 5);
        sim_feed.apply_book_update(&book_upd(Side::Sell, 101.0, 0.0, 6));
        send_book_delta(&mut band_graph, &sim_feed, Side::Sell, 101.0, 0.0, 6);
        sim_feed.apply_book_update(&book_upd(Side::Buy, 100.0, 0.0, 6));
        send_book_delta(&mut band_graph, &sim_feed, Side::Buy, 100.0, 0.0, 6);
        band_graph.on_trade_update(&FeedTradeUpdate::new(
            &sim_feed,
            TradeUpdate::new(6, Side::Sell, 100.0, 3.0),
        ));
        assert_signal_number_close(&band_graph, "cancel.total", 5.0);
        assert_signal_number_close(&band_graph, "cancel.queue", 0.0);
        assert_signal_number_close(&band_graph, "cancel.reprice", 5.0);
        band_graph.on_after_packet();

        // 9. Non-finite trade size must be ignored consistently across all cancel components.
        band_graph.on_trade_update(&FeedTradeUpdate::new(
            &sim_feed,
            TradeUpdate::new(7, Side::Buy, 102.0, f64::NAN),
        ));
        assert_signal_number_close(&band_graph, "cancel.total", 0.0);
        assert_signal_number_close(&band_graph, "cancel.queue", 0.0);
        assert_signal_number_close(&band_graph, "cancel.reprice", 0.0);
    }

    fn attribution_graph(unit: &str, power: f64, levels: Option<usize>) -> SignalGraph {
        SignalGraph::from_configs(
            &[
                signal_config(
                    "diff",
                    "BookDiff",
                    vec![
                        ("instrument", json!("EX.A")),
                        ("unit", json!(unit)),
                        ("band_bps", json!(300.0)),
                        ("levels", json!(levels)),
                    ],
                ),
                signal_config(
                    "cancel",
                    "OFICancel",
                    vec![("diff", json!("diff")), ("power", json!(power))],
                ),
                signal_config(
                    "net",
                    "OFINet",
                    vec![("diff", json!("diff")), ("power", json!(power))],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap()
    }

    fn ask(graph: &mut SignalGraph, feed: &mut Feed, price: f64, qty: f64) {
        feed.apply_book_update(&book_upd(Side::Sell, price, qty, 2));
        send_book_delta(graph, feed, Side::Sell, price, qty, 2);
    }

    fn buy(graph: &mut SignalGraph, feed: &Feed, price: f64, qty: f64) {
        graph.on_trade_update(&FeedTradeUpdate::new(
            feed,
            TradeUpdate::new(2, Side::Buy, price, qty),
        ));
    }

    fn assert_cancels(graph: &SignalGraph, cancel: f64, queue: f64, reprice: f64) {
        assert_signal_number_close(graph, "cancel.total", cancel);
        assert_signal_number_close(graph, "cancel.queue", queue);
        assert_signal_number_close(graph, "cancel.reprice", reprice);
    }

    #[test]
    fn mixed_prices_keep_the_unrelated_wipe_in_reprice_cancel() {
        // The second batch in the Databento MBO live/replay test. Fill records
        // do not mutate the book. The corresponding Cancel carries the reduction.
        for trade_first in [true, false] {
            let mut graph = attribution_graph("base", 1.0, None);
            let mut feed = seeded_feed(&graph, &[(500., 100.)], &[(500.02, 200.), (500.05, 10.)]);
            send_snapshot(&mut graph, &feed, 1);
            ask(&mut graph, &mut feed, 500.05, 0.);
            if trade_first {
                buy(&mut graph, &feed, 500.02, 50.);
            }
            ask(&mut graph, &mut feed, 500.02, 150.);
            if !trade_first {
                buy(&mut graph, &feed, 500.02, 50.);
            }
            assert_cancels(&graph, 10., 0., 10.);
            assert_signal_number_close(&graph, "net", 10.);
        }
    }

    #[test]
    fn split_trades_match_one_wipe_before_compression() {
        for power in [1., 0.5, 0.] {
            for trade_first in [true, false] {
                let mut graph = attribution_graph("base", power, None);
                let mut feed = seeded_feed(&graph, &[(100., 5.)], &[(101., 5.), (102., 2.)]);
                send_snapshot(&mut graph, &feed, 1);
                if !trade_first {
                    ask(&mut graph, &mut feed, 101., 0.);
                }
                buy(&mut graph, &feed, 101., 2.);
                if !trade_first {
                    let expected = libm::pow(3.0, power);
                    assert_cancels(&graph, expected, 0., expected);
                }
                buy(&mut graph, &feed, 101., 3.);
                if trade_first {
                    ask(&mut graph, &mut feed, 101., 0.);
                }
                assert_cancels(&graph, 0., 0., 0.);
                assert_signal_number_close(&graph, "net", 0.);
            }
        }
    }

    #[test]
    fn matched_trade_uses_original_rank_and_depth_in_both_orders() {
        for trade_first in [true, false] {
            // The book has fewer than three levels on both sides.
            let mut graph = attribution_graph("normalized", 0.5, Some(3));
            let mut feed = seeded_feed(&graph, &[(100., 5.)], &[(101., 5.), (102., 4.)]);
            send_snapshot(&mut graph, &feed, 1);
            if trade_first {
                buy(&mut graph, &feed, 102., 1.);
            }
            ask(&mut graph, &mut feed, 102., 2.);
            if !trade_first {
                buy(&mut graph, &feed, 102., 1.);
            }
            // One lot remains passive at rank 1, with pre-update depth 500 + 505 + 204.
            let expected = (51_f64 / 1209.).sqrt();
            assert_cancels(&graph, expected, expected, 0.);
            assert_signal_number_close(&graph, "net", expected);
        }
    }

    #[test]
    fn unmatched_trades_do_not_carry_over_to_another_packet() {
        let mut graph = attribution_graph("base", 1., None);
        let mut feed = seeded_feed(&graph, &[(100., 5.)], &[(101., 5.), (102., 2.)]);
        send_snapshot(&mut graph, &feed, 1);
        buy(&mut graph, &feed, 101., 2.);
        assert_cancels(&graph, -2., -2., 0.);
        graph.on_after_packet();
        ask(&mut graph, &mut feed, 101., 3.);
        assert_cancels(&graph, 2., 2., 0.);
    }

    #[test]
    fn trade_order_prefers_its_own_wipe_over_an_earlier_same_price_reduction() {
        let mut graph = attribution_graph("base", 1., None);
        let mut feed = seeded_feed(&graph, &[(100., 5.)], &[(101., 7.), (102., 2.)]);
        send_snapshot(&mut graph, &feed, 1);
        ask(&mut graph, &mut feed, 101., 5.);
        for (qty, size) in [(3., 2.), (0., 3.)] {
            let update = book_upd(Side::Sell, 101., qty, 2);
            feed.apply_book_update(&update);
            let mut event = FeedBookUpdate::new(&feed, update);
            event.is_trade_order = true;
            graph.on_book_update(&event);
            buy(&mut graph, &feed, 101., size);
            assert_cancels(&graph, 2., 2., 0.);
        }
    }

    #[test]
    fn partial_fill_leaves_the_unmatched_part_of_a_wipe_passive() {
        let mut graph = attribution_graph("base", 0.5, None);
        let mut feed = seeded_feed(&graph, &[(100., 5.)], &[(101., 5.), (102., 2.)]);
        send_snapshot(&mut graph, &feed, 1);
        buy(&mut graph, &feed, 101., 1.);
        ask(&mut graph, &mut feed, 101., 0.);
        assert_cancels(&graph, 2., 0., 2.);
    }

    #[test]
    fn decimal_fill_does_not_leave_a_rounding_event() {
        for trade_first in [true, false] {
            let mut graph = attribution_graph("base", 0., None);
            let mut feed = seeded_feed(&graph, &[(100., 5.)], &[(101., 10000.)]);
            send_snapshot(&mut graph, &feed, 1);
            if trade_first {
                buy(&mut graph, &feed, 101., 0.1);
            }
            ask(&mut graph, &mut feed, 101., 9999.9);
            if !trade_first {
                buy(&mut graph, &feed, 101., 0.1);
            }
            assert_cancels(&graph, 0., 0., 0.);
        }
    }
}
