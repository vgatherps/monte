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

use monte_config::{SignalConfig, ValidationRegistry};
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
    pub use crate::author::{Input, Inputs, Now, Number, Output, SignalConfig, Value};
    pub use crate::{
        BuildError, SignalRegistry, SignalValue, optional_bool_param, optional_f64_param,
        optional_usize_param, required_f64_array_param, required_f64_param,
        required_signal_id_array_param, required_signal_id_param, required_string_param,
        required_usize_param,
    };
    pub use monte_core::InstrumentId;
    pub use monte_feed::{FeedBookUpdate, FeedMultiLevelBookUpdate, FeedTradeUpdate, MarketDataUpdate};
    pub use monte_signals_macros::{Choice, Io, Params, signal};
}

mod book_pricing;
mod candles;
mod context;
mod nodes;
mod own_orders;
mod pending;
mod profile;
mod run;
mod signals;

use run::{Bind, Edge, SignalNode, Mixed, Node, Phase};

pub use author::ValueType;
use author::{Io, Ports};
use context::SignalIndices;
pub use context::{Dependency, SignalContext, SignalSnapshot, SignalUpdate, SignalValue};
pub use own_orders::{OwnLevel, OwnRestingOrders};
use profile::SignalEventKind;
#[cfg(feature = "profiling")]
pub use profile::{SignalEventPhaseProfile, SignalGraphProfile, SignalProfile, TimedCounter};
#[cfg(feature = "profiling")]
pub use profile::{
    format_profile_duration, format_profile_ns, profile_start, record_profile_counter,
    write_indented_profile_counter_line, write_profile_counter_line,
};
use signals::{
    AggressorTradeImpulseSignal, BollingerBandSignal, PassiveOfiFactory, TradePacketAccumulatorImpulseSignal,
    AccumulatorSignal, TradeAttrImpulseSignal, build_aggregate_signal, build_blockchain_attr_signal,
    build_book_field_signal, build_candle_field_signal, CondSignal, ConstantSignal,
    EmaSignal, ExpressionSignal, HoldSignal, ImpliedApySignal, build_external_scalar_signal,
    InvalidSignal, LinearCombinationSignal,
    build_market_data_counter_signal, build_microprice_signal, build_midpoint_signal,
    build_now_signal, build_previous_packet_signal, build_price_for_notional_signal,
    build_price_for_resting_quantity_signal, build_price_for_size_signal, build_time_clock_signal,
    build_time_lag_signal, build_time_to_expiry_signal,
    build_trade_impact_impulse_signal, TreeEnsembleSignal,
    VolumeClockedEmaSignal, WeightedEmaSignal,
};
pub use signals::{PropagationGate, time_clock_interval_ns};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContextRefreshPhase {
    Feed,
    DependencyValue,
    DependencyValid,
}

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

pub trait Signal {
    /// Signals that publish text must override this and return `ValueType::Text`.
    fn value_type(&self) -> ValueType { ValueType::Number }

    fn id(&self) -> &SignalId;
    fn dependencies(&self) -> &[SignalId];

    fn book_update_subscriptions(&self) -> &[InstrumentId] {
        &[]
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

pub type SignalConstructor = fn(&SignalConfig) -> Result<Box<dyn Signal>, BuildError>;

/// One factory per registered type per graph. Implementations group outputs by
/// their computation parameters and retain shared state through the outputs.
pub trait SignalFactory {
    fn build(&mut self, config: &SignalConfig) -> Result<Box<dyn Signal>, BuildError>;
}

#[doc(hidden)]
pub trait Calculation: Sized + 'static {
    type Io<'a>: Io<'a>;
    const NAME: &'static str;
    const SELECTOR: &'static str;
    fn build(config: &SignalConfig) -> Result<Self, BuildError>;
    fn schema() -> author::SignalSchema;
    const AFTER: bool;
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
    fn on_market_data(&mut self, _: &author::Call<'_>, _: &MarketDataUpdate) -> bool { false }
    fn on_now(&mut self, _: &author::Call<'_>) -> bool { false }
}

fn selector<C: Calculation>() -> Option<&'static str> {
    (Ports::<C>::OUTPUTS.len() > 1).then_some(C::SELECTOR)
}

enum Definition<'a> {
    Signal(Box<dyn Signal>),
    Calculation {
        calc: Box<dyn Bind>,
        output: usize,
        group: Option<(&'a SignalConfig, &'static str)>,
    },
}

impl Definition<'_> {
    fn value_type(&self) -> ValueType {
        match self {
            Self::Signal(s) => s.value_type(),
            Self::Calculation { calc, output, .. } => calc.outputs()[*output].value,
        }
    }
}

#[derive(Clone)]
enum Constructor {
    Single(SignalConstructor),
    Factory(fn() -> Box<dyn SignalFactory>),
    Calculation(fn(&SignalConfig) -> Result<Definition<'_>, BuildError>, Box<author::SignalSchema>),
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
        registry.register("Midpoint", build_midpoint_signal);
        registry.register("Microprice", build_microprice_signal);
        registry.register("PriceForSize", build_price_for_size_signal);
        registry.register("PriceForNotional", build_price_for_notional_signal);
        registry.register(
            "PriceForRestingQuantity",
            build_price_for_resting_quantity_signal,
        );
        registry.register_signal::<LinearCombinationSignal>();
        registry.register_signal::<ConstantSignal>();
        registry.register_signal::<InvalidSignal>();
        registry.register_signal::<CondSignal>();
        registry.register("TimeClock", build_time_clock_signal);
        registry.register_signal::<EmaSignal>();
        registry.register_signal::<WeightedEmaSignal>();
        registry.register_signal::<BollingerBandSignal>();
        registry.register_signal::<VolumeClockedEmaSignal>();
        registry.register_signal::<ExpressionSignal>();
        registry.register_signal::<AccumulatorSignal>();
        registry.register("Aggregate", build_aggregate_signal);
        registry.register_signal::<HoldSignal>();
        registry.register("PreviousPacket", build_previous_packet_signal);
        registry.register("BookField", build_book_field_signal);
        registry.register("CandleField", build_candle_field_signal);
        registry.register_factory::<PassiveOfiFactory>("PassiveOFIImpulse");
        registry.register("BlockchainAttr", build_blockchain_attr_signal);
        registry.register("ExternalScalar", build_external_scalar_signal);
        registry.register_signal::<TradeAttrImpulseSignal>();
        registry.register_signal::<TradePacketAccumulatorImpulseSignal>();
        registry.register_signal::<AggressorTradeImpulseSignal>();
        registry.register("MarketDataCounter", build_market_data_counter_signal);
        registry.register("Now", build_now_signal);
        registry.register("TimeToExpiry", build_time_to_expiry_signal);
        registry.register_signal::<ImpliedApySignal>();
        registry.register_signal::<TreeEnsembleSignal>();
        registry.register("TimeLag", build_time_lag_signal);
        registry.register("TradeImpactImpulse", build_trade_impact_impulse_signal);
        registry
    }

    pub fn register(&mut self, signal_type: impl Into<String>, constructor: SignalConstructor) {
        self.constructors
            .insert(signal_type.into(), Constructor::Single(constructor));
    }

    pub fn register_signal<C: Calculation>(&mut self) {
        let schema = C::schema();
        for port in Ports::<C>::PORTS {
            let ValueType::Named(ty) = port.value else { continue };
            assert!(!matches!(ty.name, "number" | "text"), "reserved value type {:?}", ty.name);
            assert_eq!(*self.custom_types.entry(ty.name).or_insert(ty.id), ty.id,
                "different custom types share the name {:?}", ty.name);
        }
        self.constructors.insert(
            C::NAME.into(),
            Constructor::Calculation(|config| {
                let (calc, output) = author::build::<C>(config)?;
                let group = selector::<C>().map(|key| (config, key));
                Ok(Definition::Calculation { calc: Box::new(calc), output, group })
            }, Box::new(schema)),
        );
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

    /// Constructor arguments and port types for generated Python Signals.
    pub fn describe_signals(&self) -> impl serde::Serialize + '_ {
        #[derive(serde::Serialize)]
        struct Dump<'a> {
            signals: Vec<&'a author::SignalSchema>,
            custom_types: Vec<&'static str>,
        }
        let signals = self.constructors.values().filter_map(|constructor| match constructor {
            Constructor::Calculation(_, schema) => Some(schema.as_ref()),
            _ => None,
        }).collect();
        Dump { signals, custom_types: self.custom_types.keys().copied().collect() }
    }

    pub fn signal_types(&self) -> impl Iterator<Item = &str> {
        self.constructors.keys().map(String::as_str)
    }

    /// Build a [`ValidationRegistry`] that accepts exactly the signal types
    /// registered in `self` alongside the built-in sampler types.
    pub fn validation_registry(&self) -> ValidationRegistry {
        ValidationRegistry::with_default_samplers(self.signal_types())
    }

    fn build<'a>(
        &self,
        config: &'a SignalConfig,
        factories: &mut BTreeMap<&'a str, Box<dyn SignalFactory>>,
    ) -> Result<Definition<'a>, BuildError> {
        let signal_type = required_signal_type(config)?;
        let Some(constructor) = self.constructors.get(signal_type) else {
            return Err(BuildError::UnknownSignalType(signal_type.to_owned()));
        };
        match constructor {
            Constructor::Single(build) => build(config).map(Definition::Signal),
            Constructor::Factory(create) => factories
                .entry(signal_type)
                .or_insert_with(create)
                .build(config)
                .map(Definition::Signal),
            Constructor::Calculation(build, schema) => {
                schema.check_keys(config)?;
                build(config)
            }
        }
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
    id: u64,
    nodes: nodes::Nodes,
    other_outputs: FxHashMap<usize, (usize, Mixed)>,
    context: SignalContext,
    storage: author::Storage,
    value_types: Vec<ValueType>,
    order: Vec<SignalId>,
    dependencies: BTreeMap<SignalId, Vec<SignalId>>,
    /// Signals that run `on_after_packet` on every packet (e.g. `PreviousPacket`).
    always_after_packet_subscribers: Vec<usize>,
    /// Active handlers and direct signals that requested cleanup.
    dirty_after_packet: PendingSignals,
    before_end_of_packet_subscribers: Vec<usize>,
    time_clock_subscribers: Vec<usize>,
    now_subscribers: Vec<usize>,
    candle_subscribers: Vec<usize>,
    own_resting_order_subscribers: Vec<usize>,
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
    reasons: Vec<pending::Reasons>,
    #[cfg(feature = "profiling")]
    profile: SignalGraphProfile,
}

fn check_input_types(
    definitions: &BTreeMap<SignalId, Definition<'_>>,
    dependencies: &BTreeMap<SignalId, Vec<SignalId>>,
) -> Result<(), BuildError> {
    for (id, deps) in dependencies {
        let mut error = None;
        let mut check = |key: &str, dep: &SignalId, expected: ValueType| {
            if error.is_some() {
                return;
            }
            let actual = definitions[dep].value_type();
            // The registry gives each Rust type a unique name.
            if actual.name() != expected.name() {
                error = Some(BuildError::InvalidField {
                    signal: Some(id.clone()),
                    field: key.into(),
                    message: format!("needs {}, but {dep} outputs {}", expected.name(), actual.name()),
                });
            }
        };
        if let Definition::Calculation { calc, .. } = &definitions[id] {
            calc.visit_inputs(&mut check);
        } else {
            for dep in deps {
                check(dep.as_str(), dep, ValueType::Number);
            }
        }
        if let Some(error) = error {
            return Err(error);
        }
    }
    Ok(())
}

// Keep the first calculation in graph order; only it needs subscriptions.
fn bind_groups(
    entries: &mut BTreeMap<SignalId, Definition<'_>>,
    order: &[SignalId],
    indices: &SignalIndices,
) -> Vec<usize> {
    let mut groups = BTreeMap::new();
    for (id, entry) in entries.iter() {
        let Definition::Calculation { calc, output, group: Some((config, key)) } = entry else { continue };
        let params: BTreeMap<_, _> = config.params.iter()
            .filter(|(name, _)| name.as_str() != *key)
            .collect();
        let group = (&config.signal_type, serde_json::to_string(&params).unwrap());
        let instances = groups.entry(group).or_insert_with(Vec::<Vec<usize>>::new);
        // Each instance has room for one entry per output, even with duplicate selectors.
        let slots = match instances.iter_mut().find(|s| s[*output] == author::UNUSED) {
            Some(slots) => slots,
            None => {
                instances.push(vec![author::UNUSED; calc.outputs().len()]);
                instances.last_mut().unwrap()
            }
        };
        slots[*output] = indices[id];
    }

    let mut leads: Vec<_> = (0..order.len()).collect();
    for slots in groups.into_values().flatten() {
        let lead = *slots.iter().min().unwrap();
        let Some(Definition::Calculation { calc, .. }) = entries.get_mut(&order[lead]) else {
            unreachable!("only calculations have output groups")
        };
        calc.bind_outputs(&slots);
        for &index in &slots {
            if index != lead && index != author::UNUSED {
                entries.remove(&order[index]);
                leads[index] = lead;
            }
        }
    }
    leads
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
        let graph_id = NEXT_GRAPH_ID.fetch_add(1, Ordering::Relaxed);
        let mut definitions = BTreeMap::new();
        let mut factories = BTreeMap::new();
        for config in configs {
            let definition = registry.build(config, &mut factories)?;
            let id = match &definition {
                Definition::Signal(signal) => signal.id().clone(),
                Definition::Calculation { .. } => required_id(config)?,
            };
            if definitions.insert(id.clone(), definition).is_some() {
                return Err(BuildError::DuplicateSignal(id));
            }
        }

        // A factory can finish setting up shared inputs on a later build.
        let mut dependencies = BTreeMap::new();
        for (id, definition) in &definitions {
            let mut inputs = Vec::new();
            match definition {
                Definition::Signal(signal) => inputs.extend_from_slice(signal.dependencies()),
                Definition::Calculation { calc, .. } => calc.visit_inputs(&mut |_, id, _| inputs.push(id.clone())),
            }
            dependencies.insert(id.clone(), inputs);
        }
        for (id, deps) in &dependencies {
            for dependency in deps {
                if !dependencies.contains_key(dependency) {
                    return Err(BuildError::UnknownDependency {
                        signal: id.clone(),
                        dependency: dependency.clone(),
                    });
                }
            }
        }

        check_input_types(&definitions, &dependencies)?;
        let order = topological_order(&dependencies)?;
        let mut context = Self::build_context(&definitions, &order, Self::build_signal_indices(&order));
        let mut storage = author::Storage::new(order.len());
        let value_types = order.iter().map(|id| definitions[id].value_type()).collect();
        let leads = bind_groups(&mut definitions, &order, &context.signal_indices);
        let dependents_by_index =
            Self::build_dependents_by_index(&dependencies, &context.signal_indices, &order, &definitions);
        let subscribers = |subscribed: fn(&Definition<'_>) -> bool| {
            order.iter().enumerate().filter_map(|(i, id)| subscribed(definitions.get(id)?).then_some(i)).collect()
        };
        let always_after_packet_subscribers = subscribers(|d| matches!(d,
            Definition::Signal(s) if s.after_packet_subscribed() && !s.after_packet_only_when_updated()));
        let before_end_of_packet_subscribers = subscribers(|d| match d {
            Definition::Signal(s) => s.before_end_of_packet_subscribed(),
            Definition::Calculation { calc, .. } => calc.subscriptions().before,
        });
        let now_subscribers = subscribers(|d| match d {
            Definition::Signal(s) => s.now_subscribed(),
            Definition::Calculation { calc, .. } => calc.subscriptions().now,
        });
        let time_clock_subscribers =
            subscribers(|d| matches!(d, Definition::Signal(s) if s.time_clock_interval_ns().is_some()));
        let own_resting_order_subscribers =
            subscribers(|d| matches!(d, Definition::Signal(s) if !s.own_resting_order_subscriptions().is_empty()));
        let feed_subscriptions = Self::build_feed_subscriptions(graph_id, &definitions, &order, &leads);
        let (market_data_update_mask, market_data_update_subscribers) =
            Self::build_market_data_update_subscribers(&definitions, &order);
        let mut other_outputs = FxHashMap::default();
        let reason_words = order.iter()
            .rposition(|id| matches!(definitions.get(id), Some(Definition::Signal(_))))
            .map_or(0, |i| i / 64 + 1);
        let reasons = vec![pending::Reasons::default(); reason_words];
        let mut candle_subscribers = Vec::new();
        let nodes = order
            .iter()
            .zip(dependents_by_index)
            .enumerate()
            .map(|(index, (id, edges))| {
                let wake = Mixed::new(leads[index], edges);
                let Some(definition) = definitions.remove(id) else {
                    other_outputs.insert(index, (leads[index], wake));
                    return Box::new(()) as Box<dyn Node>;
                };
                match definition {
                    Definition::Signal(mut signal) => {
                        let after_update = signal.after_packet_subscribed() && signal.after_packet_only_when_updated();
                        signal.resolve_dependencies(&context);
                        if signal.candle_instrument().is_some() {
                            candle_subscribers.push(index);
                        }
                        for instrument in signal.own_resting_order_subscriptions() {
                            context.adjusted_books.entry(instrument.clone()).or_default().request(signal.adjusted_depth());
                        }
                        Box::new(SignalNode { signal, index, after_update, wake }) as Box<dyn Node>
                    }
                    Definition::Calculation { calc, .. } => calc.bind(index, &context, &mut storage, wake),
                }
            })
            .collect();
        storage.finish(&mut context);
        let mut runtime = Self {
            id: graph_id,
            notification_filter: None,
            nodes,
            context,
            storage,
            value_types,
            order,
            dependencies,
            always_after_packet_subscribers,
            dirty_after_packet: PendingSignals::default(),
            before_end_of_packet_subscribers,
            time_clock_subscribers,
            now_subscribers,
            candle_subscribers,
            own_resting_order_subscribers,
            feed_subscriptions,
            market_data_update_mask,
            market_data_update_subscribers,
            market_data_update_subscribers_by_feed: Vec::new(),
            pending: PendingSignals::default(),
            other_outputs,
            reasons,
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

    pub fn require_column(&self, id: &SignalId, field: &str) -> Result<usize, BuildError> {
        let index = self.signal_index(id).ok_or_else(|| BuildError::InvalidField {
            signal: Some(id.clone()), field: field.into(), message: format!("unknown signal {id}"),
        })?;
        if let ValueType::Named(ty) = self.value_types[index] && ty.column.is_none() {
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
        if !matches!(ty, ValueType::Number) {
            return Err(BuildError::InvalidField {
                signal: Some(id.clone()), field: field.into(),
                message: format!("needs number, but {id} outputs {}", ty.name()),
            });
        }
        Ok(index)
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
        let mut selected = vec![false; self.order.len()];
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
        &self.order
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
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    fn lead(&self, index: usize) -> usize {
        self.other_outputs.get(&index).map_or(index, |&(lead, _)| lead)
    }

    fn raw_instruments(&self, index: usize) -> impl Iterator<Item = &InstrumentId> {
        self.market_data_update_subscribers.iter().filter_map(move |(instrument, subs)| {
            subs.by_kind.iter().any(|list| list.binary_search(&index).is_ok()).then_some(instrument)
        })
    }

    /// Instruments that `id` or any of its transitive signal dependencies
    /// subscribe to for feed updates.
    pub fn required_instruments_for(&self, id: &SignalId) -> BTreeSet<InstrumentId> {
        let mut instruments = BTreeSet::new();
        let Some(root_index) = self.signal_index(id) else {
            return instruments;
        };
        let mut visited = vec![false; self.nodes.len()];
        let mut stack = vec![root_index];
        visited[root_index] = true;
        while let Some(index) = stack.pop() {
            let index = self.lead(index);
            let signal_id = &self.order[index];
            instruments.extend(self.raw_instruments(index).cloned());
            for (instrument, subs) in &self.feed_subscriptions {
                if subs.contains_subscriber(signal_id) {
                    instruments.insert(instrument.clone());
                }
            }
            for dependency in &self.dependencies[signal_id] {
                let dep_index = self.context.signal_indices[dependency];
                if !visited[dep_index] {
                    visited[dep_index] = true;
                    stack.push(dep_index);
                }
            }
        }
        instruments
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
        if self.always_after_packet_subscribers.is_empty() && self.dirty_after_packet.is_empty() {
            return;
        }
        #[cfg(feature = "profiling")]
        let start = self.profile.enabled().then(Instant::now);
        self.dispatch(Phase::AfterPacket, notifications);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.profile.record_after_packet(start.elapsed());
        }
    }

    pub fn on_before_end_of_packet(&mut self) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.on_before_end_of_packet_into(&mut notifications);
        notifications
    }

    pub fn on_before_end_of_packet_into(&mut self, notifications: &mut Vec<SignalNotification>) {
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
        if now_ns == self.context.now_ns() {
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
        let mut instruments = self
            .own_resting_order_subscribers
            .iter()
            .flat_map(|index| {
                self.nodes[*index].signal().unwrap().own_resting_order_subscriptions()
            })
            .cloned()
            .collect::<Vec<_>>();
        instruments.sort();
        instruments.dedup();
        instruments
    }

    /// Updates this strategy's orders the venue's book shows on `instrument`
    /// in the signal context without notifying subscribers. Used right before
    /// applying a market data packet that updates `instrument`'s book so book
    /// signals recompute once against the new book instead of propagating
    /// against the stale book and then a second time on the packet.
    ///
    /// Callers must only use this when a book update for `instrument` is about
    /// to run; every signal subscribed to `instrument`'s own resting orders
    /// must also subscribe to `instrument`'s book updates so it observes the
    /// staged orders on that book update.
    pub fn set_own_resting_orders_without_notify(
        &mut self,
        instrument: &InstrumentId,
        orders: OwnRestingOrders,
    ) -> bool {
        debug_assert!(
            self.own_resting_order_subscribers.iter().all(|index| {
                let signal = self.nodes[*index].signal().unwrap();
                !signal.own_resting_order_subscriptions().contains(instrument)
                    || signal.book_update_subscriptions().contains(instrument)
            }),
            "set_own_resting_orders_without_notify requires every own_resting_order_subscriptions subscriber for {instrument} to also subscribe to book_update_subscriptions"
        );
        self.context.set_own_resting_orders(instrument, orders)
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
        self.dispatch(Phase::OwnOrders(instrument), &mut notifications);
        notifications
    }

    /// A time-clock tick at `now_ns` on which the clocks with
    /// `intervals_ns` fire. Only the subscribers to one of those intervals
    /// get `on_time_clock`; the rest are not called.
    pub fn on_time_clock(&mut self, now_ns: u64, intervals_ns: &[u64]) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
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

    fn build_dependents_by_index(
        dependencies: &BTreeMap<SignalId, Vec<SignalId>>,
        signal_indices: &SignalIndices,
        order: &[SignalId],
        definitions: &BTreeMap<SignalId, Definition<'_>>,
    ) -> Vec<Vec<Edge>> {
        let mut by_source = (0..order.len())
            .map(|_| Vec::<Edge>::new())
            .collect::<Vec<_>>();
        // Visiting dependents in order keeps each word together. Repeated edges
        // set the same bit, so they schedule just one callback.
        for (index, id) in order.iter().enumerate() {
            let word = index / 64;
            let bit = 1u64 << (index % 64);
            let Some(definition) = definitions.get(id) else { continue };
            let split = match definition {
                Definition::Signal(_) => bit,
                Definition::Calculation { calc, .. } if calc.subscriptions().change => 0,
                _ => continue,
            };
            for dependency in &dependencies[id] {
                let masks = &mut by_source[signal_indices[dependency]];
                if let Some(last) = masks.last_mut()
                    && last.word == word
                {
                    last.all |= bit;
                    last.split |= split;
                } else {
                    masks.push(Edge { word, all: bit, split });
                }
            }
        }
        by_source
    }

    fn build_feed_subscriptions(
        graph_id: u64,
        definitions: &BTreeMap<SignalId, Definition<'_>>,
        order: &[SignalId],
        leads: &[usize],
    ) -> BTreeMap<InstrumentId, FeedSubscriptions> {
        let mut subscriptions = BTreeMap::new();
        for (id, &index) in order.iter().zip(leads) {
            let (books, trades, scalars) = match &definitions[&order[index]] {
                Definition::Signal(signal) => (
                    signal.book_update_subscriptions(),
                    signal.trade_update_subscriptions(),
                    signal.scalar_update_subscriptions(),
                ),
                Definition::Calculation { calc, .. } => {
                    let subs = calc.subscriptions();
                    (
                        subs.book.map_or(&[][..], std::slice::from_ref),
                        subs.trade.map_or(&[][..], std::slice::from_ref),
                        &[][..],
                    )
                }
            };
            for instrument in books {
                subscriptions
                    .entry(instrument.clone())
                    .or_insert_with(FeedSubscriptions::new)
                    .subscribe_book_updates_with_index(graph_id, id.clone(), index);
            }
            for instrument in trades {
                subscriptions
                    .entry(instrument.clone())
                    .or_insert_with(FeedSubscriptions::new)
                    .subscribe_trade_updates_with_index(graph_id, id.clone(), index);
            }
            for instrument in scalars {
                subscriptions
                    .entry(instrument.clone())
                    .or_insert_with(FeedSubscriptions::new)
                    .subscribe_scalar_updates(id.clone());
            }
        }
        subscriptions
    }

    fn build_market_data_update_subscribers(
        definitions: &BTreeMap<SignalId, Definition<'_>>,
        order: &[SignalId],
    ) -> (u8, FxHashMap<InstrumentId, MarketDataInstrumentSubscribers>) {
        let mut global_mask = 0u8;
        let mut grouped: FxHashMap<InstrumentId, (u8, [Vec<usize>; 8])> = FxHashMap::default();
        for (index, id) in order.iter().enumerate() {
            let Some(definition) = definitions.get(id) else { continue };
            let (subs, filter) = match definition {
                Definition::Signal(signal) => (
                    signal.market_data_update_subscriptions(),
                    signal.market_data_update_filter(),
                ),
                Definition::Calculation { calc, .. } => {
                    let Some((instrument, filter)) = calc.subscriptions().market_data else {
                        continue;
                    };
                    (std::slice::from_ref(instrument), filter)
                }
            };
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

    fn build_context(
        definitions: &BTreeMap<SignalId, Definition<'_>>,
        order: &[SignalId],
        signal_indices: SignalIndices,
    ) -> SignalContext {
        let snapshots = order
            .iter()
            .map(|id| match &definitions[id] {
                Definition::Signal(signal) => signal.snapshot(),
                Definition::Calculation { calc, output, .. } => {
                    let spec = &calc.outputs()[*output];
                    let value = match spec.value {
                        ValueType::Named(ty) => SignalValue::Text(ty.name.into()),
                        _ => SignalValue::default(),
                    };
                    SignalSnapshot { value, is_valid: false }
                }
            })
            .collect();
        SignalContext::new(signal_indices, snapshots)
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
    config.id.clone().ok_or_else(|| BuildError::missing(config, "id"))
}

fn required_signal_type(config: &SignalConfig) -> Result<&str, BuildError> {
    config.signal_type.as_deref().ok_or_else(|| BuildError::missing(config, "type"))
}

fn required_param<'a>(config: &'a SignalConfig, field: &str) -> Result<&'a Value, BuildError> {
    config.params.get(field).ok_or_else(|| BuildError::missing(config, field))
}

pub fn required_string_param(config: &SignalConfig, field: &str) -> Result<String, BuildError> {
    required_param(config, field)?.as_str().map(str::to_owned)
        .ok_or_else(|| BuildError::invalid(config, field, "must be a string"))
}

pub fn required_f64_param(config: &SignalConfig, field: &str) -> Result<f64, BuildError> {
    optional_f64_param(config, field)?.ok_or_else(|| BuildError::missing(config, field))
}

pub fn optional_f64_param(config: &SignalConfig, field: &str) -> Result<Option<f64>, BuildError> {
    config.params.get(field).map(|v| {
        v.as_f64().ok_or_else(|| BuildError::invalid(config, field, "must be a number"))
    }).transpose()
}

pub fn optional_bool_param(
    config: &SignalConfig,
    field: &str,
    default: bool,
) -> Result<bool, BuildError> {
    let Some(value) = config.params.get(field) else { return Ok(default) };
    value.as_bool().ok_or_else(|| BuildError::invalid(config, field, "must be a boolean"))
}

fn usize_param(config: &SignalConfig, field: &str) -> Result<Option<usize>, BuildError> {
    config.params.get(field).map(|v| {
        <usize as params::Param>::parse(v)
            .ok_or_else(|| BuildError::invalid(config, field, "must be a non-negative integer"))
    }).transpose()
}

pub fn optional_usize_param(
    config: &SignalConfig,
    field: &str,
    default: usize,
) -> Result<usize, BuildError> {
    Ok(usize_param(config, field)?.unwrap_or(default))
}

pub fn required_usize_param(config: &SignalConfig, field: &str) -> Result<usize, BuildError> {
    usize_param(config, field)?.ok_or_else(|| BuildError::missing(config, field))
}

fn required_array<'a>(config: &'a SignalConfig, field: &str) -> Result<&'a [Value], BuildError> {
    required_param(config, field)?.as_array().map(Vec::as_slice)
        .ok_or_else(|| BuildError::invalid(config, field, "must be an array"))
}

pub fn required_f64_array_param(config: &SignalConfig, field: &str) -> Result<Vec<f64>, BuildError> {
    required_array(config, field)?.iter().map(|v| {
        v.as_f64().ok_or_else(|| BuildError::invalid(config, field, "array values must be numbers"))
    }).collect()
}

pub fn required_signal_id_array_param(
    config: &SignalConfig,
    field: &str,
) -> Result<Vec<SignalId>, BuildError> {
    required_array(config, field)?.iter().map(|v| {
        v.as_str().map(SignalId::from)
            .ok_or_else(|| BuildError::invalid(config, field, "array values must be signal id strings"))
    }).collect()
}

pub fn required_signal_id_param(config: &SignalConfig, field: &str) -> Result<SignalId, BuildError> {
    required_param(config, field)?.as_str().map(SignalId::from)
        .ok_or_else(|| BuildError::invalid(config, field, "must be a signal id string"))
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
