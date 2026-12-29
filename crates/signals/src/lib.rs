//! Runtime support for signal dependency graphs.
//!
//! Signals can subscribe to feed-level book/trade updates and can also depend
//! on other signals. The runtime invokes callbacks in topological order so
//! downstream signals observe upstream changes in the same packet.
//!
//! An impulse is a signal whose value is meaningful only within the market data
//! packet that produced it. Impulse signals typically set a non-zero value from
//! a feed callback, allow downstream readers to observe it, then subscribe to
//! `on_after_packet` and reset themselves before the next packet.
//! Signals that need final packet values before after-packet cleanup subscribe
//! to `on_before_end_of_packet`, which runs after packet feed callbacks and
//! before `on_after_packet`.

use monte_config::SignalConfig;
use monte_core::{Candle, InstrumentId, SignalId};
use monte_feed::{
    Feed, FeedBookUpdate, FeedMultiLevelBookUpdate, FeedScalarUpdate, FeedSubscriptions,
    FeedTradeUpdate, MarketDataUpdate,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "profiling")]
use std::time::Instant;

mod adapter;
extern crate self as monte_signals;
#[doc(hidden)]
pub mod author;
#[doc(hidden)]
pub mod params;

/// Types and attributes for defining a Signal.
///
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct BadIo<'a> { input: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(chagne, cleanup)]
///     fn read(&mut self, io: BadIo<'_>) { io.out.write_or_invalidate(io.input.get()); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct BadIo<'a> { input: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(change)]
///     fn read(&mut self, io: BadIo<'_>) { io.out.write_or_invalidate(io.input.get()); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Io)] struct BadIo<'a> { input: f64, out: Output<'a, f64> }
/// ```
/// ```
/// use monte_signals::prelude::*;
/// mod counter {
///     use super::*;
///     /// Counts updates.
///     #[derive(Default)]
///     pub struct Counter {
///         #[cfg(any())]
///         disabled: DisabledType,
///         /// Current count.
///         pub count: usize,
///     }
///     #[derive(Io)]
///     pub struct CounterIo<'a> {
///         #[cfg(any())]
///         unused: Output<'a, DisabledType>,
///         pub out: Output<'a, f64>,
///     }
///     #[signal(name = "Counter")]
///     impl Counter {
///         #[on(now)]
///         fn publish(&mut self, io: CounterIo<'_>) { self.count += 1; super::publish(self, io); }
///     }
/// }
/// fn publish(c: &counter::Counter, io: counter::CounterIo<'_>) { io.out.write(c.count as f64); }
/// # fn main() {}
/// ```
/// ```compile_fail
/// use monte_signals::author::ValueKind;
/// ```
/// ```compile_fail,E0382
/// use monte_signals::prelude::*;
/// fn reset(out: Output<'_, f64>) {
///     out.write(0.0);
///     out.invalidate();
/// }
/// ```
/// ```compile_fail,E0521
/// use monte_signals::prelude::*;
/// use std::cell::Cell;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct BadIo<'a> { input: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(change, ignore_cleanup)]
///     fn swap(&mut self, io: BadIo<'_>) {
///         thread_local! { static PORT: Cell<Option<Input<'static, f64>>> = Cell::new(None); }
///         let mut local = Some(io.input);
///         PORT.with(|port| port.swap(Cell::from_mut(&mut local)));
///     }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Pulse;
/// #[derive(Io)] struct Ports<'a> { input: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Pulse")]
/// impl Pulse {
///     #[on(startup, change, ignore_cleanup)]
///     fn update(&mut self, io: Ports<'_>) { io.out.write_or_invalidate(io.input.get()); }
///     #[on(after_packet)]
///     fn reset(&mut self, io: Ports<'_>) { io.out.write(0.); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Params)] struct Pulse { interval: u64 }
/// #[derive(Io)] struct Ports<'a> { out: Output<'a, f64> }
/// #[signal(name = "Pulse", params = Self)]
/// impl Pulse {
///     #[on(clock(interval), now)]
///     fn update(&mut self, io: Ports<'_>) { io.out.write(1.); }
///     #[on(clock_reset)]
///     fn reset(&mut self, io: Ports<'_>) { io.out.write(0.); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Io)] struct Ports<'a, const N: usize> { out: Output<'a, f64> }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct Ports<'a> { clock: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(now, while_active(clock))]
///     fn tick(&mut self) {}
///     #[on(change, cleanup)]
///     fn read(&mut self, io: Ports<'_>) { io.out.write_or_invalidate(io.clock.get()); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct Ports<'a> { clock: Option<Input<'a, f64>>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(change, while_active(clock))]
///     fn read(&mut self, io: Ports<'_>) { io.out.write(1.); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct Ports<'a> { out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(now)]
///     fn sample(&mut self, io: Ports<'_>) { io.out.write(1.); }
///     #[on(after_packet(manual))]
///     fn reset(&mut self, io: Ports<'_>) { io.out.write(0.); }
/// }
/// ```
pub mod prelude {
    pub use crate::author::{
        AfterPacket, BookPricing, Input, Inputs, Now, Output, OwnOrders, PortValue, SignalConfig,
        Value, ValueEq,
    };
    pub use crate::{
        BookReach, BuildError, MarketDataUpdateFilter, OwnOrdersUpdate, SignalRegistry, SignalValue,
    };
    pub use monte_core::{Candle, InstrumentId};
    pub use monte_feed::{
        FeedBookUpdate, FeedMultiLevelBookUpdate, FeedScalarUpdate, FeedTradeUpdate,
        MarketDataUpdate,
    };
    pub use monte_signals_macros::{Choice, Io, Params, signal};
}

mod book_pricing;
mod candles;
mod context;
mod data;
mod event_scope;
mod nodes;
mod own_orders;
mod packet;
mod profile;
mod run;
mod signals;

use nodes::{Definition, Edge, Event, Readers, Route, Target, add_bit};
use run::Engine;

pub use adapter::{Dependency, SignalContext};
use author::{Io, PortType, Ports};
use context::SignalIndices;
use context::SignalSnapshot;
pub use context::{SignalUpdate, SignalValue, ValueRef, ValueType};
impl Default for BookReach {
    fn default() -> Self {
        Self::BEST
    }
}

pub use own_orders::{AdjustedLevel, OwnLevel, OwnOrdersUpdate, OwnRestingOrders};
#[cfg(feature = "profiling")]
use profile::SignalEventKind;
#[cfg(feature = "profiling")]
pub use profile::{SignalEventPhaseProfile, SignalGraphProfile, SignalProfile, TimedCounter};
#[cfg(feature = "profiling")]
pub use profile::{
    format_profile_duration, format_profile_ns, profile_start, record_profile_counter,
    write_indented_profile_counter_line, write_profile_counter_line,
};
use signals::{
    AccumulatorSignal, AggressorTradeSignal, AmountBaseSignal, AmountNormalizedSignal,
    AmountNotionalSignal, BlockchainSignal, BollingerBandsSignal, BookActivitySignal,
    BookCurveFarPriceSignal, BookCurveNearPriceSignal, BookDiffSignal, BookLevelPriceSignal,
    BookLevelQuantitySignal, CandleSignal, CondSignal, ConstantSignal, EmaSignal, EwBetaSignal,
    EwCorrSignal, EwCovSignal, EwMomentsSignal, EwResidualSignal, ExpressionSignal,
    ExternalScalarSignal, ImpliedApySignal, InvalidSignal, LinearCombinationSignal,
    MarketDataCountsSignal, MeanPriceForNotionalSignal, MeanPriceForRestingQuantitySignal,
    MeanPriceForSizeSignal, MicropriceSignal, MidpointSignal, NowSignal, OfiAddSignal,
    OfiCancelSignal, OfiNetSignal, RealizedApySignal, RollingWindowSignal, RunningStatsSignal,
    SidePriceForNotionalSignal, SidePriceForRestingQuantitySignal, SidePriceForSizeSignal,
    SignedPowerNotionalImpulseSignal, TimeClockSignal, TimeLagSignal, TimeToExpirySignal,
    ToNumberSignal, TradeImpactBpsImpulseSignal, TradePacketSignal, TradeSignal,
    TreeEnsembleSignal, VolumeClockedEmaSignal, WeightedEmaSignal, WindowLatestSignal,
    WindowMedianSignal, WindowQ25Signal, WindowQ75Signal, WindowRankSignal,
};
pub use signals::{Hold, PreviousPacket};

/// Bitmask of [`monte_feed::MarketDataUpdatePayload`] kinds a signal wants
/// delivered via [`Signal::on_market_data_update`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarketDataUpdateFilter(u8);

impl MarketDataUpdateFilter {
    pub const SNAPSHOT: Self = Self(1 << 0);
    pub const LEVEL: Self = Self(1 << 1);
    pub const ORDER: Self = Self(1 << 2);
    pub const TRADE_ORDER: Self = Self(1 << 3);
    pub const PUBLIC_TRADE: Self = Self(1 << 4);
    pub const ACCOUNT_TRADE: Self = Self(1 << 5);
    pub const ORDER_LIFECYCLE: Self = Self(1 << 6);
    pub const SCALAR: Self = Self(1 << 7);
    pub const TRADES: Self = Self(Self::PUBLIC_TRADE.0 | Self::TRADE_ORDER.0);
    pub const ALL: Self = Self(0xff);

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub(crate) fn payload_kind_index(payload: &monte_feed::MarketDataUpdatePayload) -> usize {
        use monte_feed::MarketDataUpdatePayload as P;
        match payload {
            P::Snapshot(_) => 0,
            P::Level(_) => 1,
            P::Order(_) => 2,
            P::TradeOrder(_) => 3,
            P::PublicTrade(_) => 4,
            P::AccountTrade(_) => 5,
            P::OrderLifecycle(_) => 6,
            P::Scalar(_) => 7,
        }
    }

    pub(crate) const fn contains_kind_index(self, kind_index: usize) -> bool {
        (self.0 & (1u8 << kind_index)) != 0
    }
}

/// How deep a signal reads each book it subscribes to, on either side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BookReach {
    /// Levels from the best price, so `1` reads the best level only.
    pub levels: usize,
    /// How many of `levels` are there only to replace levels that hold
    /// nothing but our own orders.
    pub own_levels: usize,
    /// Distance from the best price, in basis points. Infinite for a signal
    /// that walks the book until it fills its target.
    pub bps: f64,
}

impl BookReach {
    pub const BEST: Self = Self {
        levels: 1,
        own_levels: 0,
        bps: 0.0,
    };

    pub fn levels(levels: usize) -> Self {
        Self {
            levels,
            ..Self::BEST
        }
    }

    pub fn adjusted(levels: usize, exclude_own: bool) -> Self {
        let raw = if exclude_own {
            own_orders::raw_depth(levels)
        } else {
            levels
        };
        Self {
            own_levels: raw - levels,
            ..Self::levels(raw)
        }
    }

    fn depth_price(levels: usize, limit: Option<f64>, exclude_own: bool) -> Self {
        Self {
            bps: limit.unwrap_or(f64::INFINITY),
            ..Self::adjusted(levels, exclude_own)
        }
    }

    /// `None` is no limit.
    pub fn bps(limit: Option<f64>) -> Self {
        Self {
            bps: limit.unwrap_or(f64::INFINITY),
            ..Self::BEST
        }
    }
}

/// # Safety
/// The macro pairs each handler with its exact node type and port layout.
#[doc(hidden)]
pub unsafe trait Calculation: Sized + 'static {
    type Layout: 'static;
    type Io<'a>: Io<'a, Layout = Self::Layout>;
    const NAME: &'static str;
    const VARIANT: Option<PortType> = None;
    /// The outputs depend only on the current inputs, so extra runs can be skipped.
    const PURE: bool = false;
    const CALLBACKS: &'static [nodes::Callback];
    fn build(config: &SignalConfig) -> Result<Self, BuildError>;
    fn schema() -> author::SignalSchema;
    fn subscriptions(&self) -> author::Subscriptions;
}

pub trait Signal {
    fn id(&self) -> &SignalId;
    fn dependencies(&self) -> &[SignalId];

    /// The dependency, if any, that must be active (valid, finite, and nonzero)
    /// for this signal to do anything when a dependency changes, as `clock` is
    /// for `EMA`. The graph then does not call the signal for a change that
    /// happens while the clock is idle, including the clock turning off.
    ///
    /// Return it only if [`Self::on_signal_update`],
    /// [`Self::on_signal_valid_update`], and
    /// [`Self::on_after_packet_signal_changed`] all return no changes and leave
    /// the signal's state alone while the clock is idle. A signal that rearms
    /// when its clock turns off (`Aggregate`), or that applies another
    /// dependency right away (`BollingerBand` with `num_std`), must not.
    ///
    /// It must be one of [`Self::dependencies`], and the graph reads it once,
    /// when it is built.
    fn gating_clock(&self) -> Option<&SignalId> {
        None
    }

    fn book_update_subscriptions(&self) -> &[InstrumentId] {
        &[]
    }

    /// How deep this signal reads the books in `book_update_subscriptions`.
    /// Override it when that is past the best level: a feed can drop deeper
    /// levels (`max_book_depth_bps`), and the engine refuses to run a signal
    /// that reads past what its feed keeps.
    fn book_reach(&self) -> BookReach {
        BookReach::BEST
    }

    fn trade_update_subscriptions(&self) -> &[InstrumentId] {
        &[]
    }

    fn scalar_update_subscriptions(&self) -> &[InstrumentId] {
        &[]
    }

    fn candle_instrument(&self) -> Option<&InstrumentId> {
        None
    }

    /// Instruments whose raw, venue-specific [`MarketDataUpdate`]s this signal
    /// subscribes to directly (bypassing `Feed` normalization).
    fn market_data_update_subscriptions(&self) -> &[InstrumentId] {
        &[]
    }

    /// Payload kinds delivered to [`Self::on_market_data_update`]. Defaults to
    /// [`MarketDataUpdateFilter::ALL`].
    fn market_data_update_filter(&self) -> MarketDataUpdateFilter {
        MarketDataUpdateFilter::ALL
    }

    fn after_packet_subscribed(&self) -> bool {
        false
    }

    /// When `true` (and [`Self::after_packet_subscribed`] is `true`), the graph
    /// only invokes [`Self::on_after_packet`] for packets in which this signal
    /// reported a value or validity change or explicitly requested cleanup
    /// via [`Self::needs_after_packet_cleanup`].
    fn after_packet_only_when_updated(&self) -> bool {
        false
    }

    /// Called after a feed callback returns no changes, only for subscribers
    /// that opt into [`Self::after_packet_only_when_updated`]. Return true to
    /// schedule [`Self::on_after_packet`] without notifying dependents now.
    /// Multiple requests in the same packet schedule just one callback.
    fn needs_after_packet_cleanup(&self) -> bool {
        false
    }

    fn before_end_of_packet_subscribed(&self) -> bool {
        false
    }

    /// Whether an event that changes none of this signal's inputs can still
    /// change what it publishes, then or later, as `TimeLag` samples its input
    /// whenever `now_ns` advances. Strategies simulated in one batch share a
    /// signal only when it cannot, or when they take exactly the same events.
    ///
    /// The default says it can for every signal called on such events. Override
    /// it only when those calls do nothing, such as a reset of a value already
    /// reset.
    fn sees_every_event(&self) -> bool {
        self.now_subscribed()
            || self.before_end_of_packet_subscribed()
            || (self.after_packet_subscribed() && !self.after_packet_only_when_updated())
    }

    /// The interval, in nanoseconds, of the time clock this signal pulses
    /// on, if any. The graph calls `on_time_clock` only on ticks where a clock
    /// with exactly this interval fires.
    fn time_clock_interval_ns(&self) -> Option<u64> {
        None
    }

    /// Whether to call `on_now_changed` when the graph's `now_ns` advances to
    /// a new value, before the event that advanced it is applied.
    fn now_subscribed(&self) -> bool {
        false
    }

    /// Instruments whose own resting orders this signal reads, through
    /// `SignalContext::own_resting_orders`. The graph calls
    /// `on_own_resting_orders_update` when they change on one of them.
    fn own_resting_order_subscriptions(&self) -> &[InstrumentId] {
        &[]
    }

    /// Number of external levels the graph keeps for this signal on each
    /// own-order subscription, in [bid, ask] order. Zero for a signal that
    /// walks the feed itself, through
    /// [`Self::on_own_resting_orders_update_with_feed`].
    fn adjusted_depth(&self) -> [usize; 2] {
        [0, 0]
    }

    /// Resolves each `Dependency` the signal reads through. The graph calls this
    /// once, after building its context and before any callback.
    ///
    /// Resolved indices hold for the graph's lifetime because the graph never
    /// adds, removes, or reorders signals. Any change that rebuilds the
    /// context's index map must call this again on every signal: indices
    /// follow topological order, so one insertion can shift the rest, and a
    /// stale index reads the wrong signal rather than panicking.
    fn resolve_dependencies(&mut self, _ctx: &SignalContext) {}

    /// The type of every valid value this signal publishes. Override it for a
    /// signal that publishes integers or text, or passes an input's value
    /// through ([`SignalContext::dependency_value_type`]).
    ///
    /// The graph calls this once, after [`Self::resolve_dependencies`], so the
    /// type cannot change during a run. Signal sampling's `npy` output fails on
    /// a value of another type.
    fn value_type(&self, _ctx: &SignalContext) -> ValueType {
        ValueType::Number
    }

    fn on_book_update(&mut self, _ctx: &SignalContext, _event: &FeedBookUpdate) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_multi_level_book_update(
        &mut self,
        ctx: &SignalContext,
        event: &FeedMultiLevelBookUpdate,
    ) -> SignalUpdate {
        self.on_book_update(ctx, &event.as_book_update())
    }

    fn on_trade_update(&mut self, _ctx: &SignalContext, _event: &FeedTradeUpdate) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_scalar_update(
        &mut self,
        _ctx: &SignalContext,
        _event: &FeedScalarUpdate,
    ) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_candle(&mut self, _ctx: &SignalContext, _candle: &Candle) -> SignalUpdate {
        SignalUpdate::none()
    }

    /// Invoked when a raw [`MarketDataUpdate`] arrives for an instrument in
    /// [`Self::market_data_update_subscriptions`], before `Feed` applies it.
    fn on_market_data_update(
        &mut self,
        _ctx: &SignalContext,
        _event: &MarketDataUpdate,
    ) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_signal_update(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_signal_valid_update(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_after_packet(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_before_end_of_packet(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_after_packet_signal_changed(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_time_clock(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_time_clock_cleanup(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_now_changed(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        SignalUpdate::none()
    }

    fn on_own_resting_orders_update(
        &mut self,
        _ctx: &SignalContext,
        _instrument: &InstrumentId,
    ) -> SignalUpdate {
        SignalUpdate::none()
    }

    /// What the graph calls when our orders on `instrument` change. Override
    /// it instead of [`Self::on_own_resting_orders_update`] to read the book
    /// as it stands; `feed` is `None` before the instrument has one.
    fn on_own_resting_orders_update_with_feed(
        &mut self,
        ctx: &SignalContext,
        instrument: &InstrumentId,
        _feed: Option<&Feed>,
    ) -> SignalUpdate {
        self.on_own_resting_orders_update(ctx, instrument)
    }

    fn value(&self) -> SignalValue;
    fn is_valid(&self) -> bool;

    /// Returns the output the graph caches. An override must return the same
    /// value and validity as `(self.value(), self.is_valid())`.
    fn snapshot(&self) -> SignalSnapshot {
        SignalSnapshot {
            value: self.value(),
            is_valid: self.is_valid(),
        }
    }
}

pub type SignalConstructor = fn(&SignalConfig) -> Result<Box<dyn Signal>, BuildError>;

/// One factory per registered type per graph. Implementations group outputs by
/// their computation parameters and retain shared state through the outputs.
pub trait SignalFactory {
    fn build(&mut self, config: &SignalConfig) -> Result<Box<dyn Signal>, BuildError>;
}

#[derive(Clone)]
enum Constructor {
    Typed {
        name: &'static str,
        build: fn(&SignalConfig) -> Result<Definition, BuildError>,
        schema: author::SignalSchema,
    },
    Single(SignalConstructor),
    Factory(fn() -> Box<dyn SignalFactory>),
}

#[derive(Clone, Default)]
pub struct SignalRegistry {
    constructors: BTreeMap<String, Constructor>,
    custom_types: BTreeMap<&'static str, std::any::TypeId>,
}

impl SignalRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_builtins() -> Self {
        let mut registry = Self::new();
        registry.register_signal::<BookActivitySignal>();
        registry.register_signal::<AmountBaseSignal>();
        registry.register_signal::<AmountNotionalSignal>();
        registry.register_signal::<AmountNormalizedSignal>();
        registry.register_signal::<RollingWindowSignal>();
        registry.register_signal::<WindowRankSignal>();
        registry.register_signal::<WindowQ25Signal>();
        registry.register_signal::<WindowMedianSignal>();
        registry.register_signal::<WindowQ75Signal>();
        registry.register_signal::<WindowLatestSignal>();
        registry.register_signal::<EwMomentsSignal>();
        registry.register_signal::<EwCovSignal>();
        registry.register_signal::<EwBetaSignal>();
        registry.register_signal::<EwCorrSignal>();
        registry.register_signal::<EwResidualSignal>();
        registry.register_signal::<RealizedApySignal>();
        registry.register_signal::<MidpointSignal>();
        registry.register_signal::<MicropriceSignal>();
        registry.register_signal::<SidePriceForSizeSignal>();
        registry.register_signal::<MeanPriceForSizeSignal>();
        registry.register_signal::<SidePriceForNotionalSignal>();
        registry.register_signal::<MeanPriceForNotionalSignal>();
        registry.register_signal::<SidePriceForRestingQuantitySignal>();
        registry.register_signal::<MeanPriceForRestingQuantitySignal>();
        registry.register_signal::<LinearCombinationSignal>();
        registry.register_signal::<ConstantSignal>();
        registry.register_signal::<InvalidSignal>();
        registry.register_signal::<CondSignal<f64>>();
        registry.register_signal::<CondSignal<i128>>();
        registry.register_signal::<CondSignal<String>>();
        registry.register_signal::<TimeClockSignal>();
        registry.register_signal::<EmaSignal>();
        registry.register_signal::<WeightedEmaSignal>();
        registry.register_signal::<BollingerBandsSignal>();
        registry.register_signal::<VolumeClockedEmaSignal>();
        registry.register_signal::<ExpressionSignal>();
        registry.register_signal::<AccumulatorSignal>();
        registry.register_signal::<RunningStatsSignal>();
        registry.register_signal::<Hold<f64>>();
        registry.register_signal::<Hold<i128>>();
        registry.register_signal::<Hold<String>>();
        registry.register_signal::<PreviousPacket<f64>>();
        registry.register_signal::<PreviousPacket<i128>>();
        registry.register_signal::<PreviousPacket<String>>();
        registry.register_signal::<BookLevelPriceSignal>();
        registry.register_signal::<BookLevelQuantitySignal>();
        registry.register_signal::<BookCurveNearPriceSignal>();
        registry.register_signal::<BookCurveFarPriceSignal>();
        registry.register_signal::<CandleSignal>();
        registry.register_signal::<BookDiffSignal>();
        registry.register_signal::<OfiAddSignal>();
        registry.register_signal::<OfiCancelSignal>();
        registry.register_signal::<OfiNetSignal>();
        registry.register_signal::<BlockchainSignal>();
        registry.register_signal::<ExternalScalarSignal>();
        registry.register_signal::<TradeSignal>();
        registry.register_signal::<TradePacketSignal>();
        registry.register_signal::<AggressorTradeSignal>();
        registry.register_signal::<MarketDataCountsSignal>();
        registry.register_signal::<NowSignal>();
        registry.register_signal::<ToNumberSignal>();
        registry.register_signal::<TimeToExpirySignal>();
        registry.register_signal::<ImpliedApySignal>();
        registry.register_signal::<TreeEnsembleSignal>();
        registry.register_signal::<TimeLagSignal>();
        registry.register_signal::<SignedPowerNotionalImpulseSignal>();
        registry.register_signal::<TradeImpactBpsImpulseSignal>();
        registry
    }

    pub fn register(&mut self, signal_type: impl Into<String>, constructor: SignalConstructor) {
        self.constructors
            .insert(signal_type.into(), Constructor::Single(constructor));
    }

    /// Register a factory that is created lazily for each graph and signal type.
    /// The factory is dropped after construction. Returned signals must retain
    /// any state they share at runtime.
    pub fn register_factory<F: SignalFactory + Default + 'static>(&mut self, signal_type: &str) {
        self.constructors.insert(
            signal_type.into(),
            Constructor::Factory(|| Box::<F>::default()),
        );
    }

    pub fn register_signal<C: Calculation>(&mut self) {
        let schema = C::schema();
        for port in Ports::<C>::PORTS {
            let PortType::Named(ty) = port.value else {
                continue;
            };
            assert!(!ty.name.trim().is_empty(), "empty value type");
            assert!(
                !matches!(
                    ty.name,
                    "number"
                        | "integer"
                        | "text"
                        | "Number"
                        | "Integer"
                        | "Text"
                        | "Signal"
                        | "Param"
                        | "Output"
                ),
                "reserved value type {:?}",
                ty.name
            );
            assert_eq!(
                *self.custom_types.entry(ty.name).or_insert(ty.id),
                ty.id,
                "different custom types share the name {:?}",
                ty.name
            );
        }
        self.constructors.insert(
            schema.name.to_string(),
            Constructor::Typed {
                name: C::NAME,
                build: author::build::<C>,
                schema,
            },
        );
    }

    /// Constructor arguments and port types for generated Python Signals.
    pub fn describe_signals(&self) -> impl serde::Serialize + '_ {
        #[derive(serde::Serialize)]
        struct Dump<'a> {
            signals: Vec<&'a author::SignalSchema>,
            custom_types: Vec<&'static str>,
        }
        let signals = self.constructors.values().filter_map(|c| match c {
            Constructor::Typed { schema, .. } => Some(schema),
            _ => None,
        }).collect();
        Dump { signals, custom_types: self.custom_types.keys().copied().collect() }
    }

    fn build<'a>(
        &self,
        config: &'a SignalConfig,
        factories: &mut BTreeMap<&'a str, Box<dyn SignalFactory>>,
    ) -> Result<adapter::Source, BuildError> {
        let signal_type = required_signal_type(config)?;
        let Some(constructor) = self.constructors.get(signal_type) else {
            return Err(BuildError::UnknownSignalType(signal_type.to_owned()));
        };
        match constructor {
            Constructor::Typed { name, build, schema } => {
                schema.check_keys(config)?;
                build(config).map(|d| adapter::Source::Typed(name, d))
            }
            Constructor::Single(build) => build(config).map(adapter::Source::signal),
            Constructor::Factory(create) => factories
                .entry(signal_type)
                .or_insert_with(create)
                .build(config)
                .map(adapter::Source::signal),
        }
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct SignalNotification {
    pub id: SignalId,
}

#[derive(Default)]
struct FeedMasks {
    book: Vec<Edge>,
    books: Vec<Edge>,
    trade: Vec<Edge>,
    scalar: Vec<Edge>,
    raw: [Vec<Edge>; 8],
}

static NEXT_GRAPH_ID: AtomicU64 = AtomicU64::new(1);

/// Output selection for one graph. Signal propagation always visits all
/// dependents, even when their notifications are not requested.
pub struct NotificationFilter {
    graph_id: u64,
    selected: Vec<u64>,
}

pub struct SignalGraph {
    engine: Engine,
    event_scopes: Option<event_scope::EventScopes>,
    id: u64,
    node_indices: SignalIndices,
    producers: Vec<usize>,
    output_names: Vec<Option<&'static str>>,
    subscriptions: Vec<author::Subscriptions>,
    pure: Vec<bool>,
    dependencies: Vec<Vec<usize>>,
    before: Vec<Edge>,
    clocks: BTreeMap<u64, Vec<Edge>>,
    now: Vec<Edge>,
    candles: BTreeMap<InstrumentId, Vec<Edge>>,
    own_resting_order_subscribers: BTreeMap<InstrumentId, own_orders::Subscribers>,
    staged_orders: std::collections::VecDeque<(InstrumentId, own_orders::Delivery)>,
    feed_subscriptions: BTreeMap<InstrumentId, FeedSubscriptions>,
    feed_masks: Vec<FeedMasks>,
    market_data_update_mask: u8,
}

fn unknown_reference<'a>(
    reference: &SignalId,
    nodes: impl Iterator<Item = &'a SignalId>,
    outputs: impl Iterator<Item = &'a SignalId>,
) -> String {
    // Lookup has already failed. Only use a known node's prefix for diagnostics.
    let Some(node) = nodes
        .filter(|id| {
            *id == reference
                || reference
                    .as_str()
                    .strip_prefix(id.as_str())
                    .is_some_and(|s| s.starts_with('.'))
        })
        .max_by_key(|id| id.as_str().len())
    else {
        return format!("unknown signal {reference}");
    };
    let prefix = format!("{node}.");
    let choices = outputs
        .filter(|id| *id == node || id.as_str().starts_with(&prefix))
        .map(SignalId::as_str)
        .collect::<Vec<_>>();
    format!(
        "unknown signal {reference}; valid outputs: {}",
        choices.join(", ")
    )
}

impl fmt::Debug for SignalGraph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignalGraph")
            .field("order", &self.engine.order)
            .field("feed_subscriptions", &self.feed_subscriptions)
            .finish_non_exhaustive()
    }
}

impl SignalGraph {
    pub fn from_configs(
        configs: &[SignalConfig],
        registry: &SignalRegistry,
    ) -> Result<Self, BuildError> {
        Self::build_graph::<true>(configs, registry)
    }

    fn build_graph<const GATE: bool>(
        configs: &[SignalConfig],
        registry: &SignalRegistry,
    ) -> Result<Self, BuildError> {
        let graph_id = NEXT_GRAPH_ID.fetch_add(1, Ordering::Relaxed);
        let mut factories = BTreeMap::new();
        let mut definitions = BTreeMap::new();
        for config in configs {
            let id = config
                .id
                .as_ref()
                .ok_or_else(|| BuildError::missing(config, "id"))?;
            if id.as_str().trim().is_empty() {
                return Err(BuildError::invalid(config, "id", "must not be blank"));
            }
            let definition = registry.build(config, &mut factories)?;
            if definitions.insert(id.clone(), definition).is_some() {
                return Err(BuildError::DuplicateSignal(id.clone()));
            }
        }

        let mut references = BTreeMap::new();
        let mut ports = BTreeMap::new();
        for (done, (id, definition)) in definitions.iter().enumerate() {
            let mut outputs = Vec::new();
            if let adapter::Source::Typed(_, definition) = definition
                && definition.outputs.len() > 1
            {
                for port in definition.outputs {
                    outputs.push(SignalId::from(format!("{id}.{}", port.key)));
                }
            } else {
                outputs.push(id.clone());
            }
            for reference in &outputs {
                if references.insert(reference.clone(), done).is_some() {
                    return Err(BuildError::DuplicateSignal(reference.clone()));
                }
            }
            ports.insert(id.clone(), outputs);
        }
        let (order, count) = order_callbacks(&mut definitions, &references)?;
        let node_indices = Self::build_signal_indices(&order);
        let outputs = order
            .iter()
            .flat_map(|id| ports.remove(id).unwrap())
            .collect::<Vec<_>>();
        let mut context = context::SignalContext::new(Self::build_signal_indices(&outputs));
        let mut sources = definitions;
        let mut definitions = BTreeMap::new();
        let mut value_types = Vec::with_capacity(outputs.len());
        let mut output_names = Vec::with_capacity(outputs.len());
        let mut producers = Vec::with_capacity(outputs.len());
        for (index, id) in order.iter().enumerate() {
            let definition = sources
                .remove(id)
                .unwrap()
                .resolve(id, &context, &value_types)?;
            for port in definition.outputs {
                output_names.push((definition.outputs.len() > 1).then_some(port.key));
                value_types.push(port.value);
                producers.push(index);
            }
            definitions.insert(id.clone(), definition);
        }
        let mut dependencies = Vec::with_capacity(order.len());
        let mut dependents = Vec::new();
        dependents.resize_with(outputs.len(), Readers::default);
        // Visiting readers in order keeps each word together. Repeated inputs set one bit.
        for id in &order {
            let definition = &definitions[id];
            let subs = &definition.subs;
            let mut slots = Vec::with_capacity(definition.inputs.len());
            let mut clock = None;
            definition.visit_inputs(&mut |key, dep, _| {
                let slot = context.signal_indices[dep];
                slots.push(slot);
                if GATE && subs.gate == Some(key) {
                    clock = Some(slot);
                }
            });
            if let Some(change) = subs.bit(Route::Change) {
                for &slot in &slots {
                    let wakes = &mut dependents[slot];
                    let masks = match clock {
                        Some(i) => wakes.gated.entry(i).or_default(),
                        None => &mut wakes.always,
                    };
                    add_bit(masks, change);
                }
            }
            dependencies.push(slots);
        }
        let data = data::Data::new(value_types);
        let mut startup = Vec::new();
        let mut before = Vec::new();
        let mut now = Vec::new();
        let mut clocks = BTreeMap::new();
        let mut candles = BTreeMap::new();
        let mut own_resting_order_subscribers = BTreeMap::new();
        let mut feeds: BTreeMap<InstrumentId, (FeedSubscriptions, FeedMasks)> = BTreeMap::new();
        let mut market_data_update_mask = 0;
        let mut next_slot = 0;
        let mut arena = data::Builder::new();
        let mut run = Vec::with_capacity(count);
        let mut cleanup = Vec::with_capacity(count);
        let mut cleanup_mask = vec![0; count.div_ceil(64)];
        #[cfg(feature = "profiling")]
        let mut profile = Vec::with_capacity(count);
        let mut subscriptions = Vec::with_capacity(order.len());
        let mut pure = Vec::with_capacity(order.len());
        for id in &order {
            let definition = definitions.remove(id).unwrap();
            let subs = definition.subs;
            let first = next_slot;
            next_slot += definition.outputs.len();
            let mut wiring = nodes::Wiring {
                arena: &mut arena,
                after: subs.bit(Route::AfterPacket),
                own_orders: &subs.own_orders,
                context: &mut context,
                offsets: &data.offsets,
                inputs: &definition.inputs,
                outputs: definition.outputs,
                first,
                readers: &dependents[first..next_slot],
            };
            let node = (definition.install)(&mut wiring, &subs);
            for instrument in subs.feeds() {
                feeds.entry(instrument.clone()).or_default();
            }
            let cleanup_fn = subs
                .declared
                .iter()
                .find(|c| c.0.contains(&Route::Cleanup));
            for &(i, callback) in &subs.callbacks {
                let target = Target {
                    handler: callback.1,
                    node,
                };
                assert_eq!(run.len(), i, "callbacks are numbered in installation order");
                run.push(target);
                cleanup.push(target);
                #[cfg(feature = "profiling")]
                profile.push((subscriptions.len(), callback.0[0]));
                for &route in callback.0.iter().filter(|&&r| subs.active(r)) {
                    match route {
                        Route::Startup => add_bit(&mut startup, i),
                        Route::Change => {
                            if let Some(c) = cleanup_fn {
                                cleanup_mask[i / 64] |= data::bit(i);
                                cleanup[i].handler = c.1;
                            }
                        }
                        Route::Now => add_bit(&mut now, i),
                        Route::BeforeEndOfPacket => add_bit(&mut before, i),
                        Route::Clock => add_bit(clocks.entry(subs.clock.unwrap()).or_default(), i),
                        Route::Candle => {
                            for instrument in &subs.candle {
                                add_bit(candles.entry(instrument.clone()).or_default(), i);
                            }
                        }
                        Route::OwnOrders => {
                            let (instruments, _) = subs.own_orders.as_ref().unwrap();
                            for instrument in instruments.iter() {
                                own_resting_order_subscribers
                                    .entry(instrument.clone())
                                    .or_insert_with(own_orders::Subscribers::default)
                                    .add(
                                        i,
                                        subs.book.contains(instrument),
                                        subs.bit(Route::Book).is_some(),
                                    );
                            }
                        }
                        Route::Book | Route::MultiBook => {
                            for instrument in &subs.book {
                                let (ids, masks) = feeds.get_mut(instrument).unwrap();
                                ids.subscribe_book_updates(id.clone());
                                if route == Route::Book {
                                    add_bit(&mut masks.book, i);
                                }
                                if route == Route::MultiBook || subs.bit(Route::MultiBook).is_none()
                                {
                                    add_bit(&mut masks.books, i);
                                }
                            }
                        }
                        Route::Trade => {
                            for instrument in &subs.trade {
                                let (ids, masks) = feeds.get_mut(instrument).unwrap();
                                ids.subscribe_trade_updates(id.clone());
                                add_bit(&mut masks.trade, i);
                            }
                        }
                        Route::Scalar => {
                            for instrument in &subs.scalar {
                                let (ids, masks) = feeds.get_mut(instrument).unwrap();
                                ids.subscribe_scalar_updates(id.clone());
                                add_bit(&mut masks.scalar, i);
                            }
                        }
                        Route::MarketData => {
                            let (instruments, filter) = subs.market_data.as_ref().unwrap();
                            market_data_update_mask |= filter.bits();
                            for instrument in instruments {
                                let (_, masks) = feeds.get_mut(instrument).unwrap();
                                for (kind, mask) in masks.raw.iter_mut().enumerate() {
                                    if filter.contains_kind_index(kind) {
                                        add_bit(mask, i);
                                    }
                                }
                            }
                        }
                        Route::AfterPacket | Route::ClockReset | Route::Cleanup => {}
                    }
                }
            }
            subscriptions.push(subs);
            pure.push(definition.pure);
        }
        let mut feed_masks = Vec::with_capacity(feeds.len());
        let feed_subscriptions = feeds
            .into_iter()
            .map(|(instrument, (mut ids, masks))| {
                ids.set_graph_slot(graph_id, feed_masks.len().try_into().unwrap());
                feed_masks.push(masks);
                (instrument, ids)
            })
            .collect();
        let nodes = nodes::Nodes {
            arena: arena.finish(),
            run,
            cleanup,
            cleanup_mask,
            #[cfg(feature = "profiling")]
            profile,
        };
        let mut engine = Engine::new(nodes, data, context, order, outputs);
        engine.start(&startup);
        Ok(Self {
            id: graph_id,
            event_scopes: None,
            engine,
            output_names,
            subscriptions,
            pure,
            dependencies,
            before,
            clocks,
            now,
            candles,
            own_resting_order_subscribers,
            staged_orders: Default::default(),
            feed_subscriptions,
            feed_masks,
            market_data_update_mask,
            node_indices,
            producers,
        })
    }

    #[cfg(feature = "profiling")]
    pub fn set_profiling_enabled(&mut self, enabled: bool) {
        self.engine.profile.set_enabled(enabled);
    }

    #[cfg(feature = "profiling")]
    pub fn profile(&self) -> &SignalGraphProfile {
        &self.engine.profile
    }

    #[cfg(feature = "profiling")]
    pub fn reset_profile(&mut self) {
        let enabled = self.engine.profile.enabled();
        self.engine.profile = SignalGraphProfile::default();
        self.engine.profile.set_enabled(enabled);
    }

    /// The node and, for a multiple-output node, the name of the selected output.
    pub fn output_source(&self, slot: usize) -> (&SignalId, Option<&'static str>) {
        let node = self.producers[slot];
        (&self.engine.order[node], self.output_names[slot])
    }

    pub fn require_signal(&self, id: &SignalId, field: &str) -> Result<usize, BuildError> {
        self.signal_index(id)
            .ok_or_else(|| BuildError::InvalidField {
                signal: Some(id.clone()),
                field: field.into(),
                message: unknown_reference(
                    id,
                    self.engine.order.iter(),
                    self.engine.outputs.iter(),
                ),
            })
    }

    pub fn require_column(&self, id: &SignalId, field: &str) -> Result<usize, BuildError> {
        let index = self.require_signal(id, field)?;
        if let PortType::Named(ty) = self.engine.data.types[index] {
            return Err(BuildError::InvalidField {
                signal: Some(id.clone()),
                field: field.into(),
                message: format!("{} has no column representation", ty.name),
            });
        }
        Ok(index)
    }

    pub fn require_number(&self, id: &SignalId, field: &str) -> Result<usize, BuildError> {
        let index = self.require_column(id, field)?;
        let ty = self.engine.data.types[index];
        if !matches!(ty, PortType::Number | PortType::Integer) {
            return Err(BuildError::InvalidField {
                signal: Some(id.clone()),
                field: field.into(),
                message: format!("needs number, but {id} outputs {}", ty.name()),
            });
        }
        Ok(index)
    }

    pub fn signal_value_type_by_index(&self, index: usize) -> Option<ValueType> {
        match self.engine.data.types.get(index)? {
            PortType::Number => Some(ValueType::Number),
            PortType::Integer => Some(ValueType::Integer),
            PortType::Text => Some(ValueType::Text),
            PortType::Named(_) => None,
        }
    }

    /// Returns `None` for an invalid value, an unknown ID, or a custom type, which has no column.
    pub fn signal(&self, id: &SignalId) -> Option<ValueRef<'_>> {
        self.signal_by_index(self.signal_index(id)?)
    }

    pub fn signal_index(&self, id: &SignalId) -> Option<usize> {
        self.engine.context.signal_index(id)
    }

    /// Reads a column resolved with [`Self::require_column`], or `None` while invalid.
    ///
    /// # Panics
    ///
    /// Panics if the index is out of bounds.
    pub fn signal_by_index(&self, index: usize) -> Option<ValueRef<'_>> {
        self.engine.data.column(index)
    }

    pub fn signal_value(&self, id: &SignalId) -> Option<SignalValue> {
        self.signal(id).map(SignalValue::from)
    }

    pub fn is_valid(&self, id: &SignalId) -> bool {
        self.signal_index(id)
            .is_some_and(|i| self.engine.data.is_valid(i))
    }

    pub fn notification_filter<'a>(
        &self,
        ids: impl Iterator<Item = &'a SignalId>,
    ) -> NotificationFilter {
        let mut selected = vec![0; self.engine.outputs.len().div_ceil(64)];
        for id in ids {
            if let Some(index) = self.signal_index(id) {
                selected[index / 64] |= data::bit(index);
            }
        }
        NotificationFilter {
            graph_id: self.id,
            selected,
        }
    }

    /// Swap a precomputed selection in for a packet, then restore it before
    /// processing the packet tail. None emits every notification.
    pub fn swap_notification_filter(&mut self, filter: &mut Option<NotificationFilter>) {
        assert!(filter.as_ref().is_none_or(|f| f.graph_id == self.id));
        std::mem::swap(&mut self.engine.notification_filter, filter);
    }

    pub fn topological_order(&self) -> &[SignalId] {
        &self.engine.outputs
    }

    pub fn feed_subscriptions(&self, instrument: &InstrumentId) -> FeedSubscriptions {
        self.feed_subscriptions
            .get(instrument)
            .cloned()
            .unwrap_or_default()
    }

    /// All instruments subscribed to book, trade, or raw market data updates by at least one
    /// signal in the graph, in sorted instrument ID order.
    pub fn subscribed_instruments(&self) -> Vec<InstrumentId> {
        self.feed_subscriptions.keys().cloned().collect()
    }

    /// Instruments read by this output and its transitive inputs.
    pub fn required_instruments_for(&self, id: &SignalId) -> BTreeSet<InstrumentId> {
        let mut instruments = BTreeSet::new();
        self.visit_upstream(id, |index| {
            instruments.extend(self.subscriptions[index].feeds().cloned());
        });
        instruments
    }

    pub fn upstream_nodes(&self, id: &SignalId) -> BTreeSet<SignalId> {
        let mut nodes = BTreeSet::new();
        self.visit_upstream(id, |index| {
            nodes.insert(self.engine.order[index].clone());
        });
        nodes
    }

    fn visit_upstream(&self, id: &SignalId, mut visit: impl FnMut(usize)) {
        let Some(slot) = self.signal_index(id) else {
            return;
        };
        let root = self.producers[slot];
        let mut visited = vec![false; self.engine.order.len()];
        let mut stack = vec![root];
        visited[root] = true;
        while let Some(index) = stack.pop() {
            visit(index);
            for &slot in &self.dependencies[index] {
                let input = self.producers[slot];
                if !visited[input] {
                    visited[input] = true;
                    stack.push(input);
                }
            }
        }
    }

    pub fn apply_feed_subscriptions(&self, feed: &mut Feed) {
        let subscriptions = self.feed_subscriptions(feed.instrument());
        *feed.subscriptions_mut() = subscriptions;
    }

    pub fn on_book_update(&mut self, event: &FeedBookUpdate) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.on_book_update_into(event, &mut notifications);
        notifications
    }

    pub fn on_book_update_into(
        &mut self,
        event: &FeedBookUpdate,
        notifications: &mut Vec<SignalNotification>,
    ) {
        #[cfg(feature = "profiling")]
        let start = self.engine.profile.enabled().then(Instant::now);
        self.engine.context.prepare_book_update(event.feed);
        self.book_event(event, notifications);
        self.record_book_delivery(event.feed.instrument(), own_orders::Delivery::AfterSingle);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.engine.profile.record_book_update(start.elapsed());
        }
    }

    pub fn on_multi_level_book_update(
        &mut self,
        event: &FeedMultiLevelBookUpdate,
    ) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.on_multi_level_book_update_into(event, &mut notifications);
        notifications
    }

    pub fn on_multi_level_book_update_into(
        &mut self,
        event: &FeedMultiLevelBookUpdate,
        notifications: &mut Vec<SignalNotification>,
    ) {
        #[cfg(feature = "profiling")]
        let start = self.engine.profile.enabled().then(Instant::now);
        self.engine.context.prepare_book_update(event.feed);
        self.multi_book_event(event, notifications);
        self.record_book_delivery(event.feed.instrument(), own_orders::Delivery::AfterMulti);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.engine.profile.record_book_update(start.elapsed());
        }
    }

    pub fn on_trade_update(&mut self, event: &FeedTradeUpdate) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.on_trade_update_into(event, &mut notifications);
        notifications
    }

    pub fn on_trade_update_into(
        &mut self,
        event: &FeedTradeUpdate,
        notifications: &mut Vec<SignalNotification>,
    ) {
        #[cfg(feature = "profiling")]
        let start = self.engine.profile.enabled().then(Instant::now);
        // Some feeds apply the trade to the book before the synthetic book callback.
        self.engine.context.clear_book_pricing();
        self.trade_event(event, notifications);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.engine.profile.record_trade_update(start.elapsed());
        }
    }

    pub fn has_market_data_update_subscribers(&self, instrument: &InstrumentId) -> bool {
        self.feed_subscriptions
            .get(instrument)
            .and_then(|s| s.graph_slot(self.id))
            .is_some_and(|slot| {
                self.feed_masks[slot]
                    .raw
                    .iter()
                    .any(|mask| !mask.is_empty())
            })
    }

    pub fn has_market_data_update_subscribers_for(&self, event: &MarketDataUpdate) -> bool {
        self.raw_slot(None, event).is_some()
    }

    fn raw_slot(&self, feed: Option<&Feed>, event: &MarketDataUpdate) -> Option<(usize, usize)> {
        let kind = MarketDataUpdateFilter::payload_kind_index(&event.payload);
        if self.market_data_update_mask & (1 << kind) == 0 {
            return None;
        }
        let slot = feed
            .and_then(|f| f.subscriptions().graph_slot(self.id))
            .or_else(|| {
                self.feed_subscriptions
                    .get(&event.header.instrument)?
                    .graph_slot(self.id)
            });
        let slot = slot?;
        (!self.feed_masks[slot].raw[kind].is_empty()).then_some((slot, kind))
    }

    pub fn on_market_data_update(&mut self, event: &MarketDataUpdate) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.on_market_data_update_into(event, &mut notifications);
        notifications
    }

    pub fn on_scalar_update(&mut self, event: &FeedScalarUpdate) -> Vec<SignalNotification> {
        #[cfg(feature = "profiling")]
        let start = self.engine.profile.enabled().then(Instant::now);
        let mut notifications = Vec::new();
        self.scalar_event(event, &mut notifications);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.engine.profile.record_scalar_update(start.elapsed());
        }
        notifications
    }

    pub fn on_market_data_update_into(
        &mut self,
        event: &MarketDataUpdate,
        notifications: &mut Vec<SignalNotification>,
    ) {
        self.on_market_data_update_for_feed_into(None, event, notifications);
    }

    pub fn on_market_data_update_for_feed_into(
        &mut self,
        feed: Option<&Feed>,
        event: &MarketDataUpdate,
        notifications: &mut Vec<SignalNotification>,
    ) {
        let Some((slot, kind)) = self.raw_slot(feed, event) else {
            return;
        };
        let mask = &self.feed_masks[slot].raw[kind];
        #[cfg(feature = "profiling")]
        let start = self.engine.profile.enabled().then(Instant::now);
        self.engine.event(Event::Raw(event), mask, notifications);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.engine
                .profile
                .record_market_data_update(start.elapsed());
        }
    }

    pub fn on_after_packet(&mut self) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.on_after_packet_into(&mut notifications);
        notifications
    }

    pub fn on_after_packet_into(&mut self, notifications: &mut Vec<SignalNotification>) {
        self.finish_packet(false, notifications);
    }

    fn finish_packet(&mut self, candle: bool, notifications: &mut Vec<SignalNotification>) {
        debug_assert!(
            self.engine
                .packet_plan
                .as_ref()
                .is_none_or(|plan| !plan.batching)
        );
        if self.engine.tail_is_empty() {
            #[cfg(feature = "profiling")]
            if self.engine.profile.enabled() {
                self.engine.profile.end_packet();
            }
            return;
        }
        #[cfg(feature = "profiling")]
        let start = self.engine.profile.enabled().then(Instant::now);
        self.engine
            .finish(candle, self.event_scopes.as_ref(), notifications);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.engine.profile.record_after_packet(start.elapsed());
            self.engine.profile.end_packet();
        }
    }

    pub fn on_before_end_of_packet(&mut self) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.on_before_end_of_packet_into(&mut notifications, |_| None);
        notifications
    }

    pub fn on_before_end_of_packet_into<'f>(
        &mut self,
        notifications: &mut Vec<SignalNotification>,
        feed: impl Fn(&InstrumentId) -> Option<&'f Feed>,
    ) {
        debug_assert!(
            self.engine
                .packet_plan
                .as_ref()
                .is_none_or(|plan| !plan.batching)
        );
        while let Some((instrument, delivery)) = self.staged_orders.pop_front() {
            self.orders_event(&instrument, feed(&instrument), delivery, notifications);
        }
        self.before_event(notifications);
    }

    pub fn now_ns(&self) -> u64 {
        self.engine.context.now_ns()
    }

    /// Advances `now_ns` to the timestamp of the event about to be applied.
    /// Callers set it before the event's callbacks and leave it alone through
    /// the event's tail, so every callback for one packet sees one value.
    pub fn set_now_ns(&mut self, now_ns: u64) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.set_now_ns_into(now_ns, &mut notifications);
        notifications
    }

    pub fn set_now_ns_into(&mut self, now_ns: u64, notifications: &mut Vec<SignalNotification>) {
        let advances = match &mut self.event_scopes {
            Some(scopes) => scopes.advance(now_ns),
            None => now_ns != self.engine.context.now_ns(),
        };
        if !advances {
            return;
        }
        self.engine.context.set_now_ns(now_ns);
        if self.now.is_empty() {
            return;
        }
        self.now_event(notifications);
    }

    /// The instruments some signal reads our own resting orders on. A live
    /// strategy hands the graph its orders on each of them.
    pub fn own_resting_order_instruments(&self) -> Vec<InstrumentId> {
        self.own_resting_order_subscribers.keys().cloned().collect()
    }

    /// Updates this strategy's orders the venue's book shows on `instrument`
    /// in the signal context without notifying subscribers. Used right before
    /// applying a market data packet that updates `instrument`'s book so book
    /// signals recompute once against the new book instead of propagating
    /// against the stale book and then a second time on the packet.
    ///
    /// Notify readers not reached by a book update once the packet has applied
    /// all its book changes, before running packet-final handlers.
    pub fn set_own_resting_orders_without_notify(
        &mut self,
        instrument: &InstrumentId,
        orders: OwnRestingOrders,
    ) -> bool {
        if !self
            .engine
            .context
            .set_own_resting_orders(instrument, orders)
        {
            return false;
        }
        if let Some((_, delivery)) = self
            .staged_orders
            .iter_mut()
            .find(|(id, _)| id == instrument)
        {
            *delivery = own_orders::Delivery::All;
        } else {
            self.staged_orders
                .push_back((instrument.clone(), own_orders::Delivery::All));
        }
        true
    }

    fn record_book_delivery(&mut self, instrument: &InstrumentId, event: own_orders::Delivery) {
        if let Some((_, delivery)) = self
            .staged_orders
            .iter_mut()
            .find(|(id, _)| id == instrument)
        {
            *delivery = (*delivery).max(event);
        }
    }

    /// Sets this strategy's orders the venue's book shows on `instrument`,
    /// and when they changed, calls the signals that read them. Only a live
    /// strategy calls this: the books signal sampling and simulation replay
    /// were recorded without its orders, so there is nothing to take off.
    /// `feed` is `instrument`'s, if it has one yet: a depth price walks it.
    pub fn set_own_resting_orders(
        &mut self,
        instrument: &InstrumentId,
        orders: OwnRestingOrders,
        feed: Option<&Feed>,
    ) -> Vec<SignalNotification> {
        if !self
            .engine
            .context
            .set_own_resting_orders(instrument, orders)
        {
            return Vec::new();
        }
        self.staged_orders.retain(|(id, _)| id != instrument);
        let mut notifications = Vec::new();
        self.orders_event(
            instrument,
            feed,
            own_orders::Delivery::All,
            &mut notifications,
        );
        notifications
    }

    pub fn book_reads(&self) -> impl Iterator<Item = (&SignalId, &[InstrumentId], BookReach)> {
        self.engine.order.iter().enumerate().filter_map(|(i, id)| {
            let subs = &self.subscriptions[i];
            (!subs.book.is_empty()).then_some((id, subs.book.as_slice(), subs.book_reach))
        })
    }

    pub fn clock_intervals_ns(&self) -> impl Iterator<Item = u64> + '_ {
        self.subscriptions.iter().filter_map(|s| s.clock)
    }

    /// A time-clock tick at `now_ns` on which the clocks with
    /// `intervals_ns` fire. Only the subscribers to one of those intervals
    /// get `on_time_clock`; the rest are not called.
    pub fn on_time_clock(&mut self, now_ns: u64, intervals_ns: &[u64]) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        #[cfg(feature = "profiling")]
        if self.engine.profile.enabled() {
            self.engine.profile.begin_time_clock();
        }
        self.set_now_ns_into(now_ns, &mut notifications);
        self.clock_event(intervals_ns, &mut notifications);
        notifications
    }

    fn build_signal_indices(order: &[SignalId]) -> SignalIndices {
        order
            .iter()
            .enumerate()
            .map(|(index, id)| (id.clone(), index))
            .collect()
    }

}

#[derive(Clone, Debug, PartialEq)]
pub enum BuildError {
    MissingField {
        signal: Option<SignalId>,
        field: String,
    },
    InvalidField {
        signal: Option<SignalId>,
        field: String,
        message: String,
    },
    UnknownSignalType(String),
    DuplicateSignal(SignalId),
    DependencyCycle(Vec<SignalId>),
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingField { signal, field } => {
                write!(f, "{} missing field {field}", display_signal(signal))
            }
            Self::InvalidField {
                signal,
                field,
                message,
            } => {
                write!(
                    f,
                    "{} invalid field {field}: {message}",
                    display_signal(signal)
                )
            }
            Self::UnknownSignalType(signal_type) => {
                write!(f, "unknown signal type {signal_type}")
            }
            Self::DuplicateSignal(id) => write!(f, "duplicate signal {id}"),
            Self::DependencyCycle(cycle) => {
                let cycle = cycle
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" -> ");
                write!(f, "signal dependency cycle detected: {cycle}")
            }
        }
    }
}

impl std::error::Error for BuildError {}

impl BuildError {
    pub fn missing(config: &SignalConfig, field: &str) -> Self {
        Self::MissingField {
            signal: config.id.clone(),
            field: field.into(),
        }
    }

    pub fn invalid(config: &SignalConfig, field: &str, message: impl Into<String>) -> Self {
        Self::InvalidField {
            signal: config.id.clone(),
            field: field.into(),
            message: message.into(),
        }
    }
}

pub trait MutableSignalState {
    fn value_mut(&mut self) -> &mut SignalValue;
    fn valid_mut(&mut self) -> &mut bool;

    fn set_number_and_validity(&mut self, next: Option<f64>) -> SignalUpdate {
        self.set_value_and_validity(next.map(SignalValue::Number))
    }

    fn set_value_and_validity(&mut self, next: Option<SignalValue>) -> SignalUpdate {
        let new_validity = next.is_some();
        let stored = self.value_mut();
        // On invalidation a retained NaN still compares unequal to itself.
        let value_dirty = *stored != *next.as_ref().unwrap_or(stored);
        if let Some(value) = next {
            *stored = value;
        }
        let old_validity = std::mem::replace(self.valid_mut(), new_validity);
        SignalUpdate {
            value_dirty,
            validity_changed: old_validity != new_validity,
        }
    }
}

pub fn required_id(config: &SignalConfig) -> Result<SignalId, BuildError> {
    config.id.clone().ok_or_else(|| BuildError::MissingField {
        signal: None,
        field: "id".to_owned(),
    })
}

fn required_signal_type(config: &SignalConfig) -> Result<&str, BuildError> {
    config
        .signal_type
        .as_deref()
        .ok_or_else(|| BuildError::MissingField {
            signal: config.id.clone(),
            field: "type".to_owned(),
        })
}

pub fn required_string_param(config: &SignalConfig, field: &str) -> Result<String, BuildError> {
    match config.params.get(field) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: field.to_owned(),
            message: "must be a string".to_owned(),
        }),
        None => Err(BuildError::MissingField {
            signal: config.id.clone(),
            field: field.to_owned(),
        }),
    }
}

pub fn required_f64_param(config: &SignalConfig, field: &str) -> Result<f64, BuildError> {
    match config.params.get(field).and_then(Value::as_f64) {
        Some(value) => Ok(value),
        None if config.params.contains_key(field) => Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: field.to_owned(),
            message: "must be a number".to_owned(),
        }),
        None => Err(BuildError::MissingField {
            signal: config.id.clone(),
            field: field.to_owned(),
        }),
    }
}

pub fn optional_f64_param(config: &SignalConfig, field: &str) -> Result<Option<f64>, BuildError> {
    match config.params.get(field).and_then(Value::as_f64) {
        Some(value) => Ok(Some(value)),
        None if config.params.contains_key(field) => Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: field.to_owned(),
            message: "must be a number".to_owned(),
        }),
        None => Ok(None),
    }
}

pub fn optional_bool_param(
    config: &SignalConfig,
    field: &str,
    default: bool,
) -> Result<bool, BuildError> {
    match config.params.get(field).and_then(Value::as_bool) {
        Some(value) => Ok(value),
        None if config.params.contains_key(field) => Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: field.to_owned(),
            message: "must be a boolean".to_owned(),
        }),
        None => Ok(default),
    }
}

pub fn optional_usize_param(
    config: &SignalConfig,
    field: &str,
    default: usize,
) -> Result<usize, BuildError> {
    match config.params.get(field).and_then(Value::as_u64) {
        Some(value) => usize::try_from(value).map_err(|_| BuildError::InvalidField {
            signal: config.id.clone(),
            field: field.to_owned(),
            message: "must fit in usize".to_owned(),
        }),
        None if config.params.contains_key(field) => Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: field.to_owned(),
            message: "must be a non-negative integer".to_owned(),
        }),
        None => Ok(default),
    }
}

pub fn required_usize_param(config: &SignalConfig, field: &str) -> Result<usize, BuildError> {
    match config.params.get(field).and_then(Value::as_u64) {
        Some(value) => usize::try_from(value).map_err(|_| BuildError::InvalidField {
            signal: config.id.clone(),
            field: field.to_owned(),
            message: "must fit in usize".to_owned(),
        }),
        None if config.params.contains_key(field) => Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: field.to_owned(),
            message: "must be a non-negative integer".to_owned(),
        }),
        None => Err(BuildError::MissingField {
            signal: config.id.clone(),
            field: field.to_owned(),
        }),
    }
}

pub fn required_f64_array_param(
    config: &SignalConfig,
    field: &str,
) -> Result<Vec<f64>, BuildError> {
    let Some(Value::Array(values)) = config.params.get(field) else {
        return if config.params.contains_key(field) {
            Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: field.to_owned(),
                message: "must be an array".to_owned(),
            })
        } else {
            Err(BuildError::MissingField {
                signal: config.id.clone(),
                field: field.to_owned(),
            })
        };
    };

    values
        .iter()
        .map(|value| {
            value.as_f64().ok_or_else(|| BuildError::InvalidField {
                signal: config.id.clone(),
                field: field.to_owned(),
                message: "array values must be numbers".to_owned(),
            })
        })
        .collect()
}

pub fn required_signal_id_array_param(
    config: &SignalConfig,
    field: &str,
) -> Result<Vec<SignalId>, BuildError> {
    let Some(Value::Array(values)) = config.params.get(field) else {
        return if config.params.contains_key(field) {
            Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: field.to_owned(),
                message: "must be an array".to_owned(),
            })
        } else {
            Err(BuildError::MissingField {
                signal: config.id.clone(),
                field: field.to_owned(),
            })
        };
    };

    values
        .iter()
        .map(|value| match value {
            Value::String(value) => Ok(SignalId::from(value.as_str())),
            _ => Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: field.to_owned(),
                message: "array values must be signal id strings".to_owned(),
            }),
        })
        .collect()
}

pub fn required_signal_id_param(
    config: &SignalConfig,
    field: &str,
) -> Result<SignalId, BuildError> {
    match config.params.get(field) {
        Some(Value::String(value)) => Ok(SignalId::from(value.as_str())),
        Some(_) => Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: field.to_owned(),
            message: "must be a signal id string".to_owned(),
        }),
        None => Err(BuildError::MissingField {
            signal: config.id.clone(),
            field: field.to_owned(),
        }),
    }
}

pub fn optional_signal_id_param(
    config: &SignalConfig,
    field: &str,
) -> Result<Option<SignalId>, BuildError> {
    match config.params.get(field) {
        Some(Value::String(value)) => Ok(Some(SignalId::from(value.as_str()))),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(BuildError::InvalidField {
            signal: config.id.clone(),
            field: field.to_owned(),
            message: "must be a signal id string or null".to_owned(),
        }),
    }
}

fn order_callbacks(
    definitions: &mut BTreeMap<SignalId, adapter::Source>,
    references: &BTreeMap<SignalId, usize>,
) -> Result<(Vec<SignalId>, usize), BuildError> {
    // Done markers come first, in signal ID order, then ready markers, then methods.
    let ids: Vec<_> = definitions.keys().cloned().collect();
    let n = ids.len();
    let base = 2 * n;
    let mut parents = vec![Vec::new(); base];
    let mut methods = Vec::new();
    for (done, id) in ids.iter().enumerate() {
        let definition = definitions.get_mut(id).unwrap();
        let ready = n + done;
        let mut error = None;
        definition.visit_inputs(&mut |field, dep| {
            if let Some(&source) = references.get(dep) {
                parents[ready].push(source);
            } else if error.is_none() {
                error = Some(BuildError::InvalidField {
                    signal: Some(id.clone()),
                    field: field.into(),
                    message: unknown_reference(dep, ids.iter(), references.keys()),
                });
            }
        });
        if let Some(error) = error {
            return Err(error);
        }
        let subs = definition.subscriptions();
        if subs.clock == Some(0) {
            return Err(BuildError::InvalidField {
                signal: Some(id.clone()),
                field: "clock".into(),
                message: "interval must be positive".into(),
            });
        }
        let start = parents.len();
        for &callback in subs.declared.iter() {
            if callback.0.iter().any(|&r| subs.active(r)) {
                methods.push((id, callback));
                parents.push(vec![ready]);
            }
        }
        let callbacks = start..parents.len();
        if callbacks.is_empty() {
            parents[done].push(ready);
            continue;
        }
        parents[done].extend(callbacks.clone());
        let routes = |i: usize| methods[i - base].1.0;
        let find = |route| callbacks.clone().find(|&i| routes(i).contains(&route));
        use Route::*;
        if let Some(change) = find(Change) {
            if let Some(startup) = find(Startup).filter(|&i| i != change) {
                parents[change].push(startup);
            }
            let event =
                |r: &Route| !matches!(r, Startup | Change | Cleanup | AfterPacket | ClockReset);
            for i in callbacks {
                if i != change && routes(i).iter().any(event) {
                    parents[i].push(change);
                }
            }
        }
    }
    let sorted = topological_order(&parents).map_err(|cycle| {
        if cycle[0] < n {
            let path = cycle.into_iter().filter(|&i| i < n).map(|i| ids[i].clone());
            return BuildError::DependencyCycle(path.collect());
        }
        let id = methods[cycle[0] - base].0;
        let kinds = cycle
            .iter()
            .map(|&i| format!("{:?}", methods[i - base].1.0))
            .collect::<Vec<_>>();
        BuildError::InvalidField {
            signal: Some(id.clone()),
            field: "callbacks".into(),
            message: format!(
                "{} callback cycle: {}",
                match &definitions[id] {
                    adapter::Source::Typed(name, _) => name,
                    adapter::Source::Signal(..) => id.as_str(),
                },
                kinds.join(" -> ")
            ),
        }
    })?;
    let mut order = Vec::with_capacity(n);
    let mut count = 0;
    for i in sorted {
        if i < n {
            order.push(ids[i].clone());
        } else if i >= base {
            let (id, callback) = methods[i - base];
            let subs = definitions.get_mut(id).unwrap().subscriptions();
            subs.callbacks.push((count, callback));
            count += 1;
        }
    }
    assert!(u32::try_from(count).is_ok(), "too many signal callbacks");
    Ok((order, count))
}

fn topological_order(parents: &[Vec<usize>]) -> Result<Vec<usize>, Vec<usize>> {
    let mut visited = vec![false; parents.len()];
    let mut active = vec![false; parents.len()];
    let mut order = Vec::with_capacity(parents.len());
    let mut stack = Vec::new();
    for root in 0..parents.len() {
        if visited[root] {
            continue;
        }
        stack.push((root, parents[root].iter()));
        while let Some((v, edges)) = stack.last_mut() {
            active[*v] = true;
            match edges.next() {
                Some(&p) if active[p] => {
                    let mut cycle: Vec<_> = stack
                        .iter()
                        .map(|&(i, _)| i)
                        .skip_while(|&i| i != p)
                        .collect();
                    cycle.push(p);
                    return Err(cycle);
                }
                Some(&p) if !visited[p] => stack.push((p, parents[p].iter())),
                Some(_) => {}
                None => {
                    active[*v] = false;
                    visited[*v] = true;
                    order.push(*v);
                    stack.pop();
                }
            }
        }
    }
    Ok(order)
}

fn display_signal(signal: &Option<SignalId>) -> String {
    signal
        .as_ref()
        .map(|id| format!("signal {id}"))
        .unwrap_or_else(|| "signal".to_owned())
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use monte_core::Side;
    use monte_feed::{BookUpdate, Feed, FeedBookLevel, FeedBookUpdate};

    // Each trade makes the clock valid again with the same value of one.
    pub(crate) fn validity_clock_inputs() -> Vec<SignalConfig> {
        vec![
            signal_config(
                "Midpoint:a",
                "Midpoint",
                vec![("instrument", Value::String("EX.B".to_owned()))],
            ),
            signal_config(
                "trade", "Trade", vec![("instrument", "EX.A".into())],
            ),
            signal_config(
                "Constant:one",
                "Constant",
                vec![("value", Value::from(1.0))],
            ),
            signal_config("Invalid:off", "Invalid", vec![]),
            signal_config(
                "Cond:clock",
                "Cond",
                vec![
                    (
                        "condition",
                        Value::String("trade.quantity".to_owned()),
                    ),
                    ("signal_if_true", Value::String("Constant:one".to_owned())),
                    ("signal_if_false", Value::String("Invalid:off".to_owned())),
                ],
            ),
            signal_config(
                "Constant:length",
                "Constant",
                vec![("value", Value::from(3.0))],
            ),
        ]
    }

    pub(crate) fn signal_config(
        id: &str,
        signal_type: &str,
        params: Vec<(&str, Value)>,
    ) -> SignalConfig {
        SignalConfig {
            id: Some(SignalId::from(id)),
            signal_type: Some(signal_type.to_owned()),
            params: params
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value))
                .collect(),
        }
    }

    pub(crate) fn apply_book(
        runtime: &mut SignalGraph,
        instrument: &str,
        bid: f64,
        ask: f64,
    ) -> Vec<SignalNotification> {
        apply_book_from_levels(runtime, instrument, vec![(bid, 1.0)], vec![(ask, 1.0)])
    }

    pub(crate) fn apply_book_from_levels(
        runtime: &mut SignalGraph,
        instrument: &str,
        bids: Vec<(f64, f64)>,
        asks: Vec<(f64, f64)>,
    ) -> Vec<SignalNotification> {
        let mut feed = Feed::from_levels(
            instrument,
            bids.into_iter()
                .map(|(price, quantity)| FeedBookLevel::aggregate(price, quantity))
                .collect::<Vec<_>>(),
            asks.into_iter()
                .map(|(price, quantity)| FeedBookLevel::aggregate(price, quantity))
                .collect::<Vec<_>>(),
        );
        runtime.apply_feed_subscriptions(&mut feed);
        runtime.on_book_update(&FeedBookUpdate::new(
            &feed,
            BookUpdate::new(1, Side::Buy, 0.0, 0.0, 0.0),
        ))
    }

    pub(crate) fn assert_notification(notifications: &[SignalNotification], id: &str) {
        assert!(
            notifications.iter().any(|n| n.id.as_str() == id),
            "missing notification {id}; got {notifications:?}"
        );
    }

    pub(crate) fn assert_signal_number_close(runtime: &SignalGraph, id: &str, expected: f64) {
        let actual = match runtime.signal_value(&SignalId::from(id)) {
            Some(SignalValue::Number(value)) => value,
            value => panic!("expected numeric signal value for {id}, got {value:?}"),
        };
        assert!(
            (actual - expected).abs() < 1e-12,
            "expected {id} to be {expected}, got {actual}"
        );
    }
}

#[cfg(test)]
mod clock_gates;
#[cfg(test)]
mod tests;
