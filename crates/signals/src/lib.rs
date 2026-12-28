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

extern crate self as monte_signals;

use run::{Bind, Edge, Phase, Wakes};
use monte_config::SignalConfig;
use monte_core::{Candle, InstrumentId, SignalId};
use monte_feed::{
    Feed, FeedBookUpdate, FeedMultiLevelBookUpdate, FeedScalarUpdate, FeedSubscriptions,
    FeedTradeUpdate, MarketDataUpdate,
};
use pending::PendingSignals;
use rustc_hash::FxHashMap;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "profiling")]
use std::time::Instant;

mod book_pricing;
mod candles;
mod context;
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
///     fn read(&mut self, io: BadIo<'_>) { io.out.set_or_invalidate(io.input.get()); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct BadIo<'a> { input: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(change)]
///     fn read(&mut self, io: BadIo<'_>) { io.out.set_or_invalidate(io.input.get()); }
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
/// fn publish(c: &counter::Counter, io: counter::CounterIo<'_>) { io.out.set(c.count as f64); }
/// # fn main() {}
/// ```
/// ```compile_fail
/// use monte_signals::author::ValueKind;
/// ```
/// ```compile_fail,E0382
/// use monte_signals::prelude::*;
/// fn reset(out: Output<'_, f64>) {
///     out.set(0.0);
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
pub mod prelude {
    pub use crate::author::{BookPricing, Input, Inputs, Now, Output, OwnOrders, PortValue, SignalConfig, Value};
    pub use crate::{BookReach, BuildError, MarketDataUpdateFilter, SignalRegistry, SignalValue};
    pub use monte_core::{Candle, InstrumentId};
    pub use monte_feed::{FeedBookUpdate, FeedMultiLevelBookUpdate, FeedScalarUpdate, FeedTradeUpdate, MarketDataUpdate};
    pub use monte_signals_macros::{Choice, Io, Params, signal};
}

use author::{Io, PortType, Ports};
mod run;
mod nodes;
mod event_scope;
mod own_orders;
mod packet;
pub use packet::PacketFormula;
mod pending;
mod profile;
mod signals;

use context::SignalIndices;
pub use context::{Dependency, SignalContext, SignalSnapshot, SignalUpdate, SignalValue, ValueType};
pub use own_orders::{AdjustedLevel, OwnLevel, OwnRestingOrders};
use profile::SignalEventKind;
#[cfg(feature = "profiling")]
pub use profile::{SignalEventPhaseProfile, SignalGraphProfile, SignalProfile, TimedCounter};
#[cfg(feature = "profiling")]
pub use profile::{
    format_profile_duration, format_profile_ns, profile_start, record_profile_counter,
    write_indented_profile_counter_line, write_profile_counter_line,
};
use signals::{
    AggressorTradeFactory, BollingerBandFactory, PassiveOfiFactory, TradePacketFactory,
    build_accumulator_signal, build_aggregate_signal, build_blockchain_attr_signal,
    build_book_field_signal, build_candle_field_signal, build_cond_signal, build_constant_signal,
    build_ema_signal, build_expression_signal, build_external_scalar_signal, build_hold_signal,
    build_implied_apy_signal, build_invalid_signal, build_linear_combination_signal,
    build_market_data_counter_signal, build_microprice_signal, build_midpoint_signal,
    build_now_signal, build_previous_packet_signal, build_price_for_notional_signal,
    build_price_for_resting_quantity_signal, build_price_for_size_signal, build_realized_apy_signal,
    build_time_clock_signal, build_time_lag_signal, build_time_to_expiry_signal,
    build_trade_attr_impulse_signal, build_trade_impact_impulse_signal,
    build_tree_ensemble_signal, build_volume_clocked_ema_signal, build_weighted_ema_signal,
};
pub use signals::PropagationGate;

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

    /// `None` is no limit.
    pub fn bps(limit: Option<f64>) -> Self {
        Self {
            bps: limit.unwrap_or(f64::INFINITY),
            ..Self::BEST
        }
    }
}

impl Default for BookReach {
    fn default() -> Self { Self::BEST }
}

pub trait Signal {
    /// Opt in only when the full PacketFormula contract holds.
    fn packet_formula(&mut self) -> Option<&mut dyn PacketFormula> {
        None
    }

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

    /// Number of external levels needed on each own-order subscription,
    /// in [bid, ask] order.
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

#[doc(hidden)]
pub trait Calculation: Sized + 'static {
    type Io<'a>: Io<'a>;
    const NAME: &'static str;
    const VARIANT: Option<PortType> = None;
    fn build(config: &SignalConfig) -> Result<Self, BuildError>;
    fn schema() -> author::SignalSchema;
    const AFTER: bool;
    const CLOCK_RESET: bool;
    fn subscriptions(&self) -> author::Subscriptions<'_>;

    fn on_startup(&mut self, _: &author::Call<'_>) -> bool { false }
    fn on_change(&mut self, _: &author::Call<'_>) -> bool { false }
    fn on_cleanup(&mut self, _: &author::Call<'_>) -> bool { false }
    fn on_before_end_of_packet(&mut self, _: &author::Call<'_>) -> bool { false }
    fn on_after_packet(&mut self, _: &author::Call<'_>) -> bool { false }
    fn on_book(&mut self, _: &author::Call<'_>, _: &FeedBookUpdate<'_>) -> bool { false }
    fn on_multi_book(&mut self, call: &author::Call<'_>, event: &FeedMultiLevelBookUpdate<'_>) -> bool {
        self.on_book(call, &event.as_book_update())
    }
    fn on_trade(&mut self, _: &author::Call<'_>, _: &FeedTradeUpdate<'_>) -> bool { false }
    fn on_scalar(&mut self, _: &author::Call<'_>, _: &FeedScalarUpdate<'_>) -> bool { false }
    fn on_candle(&mut self, _: &author::Call<'_>, _: &Candle) -> bool { false }
    fn on_own_orders(&mut self, _: &author::Call<'_>, _: &InstrumentId) -> bool { false }
    fn on_clock(&mut self, _: &author::Call<'_>) -> bool { false }
    fn on_clock_reset(&mut self, _: &author::Call<'_>) -> bool { false }
    fn on_market_data(&mut self, _: &author::Call<'_>, _: &MarketDataUpdate) -> bool { false }
    fn on_now(&mut self, _: &author::Call<'_>) -> bool { false }
}

#[derive(Clone)]
struct Constructor {
    build: fn(&SignalConfig) -> Result<Box<dyn Bind>, BuildError>,
    schema: author::SignalSchema,
}

pub type SignalConstructor = fn(&SignalConfig) -> Result<Box<dyn Signal>, BuildError>;

/// One factory per registered type per graph. Implementations group outputs by
/// their computation parameters and retain shared state through the outputs.
pub trait SignalFactory {
    fn build(&mut self, config: &SignalConfig) -> Result<Box<dyn Signal>, BuildError>;
}

#[derive(Clone)]
enum Registered {
    Handler(Constructor),
    Single(SignalConstructor),
    Factory(fn() -> Box<dyn SignalFactory>),
}

#[derive(Clone, Default)]
pub struct SignalRegistry {
    constructors: BTreeMap<String, Registered>,
    custom_types: BTreeMap<&'static str, std::any::TypeId>,
}

impl SignalRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_builtins() -> Self {
        let mut registry = Self::new();
        registry.register("Midpoint", build_midpoint_signal);
        registry.register("Microprice", build_microprice_signal);
        registry.register("PriceForSize", build_price_for_size_signal);
        registry.register("PriceForNotional", build_price_for_notional_signal);
        registry.register(
            "PriceForRestingQuantity",
            build_price_for_resting_quantity_signal,
        );
        registry.register("LinearCombination", build_linear_combination_signal);
        registry.register("Constant", build_constant_signal);
        registry.register("Invalid", build_invalid_signal);
        registry.register("Cond", build_cond_signal);
        registry.register("TimeClock", build_time_clock_signal);
        registry.register("EMA", build_ema_signal);
        registry.register("WeightedEMA", build_weighted_ema_signal);
        registry.register_factory::<signals::EwCovarianceFactory>("EWCovariance");
        registry.register_factory::<BollingerBandFactory>("BollingerBand");
        registry.register_factory::<signals::RollingRankFactory>("RollingRank");
        registry.register("VolumeClockedEMA", build_volume_clocked_ema_signal);
        registry.register("Expression", build_expression_signal);
        registry.register("Accumulator", build_accumulator_signal);
        registry.register("Aggregate", build_aggregate_signal);
        registry.register("Hold", build_hold_signal);
        registry.register("PreviousPacket", build_previous_packet_signal);
        registry.register("BookField", build_book_field_signal);
        registry.register("CandleField", build_candle_field_signal);
        registry.register_factory::<signals::BookActivityFactory>("BookActivityImpulse");
        registry.register_factory::<PassiveOfiFactory>("PassiveOFIImpulse");
        registry.register("BlockchainAttr", build_blockchain_attr_signal);
        registry.register("ExternalScalar", build_external_scalar_signal);
        registry.register("TradeAttrImpulse", build_trade_attr_impulse_signal);
        registry.register_factory::<TradePacketFactory>("TradePacketAccumulatorImpulse");
        registry.register_factory::<AggressorTradeFactory>("AggressorTradeImpulse");
        registry.register("MarketDataCounter", build_market_data_counter_signal);
        registry.register("Now", build_now_signal);
        registry.register("TimeToExpiry", build_time_to_expiry_signal);
        registry.register("ImpliedApy", build_implied_apy_signal);
        registry.register("RealizedApy", build_realized_apy_signal);
        registry.register("TreeEnsemble", build_tree_ensemble_signal);
        registry.register("TimeLag", build_time_lag_signal);
        registry.register("TradeImpactImpulse", build_trade_impact_impulse_signal);
        registry
    }

    pub fn register_signal<C: Calculation>(&mut self) {
        let schema = C::schema();
        for port in Ports::<C>::PORTS {
            let PortType::Named(ty) = port.value else { continue };
            assert!(!matches!(ty.name, "number" | "integer" | "text"), "reserved value type {:?}", ty.name);
            assert_eq!(*self.custom_types.entry(ty.name).or_insert(ty.id), ty.id,
                "different custom types share the name {:?}", ty.name);
        }
        self.constructors.insert(schema.name.to_string(), Registered::Handler(Constructor {
            build: |config| Ok(Box::new(author::build::<C>(config)?)),
            schema,
        }));
    }

    /// Constructor arguments and port types for generated Python Signals.
    pub fn describe_signals(&self) -> impl serde::Serialize + '_ {
        #[derive(serde::Serialize)]
        struct Dump<'a> {
            signals: Vec<&'a author::SignalSchema>,
            custom_types: Vec<&'static str>,
        }
        let signals = self.constructors.values().filter_map(|c| match c {
            Registered::Handler(handler) => Some(&handler.schema),
            _ => None,
        }).collect();
        Dump { signals, custom_types: self.custom_types.keys().copied().collect() }
    }

    pub fn register(&mut self, signal_type: impl Into<String>, constructor: SignalConstructor) {
        self.constructors
            .insert(signal_type.into(), Registered::Single(constructor));
    }

    /// Register a factory that is created lazily for each graph and signal type.
    /// The factory is dropped after construction. Returned signals must retain
    /// any state they share at runtime.
    pub fn register_factory<F: SignalFactory + Default + 'static>(&mut self, signal_type: &str) {
        self.constructors.insert(
            signal_type.into(),
            Registered::Factory(|| Box::<F>::default()),
        );
    }

    pub fn signal_types(&self) -> impl Iterator<Item = &str> {
        self.constructors.keys().map(String::as_str)
    }

    fn build<'a>(
        &self,
        config: &'a SignalConfig,
        factories: &mut BTreeMap<&'a str, Box<dyn SignalFactory>>,
    ) -> Result<Box<dyn Bind>, BuildError> {
        let signal_type = required_signal_type(config)?;
        let Some(constructor) = self.constructors.get(signal_type) else {
            return Err(BuildError::UnknownSignalType(signal_type.to_owned()));
        };
        let signal = match constructor {
            Registered::Handler(handler) => {
                handler.schema.check_keys(config)?;
                return (handler.build)(config);
            }
            Registered::Single(build) => build(config),
            Registered::Factory(create) => factories
                .entry(signal_type)
                .or_insert_with(create)
                .build(config),
        }?;
        Ok(Box::new(run::Legacy(signal)))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SignalNotification {
    pub id: SignalId,
    pub update: SignalUpdate,
}

/// Per-instrument direct [`MarketDataUpdate`] subscribers partitioned by
/// [`monte_feed::MarketDataUpdatePayload`] kind index (`0..8`), storing
/// pre-resolved topological signal indices.
#[derive(Clone, Debug, Default)]
struct MarketDataInstrumentSubscribers {
    mask: u8,
    by_kind: [Arc<[usize]>; 8],
}

static NEXT_GRAPH_ID: AtomicU64 = AtomicU64::new(1);

/// Output selection for one graph. Signal propagation always visits all
/// dependents, even when their notifications are not requested.
pub struct NotificationFilter {
    graph_id: u64,
    selected: Vec<bool>,
}

pub struct SignalGraph {
    notification_filter: Option<NotificationFilter>,
    event_scopes: Option<event_scope::EventScopes>,
    packet_plan: Option<Box<packet::PacketPlan>>,
    batching: bool,
    id: u64,
    nodes: nodes::Nodes,
    node_indices: SignalIndices,
    outputs: Vec<SignalId>,
    producers: Vec<usize>,
    context: SignalContext,
    storage: author::Storage,
    value_types: Vec<PortType>,
    reasons: Vec<run::Reasons>,
    always_after: Vec<usize>,
    order: Vec<SignalId>,
    dependencies: Vec<Vec<usize>>,
    /// Active handlers that need cleanup.
    dirty_after_packet: PendingSignals,
    clock_resets: PendingSignals,
    before_end_of_packet_subscribers: Vec<usize>,
    time_clock_subscribers: Vec<(usize, u64)>,
    now_subscribers: Vec<usize>,
    candle_subscribers: Vec<usize>,
    own_resting_order_subscribers: BTreeMap<InstrumentId, own_orders::Subscribers>,
    staged_orders: Vec<(InstrumentId, own_orders::Delivery)>,
    feed_subscriptions: BTreeMap<InstrumentId, FeedSubscriptions>,
    /// Union of [`MarketDataUpdateFilter`] bits across all subscribers in the
    /// graph, enabling an O(1) bitmask skip before any map lookup.
    market_data_update_mask: u8,
    /// Pre-sorted (topological order) per-instrument subscribers for direct
    /// [`MarketDataUpdate`] callbacks, partitioned by payload kind, built once
    /// at startup.
    market_data_update_subscribers: FxHashMap<InstrumentId, MarketDataInstrumentSubscribers>,
    /// Dense feed-index-keyed mirror of `market_data_update_subscribers`
    /// populated via [`Self::register_feed_index`] so `MarketDataEngine` avoids
    /// hashing `InstrumentId` a second time on every update.
    market_data_update_subscribers_by_feed: Vec<MarketDataInstrumentSubscribers>,
    pending: PendingSignals,
    #[cfg(feature = "profiling")]
    profile: SignalGraphProfile,
}

fn unknown_reference<'a>(
    reference: &SignalId,
    nodes: impl Iterator<Item = &'a SignalId>,
    outputs: impl Iterator<Item = &'a SignalId>,
) -> String {
    // Lookup has already failed. Only use a known node's prefix for diagnostics.
    let Some(node) = nodes.filter(|id| {
        *id == reference || reference.as_str().strip_prefix(id.as_str()).is_some_and(|s| s.starts_with('.'))
    }).max_by_key(|id| id.as_str().len()) else {
        return format!("unknown signal {reference}");
    };
    let prefix = format!("{node}.");
    let choices = outputs.filter(|id| *id == node || id.as_str().starts_with(&prefix))
        .map(SignalId::as_str).collect::<Vec<_>>();
    format!("unknown signal {reference}; valid outputs: {}", choices.join(", "))
}

impl fmt::Debug for SignalGraph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SignalGraph")
            .field("order", &self.order)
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

    fn build_graph<const GATE: bool>(configs: &[SignalConfig], registry: &SignalRegistry) -> Result<Self, BuildError> {
        let graph_id = NEXT_GRAPH_ID.fetch_add(1, Ordering::Relaxed);
        let mut factories = BTreeMap::new();
        let mut definitions: BTreeMap<SignalId, Box<dyn Bind>> = BTreeMap::new();
        for config in configs {
            let definition = registry.build(config, &mut factories)?;
            let id = config.id.clone().ok_or_else(|| BuildError::missing(config, "id"))?;
            if definitions.insert(id.clone(), definition).is_some() {
                return Err(BuildError::DuplicateSignal(id));
            }
        }

        let mut references = BTreeMap::new();
        let mut ports = BTreeMap::new();
        for (id, definition) in &definitions {
            let specs = definition.outputs();
            let count = specs.map_or(1, <[_]>::len);
            let mut outputs = Vec::with_capacity(count);
            for i in 0..count {
                let reference = if count == 1 { id.clone() } else { SignalId::from(format!("{id}.{}", specs.unwrap()[i].key)) };
                if references.insert(reference.clone(), id).is_some() {
                    return Err(BuildError::DuplicateSignal(reference));
                }
                outputs.push(reference);
            }
            ports.insert(id, outputs);
        }
        let mut parents = BTreeMap::new();
        for (id, definition) in &definitions {
            let mut inputs = Vec::new();
            let mut error = None;
            definition.visit_inputs(&mut |field, dep, _| {
                if error.is_some() { return; }
                if let Some(source) = references.get(dep) {
                    inputs.push((*source).clone());
                } else if definition.outputs().is_none() {
                    error = Some(BuildError::UnknownDependency { signal: id.clone(), dependency: dep.clone() });
                } else {
                    error = Some(BuildError::InvalidField { signal: Some(id.clone()), field: field.into(),
                        message: unknown_reference(dep, definitions.keys(), references.keys()) });
                }
            });
            if let Some(error) = error { return Err(error); }
            parents.insert(id.clone(), inputs);
        }
        let order = topological_order(&parents)?;
        let node_indices = Self::build_signal_indices(&order);
        let mut outputs = Vec::with_capacity(references.len());
        let mut producers = Vec::with_capacity(references.len());
        for (index, id) in order.iter().enumerate() {
            for reference in ports.remove(id).unwrap() {
                outputs.push(reference);
                producers.push(index);
            }
        }
        let snapshots = vec![SignalSnapshot { value: SignalValue::default(), is_valid: false }; outputs.len()];
        let mut context = SignalContext::new(Self::build_signal_indices(&outputs), snapshots);
        let mut value_types: Vec<PortType> = Vec::with_capacity(outputs.len());
        for id in &order {
            let definition = definitions.get_mut(id).unwrap();
            let first = value_types.len();
            if definition.outputs().is_some() {
                let mut error = None;
                definition.visit_inputs(&mut |field, dep, expected| {
                    let actual = value_types[context.signal_indices[dep]];
                    if error.is_none() && !expected.accepts(actual) {
                        error = Some(BuildError::InvalidField {
                            signal: Some(id.clone()), field: field.into(),
                            message: format!("needs {}, but {dep} outputs {}", expected.name(), actual.name()),
                        });
                    }
                });
                if let Some(error) = error { return Err(error); }
            }
            definition.prepare(&mut context, first, &mut value_types);
        }
        let dependencies = order.iter().map(|id| {
            let mut slots = Vec::with_capacity(parents[id].len());
            definitions[id].visit_inputs(&mut |_, dep, _| slots.push(context.signal_indices[dep]));
            slots
        }).collect();
        let mut storage = author::Storage::new(outputs.len());
        let mut dependents = Self::build_dependents_by_index::<GATE>(&context.signal_indices, &order, &definitions);
        let subscribers = |subscribed: fn(&dyn Bind) -> bool| {
            order.iter().enumerate().filter_map(|(i, id)| subscribed(&*definitions[id]).then_some(i)).collect()
        };
        let before_end_of_packet_subscribers = subscribers(|d| d.subscriptions().before);
        let always_after = subscribers(|d| d.always_after());
        let now_subscribers = subscribers(|d| d.subscriptions().now);
        let mut time_clock_subscribers = Vec::new();
        for (index, id) in order.iter().enumerate() {
            if let Some(ns) = definitions[id].subscriptions().clock {
                if ns == 0 {
                    return Err(BuildError::InvalidField {
                        signal: Some(id.clone()), field: "clock".into(),
                        message: "interval must be positive".into(),
                    });
                }
                time_clock_subscribers.push((index, ns));
            }
        }
        let candle_subscribers = subscribers(|d| !d.subscriptions().candle.is_empty());
        let mut own_resting_order_subscribers = BTreeMap::new();
        let feed_subscriptions = Self::build_feed_subscriptions(graph_id, &definitions, &order);
        let (market_data_update_mask, market_data_update_subscribers) =
            Self::build_market_data_update_subscribers(&definitions, &order);
        let mut next_slot = 0;
        let nodes = order
            .iter()
            .enumerate()
            .map(|(index, id)| {
                let definition = definitions.remove(id).unwrap();
                let subs = definition.subscriptions();
                if let Some((instruments, depth)) = subs.own_orders {
                    for instrument in instruments {
                        let book = context.adjusted_books.entry(instrument.clone()).or_default();
                        if !book.request(next_slot as u32, depth) { continue; }
                        own_resting_order_subscribers.entry(instrument.clone())
                            .or_insert_with(own_orders::Subscribers::default)
                            .add(index, subs.book.contains(instrument), subs.single_book);
                    }
                }
                let slot = next_slot;
                next_slot += definition.outputs().map_or(1, <[_]>::len);
                definition.bind(index, slot, &context, &mut storage, &mut dependents[slot..next_slot])
            })
            .collect();
        storage.finish(&mut context);
        let mut runtime = Self {
            id: graph_id,
            notification_filter: None,
            event_scopes: None,
            packet_plan: None,
            batching: false,
            nodes,
            context,
            storage,
            value_types,
            reasons: vec![run::Reasons::default(); order.len().div_ceil(64)],
            always_after,
            order,
            dependencies,
            dirty_after_packet: PendingSignals::default(),
            clock_resets: PendingSignals::default(),
            before_end_of_packet_subscribers,
            time_clock_subscribers,
            now_subscribers,
            candle_subscribers,
            own_resting_order_subscribers,
            staged_orders: Vec::new(),
            feed_subscriptions,
            market_data_update_mask,
            market_data_update_subscribers,
            market_data_update_subscribers_by_feed: Vec::new(),
            pending: PendingSignals::default(),
            node_indices,
            outputs,
            producers,
            #[cfg(feature = "profiling")]
            profile: SignalGraphProfile::default(),
        };
        runtime.dispatch(Phase::Startup, &mut Vec::new());
        Ok(runtime)
    }

    #[cfg(feature = "profiling")]
    pub fn set_profiling_enabled(&mut self, enabled: bool) {
        self.profile.set_enabled(enabled);
    }

    #[cfg(feature = "profiling")]
    pub fn profile(&self) -> &SignalGraphProfile {
        &self.profile
    }

    #[cfg(feature = "profiling")]
    pub fn reset_profile(&mut self) {
        let enabled = self.profile.enabled();
        self.profile = SignalGraphProfile::default();
        self.profile.set_enabled(enabled);
    }

    pub fn check_strategy_references(&self, strategy: &monte_config::StrategyConfig) -> Result<(), BuildError> {
        for actor in &strategy.actors {
            let fields = actor.fields();
            for (field, signal) in [
                ("valuation", Some(fields.valuation)),
                ("bid_valuation", fields.bid_valuation),
                ("ask_valuation", fields.ask_valuation),
                ("baseline_edge_bps", fields.baseline_edge_bps.signal()),
            ] {
                if let Some(id) = signal {
                    self.require_number(id, &format!("{}.{field}", actor.id()))?;
                }
            }
        }
        for (field, prices) in [
            ("pnl_mark_signal", &strategy.pnl_mark_signal),
            ("order_reference_price", &strategy.order_reference_price),
        ] {
            if let Some(prices) = prices {
                for (_, id) in prices.signal_ids() {
                    self.require_number(id, field)?;
                }
            }
        }
        Ok(())
    }

    /// The node and, for a multiple-output node, the name of the selected output.
    pub fn output_source(&self, slot: usize) -> (&SignalId, Option<&'static str>) {
        let node = self.producers[slot];
        (&self.order[node], self.nodes[node].output_name(slot))
    }

    pub fn require_signal(&self, id: &SignalId, field: &str) -> Result<usize, BuildError> {
        self.signal_index(id).ok_or_else(|| BuildError::InvalidField {
            signal: Some(id.clone()), field: field.into(),
            message: unknown_reference(id, self.order.iter(), self.outputs.iter()),
        })
    }

    pub fn require_column(&self, id: &SignalId, field: &str) -> Result<usize, BuildError> {
        let index = self.require_signal(id, field)?;
        if let PortType::Named(ty) = self.value_types[index] {
            return Err(BuildError::InvalidField {
                signal: Some(id.clone()), field: field.into(),
                message: format!("{} has no column representation", ty.name),
            });
        }
        Ok(index)
    }

    pub fn require_number(&self, id: &SignalId, field: &str) -> Result<usize, BuildError> {
        let index = self.require_column(id, field)?;
        let ty = self.value_types[index];
        if !PortType::Number.accepts(ty) {
            return Err(BuildError::InvalidField {
                signal: Some(id.clone()), field: field.into(),
                message: format!("needs number, but {id} outputs {}", ty.name()),
            });
        }
        Ok(index)
    }

    pub fn signal_value_type_by_index(&self, index: usize) -> Option<ValueType> {
        match self.value_types.get(index)? {
            PortType::Number => Some(ValueType::Number),
            PortType::Integer => Some(ValueType::Integer),
            PortType::Text => Some(ValueType::Text),
            PortType::Named(_) => None,
        }
    }
    pub fn signal_snapshot(&self, id: &SignalId) -> Option<SignalSnapshot> {
        self.context.snapshot(id).cloned()
    }

    pub fn signal_index(&self, id: &SignalId) -> Option<usize> {
        self.context.signal_index(id)
    }

    pub fn signal_snapshot_by_index(&self, index: usize) -> Option<&SignalSnapshot> {
        self.context.snapshot_by_index(index)
    }

    pub fn signal_value(&self, id: &SignalId) -> Option<SignalValue> {
        self.signal_snapshot(id).map(|snapshot| snapshot.value)
    }

    pub fn is_valid(&self, id: &SignalId) -> bool {
        self.signal_snapshot(id)
            .map(|snapshot| snapshot.is_valid)
            .unwrap_or(false)
    }

    pub fn notification_filter<'a>(
        &self,
        ids: impl Iterator<Item = &'a SignalId>,
    ) -> NotificationFilter {
        let mut selected = vec![false; self.outputs.len()];
        for id in ids {
            if let Some(index) = self.signal_index(id) {
                selected[index] = true;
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
        std::mem::swap(&mut self.notification_filter, filter);
    }

    pub fn topological_order(&self) -> &[SignalId] {
        &self.outputs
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
        self.feed_subscriptions.keys()
            .chain(self.market_data_update_subscribers.keys())
            .chain(self.own_resting_order_subscribers.keys())
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    /// Instruments read by this output and its transitive inputs.
    pub fn required_instruments_for(&self, id: &SignalId) -> BTreeSet<InstrumentId> {
        let mut instruments = BTreeSet::new();
        self.visit_upstream(id, |index| {
            instruments.extend(self.nodes[index].subscriptions().feeds().cloned());
        });
        instruments
    }

    pub fn upstream_nodes(&self, id: &SignalId) -> BTreeSet<SignalId> {
        let mut nodes = BTreeSet::new();
        self.visit_upstream(id, |index| { nodes.insert(self.order[index].clone()); });
        nodes
    }

    fn visit_upstream(&self, id: &SignalId, mut visit: impl FnMut(usize)) {
        let Some(slot) = self.signal_index(id) else { return };
        let root = self.producers[slot];
        let mut visited = vec![false; self.nodes.len()];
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
        let start = self.profile.enabled().then(Instant::now);
        self.context.prepare_book_update(event.feed);
        self.dispatch(Phase::Book(event), notifications);
        self.record_book_delivery(event.feed.instrument(), own_orders::Delivery::AfterSingle);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.profile.record_book_update(start.elapsed());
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
        let start = self.profile.enabled().then(Instant::now);
        self.context.prepare_book_update(event.feed);
        self.dispatch(Phase::MultiBook(event), notifications);
        self.record_book_delivery(event.feed.instrument(), own_orders::Delivery::AfterMulti);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.profile.record_book_update(start.elapsed());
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
        let start = self.profile.enabled().then(Instant::now);
        // Some feeds apply the trade to the book before the synthetic book callback.
        self.context.book_pricing_cache.get_mut().clear();
        self.dispatch(Phase::Trade(event), notifications);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.profile.record_trade_update(start.elapsed());
        }
    }

    pub fn has_market_data_update_subscribers(&self, instrument: &InstrumentId) -> bool {
        self.market_data_update_mask != 0
            && self.market_data_update_subscribers.contains_key(instrument)
    }

    pub fn register_feed_index(&mut self, feed_index: usize, instrument: &InstrumentId) {
        if self.market_data_update_subscribers_by_feed.len() <= feed_index {
            self.market_data_update_subscribers_by_feed
                .resize_with(feed_index + 1, MarketDataInstrumentSubscribers::default);
        }
        self.market_data_update_subscribers_by_feed[feed_index] = self
            .market_data_update_subscribers
            .get(instrument)
            .cloned()
            .unwrap_or_default();
    }

    pub fn has_market_data_update_subscribers_for(&self, event: &MarketDataUpdate) -> bool {
        let kind = MarketDataUpdateFilter::payload_kind_index(&event.payload);
        if (self.market_data_update_mask & (1u8 << kind)) == 0 {
            return false;
        }
        self.market_data_update_subscribers
            .get(&event.header.instrument)
            .is_some_and(|subs| (subs.mask & (1u8 << kind)) != 0)
    }

    pub fn has_market_data_update_subscribers_for_feed(
        &self,
        feed_index: usize,
        event: &MarketDataUpdate,
    ) -> bool {
        let kind = MarketDataUpdateFilter::payload_kind_index(&event.payload);
        if (self.market_data_update_mask & (1u8 << kind)) == 0 {
            return false;
        }
        self.market_data_update_subscribers_by_feed
            .get(feed_index)
            .is_some_and(|subs| (subs.mask & (1u8 << kind)) != 0)
    }

    pub fn on_market_data_update(
        &mut self,
        event: &MarketDataUpdate,
    ) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.on_market_data_update_into(event, &mut notifications);
        notifications
    }

    pub fn on_scalar_update(&mut self, event: &FeedScalarUpdate) -> Vec<SignalNotification> {
        #[cfg(feature = "profiling")]
        let start = self.profile.enabled().then(Instant::now);
        let mut notifications = Vec::new();
        self.dispatch(Phase::Scalar(event), &mut notifications);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.profile.record_scalar_update(start.elapsed());
        }
        notifications
    }

    pub fn on_market_data_update_into(
        &mut self,
        event: &MarketDataUpdate,
        notifications: &mut Vec<SignalNotification>,
    ) {
        let kind = MarketDataUpdateFilter::payload_kind_index(&event.payload);
        if (self.market_data_update_mask & (1u8 << kind)) == 0 {
            return;
        }
        let Some(subscribers) = self
            .market_data_update_subscribers
            .get(&event.header.instrument)
            .and_then(|subs| {
                let slice = &subs.by_kind[kind];
                (!slice.is_empty()).then(|| Arc::clone(slice))
            })
        else {
            return;
        };
        #[cfg(feature = "profiling")]
        let start = self.profile.enabled().then(Instant::now);
        self.dispatch(Phase::MarketData { event, subscribers: &subscribers }, notifications);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.profile.record_market_data_update(start.elapsed());
        }
    }

    pub fn on_market_data_update_for_feed_into(
        &mut self,
        feed_index: usize,
        event: &MarketDataUpdate,
        notifications: &mut Vec<SignalNotification>,
    ) {
        let kind = MarketDataUpdateFilter::payload_kind_index(&event.payload);
        if (self.market_data_update_mask & (1u8 << kind)) == 0 {
            return;
        }
        let Some(subscribers) = self
            .market_data_update_subscribers_by_feed
            .get(feed_index)
            .and_then(|subs| {
                let slice = &subs.by_kind[kind];
                (!slice.is_empty()).then(|| Arc::clone(slice))
            })
        else {
            return;
        };
        #[cfg(feature = "profiling")]
        let start = self.profile.enabled().then(Instant::now);
        self.dispatch(Phase::MarketData { event, subscribers: &subscribers }, notifications);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.profile.record_market_data_update(start.elapsed());
        }
    }

    pub fn on_after_packet(&mut self) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.on_after_packet_into(&mut notifications);
        notifications
    }

    pub fn on_after_packet_into(&mut self, notifications: &mut Vec<SignalNotification>) {
        self.finish_packet(Phase::AfterPacket, notifications);
    }

    fn finish_packet(&mut self, phase: Phase<'_>, notifications: &mut Vec<SignalNotification>) {
        if self.always_after.is_empty() && self.dirty_after_packet.is_empty() && self.clock_resets.is_empty() {
            #[cfg(feature = "profiling")]
            if self.profile.enabled() { self.profile.end_packet(); }
            return;
        }
        #[cfg(feature = "profiling")]
        let start = self.profile.enabled().then(Instant::now);
        self.dispatch(phase, notifications);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.profile.record_after_packet(start.elapsed());
            self.profile.end_packet();
        }
    }

    pub fn on_before_end_of_packet(&mut self) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.on_before_end_of_packet_into(&mut notifications);
        notifications
    }

    pub fn on_before_end_of_packet_into(&mut self, notifications: &mut Vec<SignalNotification>) {
        while let Some((instrument, delivery)) = self.staged_orders.pop() {
            if self.own_resting_order_subscribers.get(&instrument).is_some_and(|s| !s.targets(delivery).is_empty()) {
                self.dispatch(Phase::OwnOrders(&instrument, delivery), notifications);
            }
        }
        if self.before_end_of_packet_subscribers.is_empty() {
            return;
        }
        self.dispatch(Phase::BeforeEndOfPacket, notifications);
    }

    pub fn now_ns(&self) -> u64 {
        self.context.now_ns()
    }

    /// Advances `now_ns` to the timestamp of the event about to be applied.
    /// Callers set it before the event's callbacks and leave it alone through
    /// the event's tail, so every callback for one packet sees one value.
    pub fn set_now_ns(&mut self, now_ns: u64) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.set_now_ns_into(now_ns, &mut notifications);
        notifications
    }

    pub fn set_now_ns_into(
        &mut self,
        now_ns: u64,
        notifications: &mut Vec<SignalNotification>,
    ) {
        let advances = match &mut self.event_scopes {
            Some(scopes) => scopes.advance(now_ns),
            None => now_ns != self.context.now_ns(),
        };
        if !advances {
            return;
        }
        self.context.set_now_ns(now_ns);
        if self.now_subscribers.is_empty() {
            return;
        }
        self.dispatch(Phase::Now, notifications);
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
        if !self.context.set_own_resting_orders(instrument, orders) { return false; }
        if let Some((_, delivery)) = self.staged_orders.iter_mut().find(|(id, _)| id == instrument) {
            *delivery = own_orders::Delivery::All;
        } else {
            self.staged_orders.push((instrument.clone(), own_orders::Delivery::All));
        }
        true
    }

    fn record_book_delivery(&mut self, instrument: &InstrumentId, event: own_orders::Delivery) {
        if let Some((_, delivery)) = self.staged_orders.iter_mut().find(|(id, _)| id == instrument) {
            *delivery = (*delivery).max(event);
        }
    }

    /// Sets this strategy's orders the venue's book shows on `instrument`,
    /// and when they changed, calls the signals that read them. Only a live
    /// strategy calls this: the books signal sampling and simulation replay
    /// were recorded without its orders, so there is nothing to take off.
    pub fn set_own_resting_orders(
        &mut self,
        instrument: &InstrumentId,
        orders: OwnRestingOrders,
    ) -> Vec<SignalNotification> {
        if !self.context.set_own_resting_orders(instrument, orders) {
            return Vec::new();
        }
        let mut notifications = Vec::new();
        self.dispatch(Phase::OwnOrders(instrument, own_orders::Delivery::All), &mut notifications);
        notifications
    }

    pub fn book_reads(&self) -> impl Iterator<Item = (&SignalId, &[InstrumentId], BookReach)> {
        self.order.iter().enumerate().filter_map(|(i, id)| {
            let subs = self.nodes[i].subscriptions();
            (!subs.book.is_empty()).then_some((id, subs.book, subs.book_reach))
        })
    }

    pub fn clock_intervals_ns(&self) -> impl Iterator<Item = u64> + '_ {
        self.time_clock_subscribers.iter().map(|&(_, ns)| ns)
    }

    /// A time-clock tick at `now_ns` on which the clocks with
    /// `intervals_ns` fire. Only the subscribers to one of those intervals
    /// get `on_time_clock`; the rest are not called.
    pub fn on_time_clock(&mut self, now_ns: u64, intervals_ns: &[u64]) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        #[cfg(feature = "profiling")]
        if self.profile.enabled() { self.profile.begin_time_clock(); }
        self.set_now_ns_into(now_ns, &mut notifications);
        self.dispatch(Phase::Clock(intervals_ns), &mut notifications);
        notifications
    }

    fn build_signal_indices(order: &[SignalId]) -> SignalIndices {
        order
            .iter()
            .enumerate()
            .map(|(index, id)| (id.clone(), index))
            .collect()
    }

    fn build_dependents_by_index<const GATE: bool>(
        signal_indices: &SignalIndices,
        order: &[SignalId],
        definitions: &BTreeMap<SignalId, Box<dyn Bind>>,
    ) -> Vec<Wakes> {
        let mut by_source = (0..signal_indices.len())
            .map(|_| Wakes::default())
            .collect::<Vec<_>>();
        // Visiting dependents in order keeps each word together. Repeated edges
        // set the same bit, so they schedule just one callback.
        for (index, id) in order.iter().enumerate() {
            let word = index / 64;
            let bit = 1u64 << (index % 64);
            let definition = &definitions[id];
            let subs = definition.subscriptions();
            if !subs.change { continue; }
            let mut clock = None;
            if GATE && let Some(gate) = subs.gate {
                definition.visit_inputs(&mut |key, id, _| {
                    if key == gate { clock = Some(signal_indices[id]); }
                });
            }
            definition.visit_inputs(&mut |_, dependency, _| {
                let wakes = &mut by_source[signal_indices[dependency]];
                let masks = match clock {
                    Some(index) => wakes.gated.entry(index).or_default(),
                    None => &mut wakes.always,
                };
                if let Some(last) = masks.last_mut()
                    && last.word == word
                {
                    last.mask |= bit;
                } else {
                    masks.push(Edge { word, mask: bit });
                }
            });
        }
        by_source
    }

    fn build_feed_subscriptions(
        graph_id: u64,
        definitions: &BTreeMap<SignalId, Box<dyn Bind>>,
        order: &[SignalId],
    ) -> BTreeMap<InstrumentId, FeedSubscriptions> {
        let mut subscriptions = BTreeMap::new();
        for (index, id) in order.iter().enumerate() {
            let subs = definitions[id].subscriptions();
            for instrument in subs.book {
                subscriptions
                    .entry(instrument.clone())
                    .or_insert_with(FeedSubscriptions::new)
                    .subscribe_book_updates_with_index(graph_id, id.clone(), index);
            }
            for instrument in subs.trade {
                subscriptions
                    .entry(instrument.clone())
                    .or_insert_with(FeedSubscriptions::new)
                    .subscribe_trade_updates_with_index(graph_id, id.clone(), index);
            }
            for instrument in subs.scalar {
                subscriptions
                    .entry(instrument.clone())
                    .or_insert_with(FeedSubscriptions::new)
                    .subscribe_scalar_updates(id.clone());
            }
        }
        subscriptions
    }

    fn build_market_data_update_subscribers(
        definitions: &BTreeMap<SignalId, Box<dyn Bind>>,
        order: &[SignalId],
    ) -> (u8, FxHashMap<InstrumentId, MarketDataInstrumentSubscribers>) {
        let mut global_mask = 0u8;
        let mut grouped: FxHashMap<InstrumentId, (u8, [Vec<usize>; 8])> = FxHashMap::default();
        for (index, id) in order.iter().enumerate() {
            let Some(definition) = definitions.get(id) else { continue };
            let Some((subs, filter)) = definition.subscriptions().market_data else { continue };
            if subs.is_empty() || filter.bits() == 0 {
                continue;
            }
            global_mask |= filter.bits();
            for instrument in subs {
                let (inst_mask, by_kind) = grouped
                    .entry(instrument.clone())
                    .or_insert_with(|| (0, std::array::from_fn(|_| Vec::new())));
                *inst_mask |= filter.bits();
                for (kind, list) in by_kind.iter_mut().enumerate() {
                    if filter.contains_kind_index(kind) && !list.contains(&index) {
                        list.push(index);
                    }
                }
            }
        }
        let map = grouped
            .into_iter()
            .map(|(instrument, (mask, by_kind))| {
                let by_kind = by_kind.map(Arc::<[usize]>::from);
                (instrument, MarketDataInstrumentSubscribers { mask, by_kind })
            })
            .collect();
        (global_mask, map)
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
    UnknownDependency {
        signal: SignalId,
        dependency: SignalId,
    },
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
            Self::UnknownDependency { signal, dependency } => {
                write!(f, "signal {signal} depends on unknown signal {dependency}")
            }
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
        Self::MissingField { signal: config.id.clone(), field: field.into() }
    }

    pub fn invalid(config: &SignalConfig, field: &str, message: impl Into<String>) -> Self {
        Self::InvalidField { signal: config.id.clone(), field: field.into(), message: message.into() }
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

pub fn required_f64_array_param(config: &SignalConfig, field: &str) -> Result<Vec<f64>, BuildError> {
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

pub fn required_signal_id_param(config: &SignalConfig, field: &str) -> Result<SignalId, BuildError> {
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

fn topological_order(
    dependencies: &BTreeMap<SignalId, Vec<SignalId>>,
) -> Result<Vec<SignalId>, BuildError> {
    let mut states = BTreeMap::new();
    let mut stack = Vec::new();
    let mut order = Vec::new();

    for id in dependencies.keys() {
        visit(id, dependencies, &mut states, &mut stack, &mut order)?;
    }

    Ok(order)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Visited,
}

fn visit(
    id: &SignalId,
    dependencies: &BTreeMap<SignalId, Vec<SignalId>>,
    states: &mut BTreeMap<SignalId, VisitState>,
    stack: &mut Vec<SignalId>,
    order: &mut Vec<SignalId>,
) -> Result<(), BuildError> {
    match states.get(id) {
        Some(VisitState::Visited) => return Ok(()),
        Some(VisitState::Visiting) => {
            let start = stack
                .iter()
                .position(|stacked_id| stacked_id == id)
                .unwrap_or(0);
            let mut cycle = stack[start..].to_vec();
            cycle.push(id.clone());
            return Err(BuildError::DependencyCycle(cycle));
        }
        None => {}
    }

    states.insert(id.clone(), VisitState::Visiting);
    stack.push(id.clone());

    if let Some(deps) = dependencies.get(id) {
        for dependency in deps {
            visit(dependency, dependencies, states, stack, order)?;
        }
    }

    stack.pop();
    states.insert(id.clone(), VisitState::Visited);
    order.push(id.clone());
    Ok(())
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
                "TradeAttrImpulse:qty",
                "TradeAttrImpulse",
                vec![
                    ("instrument", Value::String("EX.A".to_owned())),
                    ("attr", Value::String("quantity".to_owned())),
                ],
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
                        Value::String("TradeAttrImpulse:qty".to_owned()),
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

    pub(crate) fn trade_attr_input(attr: &str) -> SignalConfig {
        signal_config(
            &format!("TradeAttrImpulse:{attr}"),
            "TradeAttrImpulse",
            vec![
                ("instrument", Value::String("EX.A".to_owned())),
                ("attr", Value::String(attr.to_owned())),
            ],
        )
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

    pub(crate) fn assert_notification(
        notifications: &[SignalNotification],
        id: &str,
        value_dirty: bool,
        validity_changed: bool,
    ) {
        assert!(
            notifications.iter().any(|notification| {
                notification.id == SignalId::from(id)
                    && notification.update
                        == SignalUpdate {
                            value_dirty,
                            validity_changed,
                        }
            }),
            "missing notification {id} value_dirty={value_dirty} validity_changed={validity_changed}; got {notifications:?}"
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
mod tests;
#[cfg(test)]
mod clock_gates;
