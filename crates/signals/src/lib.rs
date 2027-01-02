//! Runtime support for signal dependency graphs.
//!
//! Signals can subscribe to feed-level book/trade updates and can also depend
//! on other signals. The runtime invokes callbacks in topological order so
//! downstream signals observe upstream changes in the same packet.
//!
//! An impulse is a signal whose value is meaningful only within the market data
//! packet that produced it. Impulse signals typically set a non-zero value from
//! a feed callback and schedule `#[on(after_packet)]` to reset themselves
//! after downstream readers have observed it.
//! Signals that need final packet values before after-packet cleanup subscribe
//! to `#[on(before_end_of_packet)]`, which runs after packet feed callbacks and
//! before `#[on(after_packet)]`.

extern crate self as monte_signals;

use monte_config::SignalConfig;
use monte_core::{Candle, InstrumentId, SignalId};
use monte_feed::{
    Feed, FeedBookUpdate, FeedMultiLevelBookUpdate, FeedScalarUpdate, FeedTradeUpdate,
    MarketDataUpdate,
};
#[cfg(test)]
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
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
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct Ports<'a> { input: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(startup, now)]
///     fn start(&mut self, io: Ports<'_>) { io.out.write(0.); }
///     #[on(change, ignore_cleanup)]
///     fn update(&mut self, io: Ports<'_>) { io.out.write_or_invalidate(io.input.get()); }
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
///     #[on(change, ignore_cleanup)]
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
///     #[on(clock(interval))]
///     fn update(&mut self, io: Ports<'_>) { io.out.write(1.); }
///     #[on(clock_reset)]
///     fn reset(&mut self, io: Ports<'_>) { io.out.write(0.); }
/// }
/// ```
/// ```
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Gated;
/// #[derive(Io)] struct GatedIo<'a> { clock: Option<Input<'a, f64>>, out: Output<'a, f64> }
/// #[signal(name = "Gated")]
/// impl Gated {
///     #[on(startup, change, cleanup, gate = clock)]
///     fn read(&mut self, io: GatedIo<'_>) { io.out.write(1.0); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct BadIo<'a> { clock: Input<'a, String>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(change, cleanup, gate = clock)]
///     fn read(&mut self, io: BadIo<'_>) { io.out.write(1.0); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct BadIo<'a> { clock: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(change, cleanup, gate = clokc)]
///     fn read(&mut self, io: BadIo<'_>) { io.out.write(1.0); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct BadIo<'a> { clock: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(change, cleanup, now, gate = clock)]
///     fn read(&mut self, io: BadIo<'_>) { io.out.write(1.0); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct BadIo<'a> { clock: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(now, gate = clock)]
///     fn read(&mut self, io: BadIo<'_>) { io.out.write(1.0); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct BadIo<'a> { clock: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad", pure)]
/// impl Bad {
///     #[on(change, cleanup, gate = clock)]
///     fn read(&mut self, io: BadIo<'_>) { io.out.write(1.0); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct BadIo<'a> { clock: Input<'a, f64>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(change, gate = clock)]
///     fn read(&mut self, io: BadIo<'_>) { io.out.write(1.0); }
///     #[on(cleanup)]
///     fn reset(&mut self, io: BadIo<'_>) { io.out.write(0.0); }
/// }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Io)] struct Ports<'a, const N: usize> { out: Output<'a, f64> }
/// ```
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Default)] struct Bad;
/// #[derive(Io)] struct Ports<'a> { reset: ClockReset<'a>, out: Output<'a, f64> }
/// #[signal(name = "Bad")]
/// impl Bad {
///     #[on(now)]
///     fn sample(&mut self, io: Ports<'_>) { io.reset.schedule(); io.out.write(1.); }
/// }
/// ```
pub mod prelude {
    pub use crate::author::{
        AfterPacket, BookPricing, ClockReset, Input, Inputs, Now, Output, OwnOrders, PortValue,
        Setup, SignalConfig, Value,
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

use nodes::{Definition, Edge, Event, Route, add_bit};
use run::Engine;

use author::PortType;
use author::{Io, Ports};
pub use context::ValueType;
use context::{SignalContext, SignalIndices};
pub use context::{SignalValue, ValueRef};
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
    MarketDataCountsSignal, MicropriceSignal, MidpointSignal, NowSignal, OfiAddSignal,
    OfiCancelSignal, OfiNetSignal, PriceForNotionalSignal, PriceForRestingQuantitySignal,
    PriceForSizeSignal, RealizedApySignal, RollingWindowSignal, RunningStatsSignal,
    SignedPowerNotionalImpulseSignal, TimeClockSignal, TimeLagSignal, TimeToExpirySignal,
    ToNumberSignal, TradeImpactBpsImpulseSignal, TradePacketSignal, TradeSignal,
    TreeEnsembleSignal, VolumeClockedEmaSignal, WeightedEmaSignal, WindowLatestSignal,
    WindowMedianSignal, WindowQ25Signal, WindowQ75Signal, WindowRankSignal,
};
pub use signals::{Hold, PreviousPacket};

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

impl Default for BookReach {
    fn default() -> Self {
        Self::BEST
    }
}

/// Bitmask of [`monte_feed::MarketDataUpdatePayload`] kinds a signal wants
/// delivered to a `#[on(market_data(...))]` handler.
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
    /// The input that must be on for a change to reach the signal.
    const GATE: Option<&'static str> = None;
    const CALLBACKS: &'static [nodes::Callback];
    fn build(setup: &author::Setup<'_>) -> Result<Self, BuildError>;
    fn schema() -> author::SignalSchema;
    fn subscriptions(&self) -> author::Subscriptions;
}

#[derive(Clone)]
struct Constructor {
    build: fn(&SignalConfig) -> Result<Definition, BuildError>,
    schema: author::SignalSchema,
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
        registry.register_signal::<PriceForSizeSignal>();
        registry.register_signal::<PriceForNotionalSignal>();
        registry.register_signal::<PriceForRestingQuantitySignal>();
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
            Constructor {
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
        let signals = self.constructors.values().map(|c| &c.schema).collect();
        Dump {
            signals,
            custom_types: self.custom_types.keys().copied().collect(),
        }
    }

    fn build(&self, config: &SignalConfig) -> Result<Definition, BuildError> {
        let ty = config
            .signal_type
            .as_deref()
            .ok_or_else(|| BuildError::missing(config, "type"))?;
        let constructor = self
            .constructors
            .get(ty)
            .ok_or_else(|| BuildError::UnknownSignalType(ty.to_owned()))?;
        constructor.schema.check_keys(config)?;
        (constructor.build)(config)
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
    producers: Vec<usize>,
    subscriptions: Vec<author::Subscriptions>,
    pure: Vec<bool>,
    dependencies: Vec<Vec<usize>>,
    before: Vec<Edge>,
    clocks: BTreeMap<u64, Vec<Edge>>,
    now: Vec<Edge>,
    candles: BTreeMap<InstrumentId, Vec<Edge>>,
    own_resting_order_subscribers: BTreeMap<InstrumentId, Vec<Edge>>,
    feed_slots: BTreeMap<InstrumentId, usize>,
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
            .field("feed_slots", &self.feed_slots)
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
        for config in configs {
            let id = config
                .id
                .as_ref()
                .ok_or_else(|| BuildError::missing(config, "id"))?;
            if id.as_str().trim().is_empty() {
                return Err(BuildError::invalid(config, "id", "must not be blank"));
            }
            let definition = registry.build(config)?;
            if definitions.insert(id, definition).is_some() {
                return Err(BuildError::DuplicateSignal(id.clone()));
            }
        }

        // Outputs occupy consecutive slots in declaration order.
        let mut references = BTreeMap::new();
        let mut ports = BTreeMap::new();
        for (index, (&id, definition)) in definitions.iter().enumerate() {
            let specs = &definition.outputs;
            let mut outputs = Vec::with_capacity(specs.len());
            for port in specs {
                let reference = if specs.len() == 1 {
                    id.clone()
                } else {
                    SignalId::from(format!("{id}.{}", port.key))
                };
                let ty = port.value;
                if references.insert(reference.clone(), (index, ty)).is_some() {
                    return Err(BuildError::DuplicateSignal(reference));
                }
                outputs.push(reference);
            }
            ports.insert(id, outputs);
        }

        let order = order_signals(&definitions, &references)?;
        let mut outputs = Vec::with_capacity(references.len());
        let mut producers = Vec::with_capacity(references.len());
        let mut value_types = Vec::with_capacity(references.len());
        for (index, id) in order.iter().enumerate() {
            let specs = &definitions[id].outputs;
            outputs.extend(ports.remove(id).unwrap());
            for port in specs {
                producers.push(index);
                value_types.push(port.value);
            }
        }
        let mut context = SignalContext::new(Self::build_signal_indices(&outputs));
        let mut is_clock = vec![false; outputs.len()];
        for clock in definitions.values().filter_map(|d| d.gate.as_ref()) {
            is_clock[context.signal_indices[clock]] = true;
        }
        // Each clock's gate, by output slot: its bit and the callbacks it controls.
        let mut gates = BTreeMap::new();
        let mut count = 0;
        let mut slots = 0..;
        for id in &order {
            let definition = definitions.get_mut(id).unwrap();
            let subs = &mut definition.subs;
            let callbacks: Vec<_> = (definition.callbacks.iter())
                .filter(|callback| callback.routes.iter().any(|&r| subs.active(r)))
                .collect();
            // A signal's callbacks share a word, so its outputs have the same local readers in each.
            if count % 64 + callbacks.len() > 64 {
                count = count.next_multiple_of(64);
            }
            subs.callbacks = (count..).zip(callbacks).collect();
            count += subs.callbacks.len();
            for slot in slots.by_ref().take(definition.outputs.len()) {
                if is_clock[slot] {
                    gates.insert(slot, (count, Vec::new()));
                    count += 1;
                }
            }
        }
        assert!(u32::try_from(count).is_ok(), "too many signal callbacks");
        let mut dependencies = Vec::with_capacity(order.len());
        let mut dependents = Vec::new();
        dependents.resize_with(outputs.len(), Vec::new);
        let mut open = vec![u64::MAX; count.div_ceil(64)];
        for (&clock, (bit, _)) in &gates {
            add_bit(&mut dependents[clock], *bit);
        }
        // Visiting readers in order keeps each word together. Repeated inputs set one bit.
        for id in &order {
            let definition = &definitions[id];
            let subs = &definition.subs;
            let mut slots = Vec::with_capacity(definition.inputs.len());
            for (_, dep, _) in definition.inputs() {
                slots.push(context.signal_indices[dep]);
            }
            if let Some(change) = subs.bit(Route::Change) {
                for &slot in &slots {
                    add_bit(&mut dependents[slot], change);
                }
                if let Some(clock) = &definition.gate {
                    let clock = context.signal_indices[clock];
                    add_bit(&mut gates.get_mut(&clock).unwrap().1, change);
                    open[change / 64] &= !data::bit(change);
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
        let mut feeds: BTreeMap<InstrumentId, FeedMasks> = BTreeMap::new();
        let mut market_data_update_mask = 0;
        let mut next_slot = 0;
        let mut nodes = nodes::Nodes::new(count);
        let mut arena = data::Arena::default();
        let mut subscriptions = Vec::with_capacity(order.len());
        let mut pure = Vec::with_capacity(order.len());
        for id in &order {
            let definition = definitions.remove(id).unwrap();
            let subs = definition.subs;
            let first = next_slot;
            next_slot += definition.outputs.len();
            let mut wiring = nodes::Wiring {
                subs: &subs,
                context: &mut context,
                offsets: &data.offsets,
                inputs: &definition.inputs,
                outputs: &definition.outputs,
                first,
                readers: &dependents[first..next_slot],
                edges: &mut nodes.edges,
                word: subs.callbacks.first().map_or(0, |&(i, _)| i / 64),
            };
            let node = (definition.install)(&mut wiring, &mut arena);
            for instrument in subs.feeds() {
                feeds.entry(instrument.clone()).or_default();
            }
            for &(i, callback) in &subs.callbacks {
                nodes.handlers[i / 64][i % 64] = callback.handler;
                nodes.offsets[i / 64][i % 64] = node;
                if let Some(cleanup) = callback.cleanup {
                    nodes.cleanup[i / 64][i % 64] = cleanup;
                }
                #[cfg(feature = "profiling")]
                {
                    nodes.profile[i] = Some((subscriptions.len(), callback.routes[0]));
                }
                for &route in callback.routes.iter().filter(|&&r| subs.active(r)) {
                    match route {
                        Route::Startup => add_bit(&mut startup, i),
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
                                if subs.bit(Route::Book).is_none()
                                    || !subs.book.contains(instrument)
                                {
                                    return Err(BuildError::InvalidField {
                                        signal: Some(id.clone()),
                                        field: "own_orders".into(),
                                        message: format!("requires a book handler on {instrument}"),
                                    });
                                }
                                add_bit(
                                    own_resting_order_subscribers
                                        .entry(instrument.clone())
                                        .or_default(),
                                    i,
                                );
                            }
                        }
                        Route::Book | Route::MultiBook => {
                            for instrument in &subs.book {
                                let masks = feeds.get_mut(instrument).unwrap();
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
                                add_bit(&mut feeds.get_mut(instrument).unwrap().trade, i);
                            }
                        }
                        Route::Scalar => {
                            for instrument in &subs.scalar {
                                add_bit(&mut feeds.get_mut(instrument).unwrap().scalar, i);
                            }
                        }
                        Route::MarketData => {
                            let (instruments, filter) = subs.market_data.as_ref().unwrap();
                            market_data_update_mask |= filter.bits();
                            for instrument in instruments {
                                let masks = feeds.get_mut(instrument).unwrap();
                                for (kind, mask) in masks.raw.iter_mut().enumerate() {
                                    if filter.contains_kind_index(kind) {
                                        add_bit(mask, i);
                                    }
                                }
                            }
                        }
                        Route::Change | Route::AfterPacket | Route::ClockReset => {}
                    }
                }
            }
            subscriptions.push(subs);
            pure.push(definition.pure);
        }
        for (slot, (i, readers)) in gates {
            assert!(matches!(data.types[slot], PortType::Number));
            let node = arena.push(nodes::ClockGate {
                clock: data.offsets[slot],
                readers: nodes::store(&mut nodes.edges, &readers),
                open: false,
            });
            nodes.handlers[i / 64][i % 64] = nodes::clock_gate;
            nodes.cleanup[i / 64][i % 64] = nodes::clock_gate;
            nodes.offsets[i / 64][i % 64] = node;
        }
        let (feed_slots, feed_masks) = feeds
            .into_iter()
            .enumerate()
            .map(|(slot, (instrument, masks))| ((instrument, slot), masks))
            .unzip();
        let mut engine = Engine::new(arena, nodes, data, context, order, outputs, open);
        engine.start(&startup);
        Ok(Self {
            id: graph_id,
            event_scopes: None,
            engine,
            subscriptions,
            pure,
            dependencies,
            before,
            clocks,
            now,
            candles,
            own_resting_order_subscribers,
            feed_slots,
            feed_masks,
            market_data_update_mask,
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
    pub fn output_source(&self, slot: usize) -> (&SignalId, Option<&str>) {
        let node = &self.engine.order[self.producers[slot]];
        let name = self.engine.outputs[slot].as_str()[node.as_str().len()..].strip_prefix('.');
        (node, name)
    }

    pub fn require_signal(&self, id: &SignalId, field: &str) -> Result<usize, BuildError> {
        self.signal_index(id)
            .ok_or_else(|| BuildError::InvalidField {
                signal: None,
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
                signal: None,
                field: field.into(),
                message: format!(
                    "{id} outputs {}, which has no column representation",
                    ty.name
                ),
            });
        }
        Ok(index)
    }

    pub fn require_number(&self, id: &SignalId, field: &str) -> Result<usize, BuildError> {
        let index = self.require_column(id, field)?;
        let ty = self.engine.data.types[index];
        if !matches!(ty, PortType::Number | PortType::Integer) {
            return Err(BuildError::InvalidField {
                signal: None,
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

    /// Instruments read by the graph, in sorted instrument ID order.
    pub fn subscribed_instruments(&self) -> Vec<InstrumentId> {
        self.feed_slots.keys().cloned().collect()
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
        let handle = self
            .feed_slots
            .get(feed.instrument())
            .map(|&slot| (self.id, slot));
        feed.set_graph_slot(handle);
    }

    fn feed_slot(&self, feed: &Feed) -> Option<usize> {
        let (graph, slot) = feed.graph_slot()?;
        if graph == self.id {
            Some(slot)
        } else {
            self.feed_slots.get(feed.instrument()).copied()
        }
    }

    pub fn scalar_only(&self, feed: &Feed) -> bool {
        self.feed_slot(feed).is_some_and(|slot| {
            let masks = &self.feed_masks[slot];
            !masks.scalar.is_empty()
                && masks.book.is_empty()
                && masks.books.is_empty()
                && masks.trade.is_empty()
        })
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
        if let Some(slot) = self.feed_slot(event.feed) {
            self.engine.event(
                Event::Book(event),
                &self.feed_masks[slot].book,
                notifications,
            );
        }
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
        if let Some(slot) = self.feed_slot(event.feed)
            && !self.feed_masks[slot].books.is_empty()
        {
            self.engine.event(
                Event::Books {
                    batch: event,
                    last: &event.as_book_update(),
                },
                &self.feed_masks[slot].books,
                notifications,
            );
        }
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
        if let Some(slot) = self.feed_slot(event.feed) {
            self.engine.event(
                Event::Trade(event),
                &self.feed_masks[slot].trade,
                notifications,
            );
        }
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.engine.profile.record_trade_update(start.elapsed());
        }
    }

    pub fn has_market_data_update_subscribers(&self, instrument: &InstrumentId) -> bool {
        self.feed_slots.get(instrument).is_some_and(|&slot| {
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
        let slot = match feed.and_then(Feed::graph_slot) {
            Some((graph, slot)) if graph == self.id => slot,
            _ => *self.feed_slots.get(&event.header.instrument)?,
        };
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
        if let Some(slot) = self.feed_slot(event.feed) {
            self.engine.event(
                Event::Scalar(event),
                &self.feed_masks[slot].scalar,
                &mut notifications,
            );
        }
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
        self.on_before_end_of_packet_into(&mut notifications);
        notifications
    }

    pub fn on_before_end_of_packet_into(&mut self, notifications: &mut Vec<SignalNotification>) {
        debug_assert!(
            self.engine
                .packet_plan
                .as_ref()
                .is_none_or(|plan| !plan.batching)
        );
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
        let previous = self.engine.context.now_ns();
        self.engine.context.set_now_ns(now_ns);
        if self.now.is_empty() {
            return;
        }
        let advances = match &mut self.event_scopes {
            Some(scopes) => scopes.advance(now_ns),
            None => now_ns != previous,
        };
        if advances {
            self.now_event(notifications);
        }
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
    /// Callers must only use this when a book update for `instrument` is about
    /// to run. Every signal that reads our orders on `instrument` also handles
    /// its book updates, so it sees the new orders on that update.
    pub fn set_own_resting_orders_without_notify(
        &mut self,
        instrument: &InstrumentId,
        orders: OwnRestingOrders,
    ) -> bool {
        self.engine
            .context
            .set_own_resting_orders(instrument, orders)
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
        let mut notifications = Vec::new();
        self.orders_event(instrument, feed, &mut notifications);
        notifications
    }

    pub fn book_reads(&self) -> impl Iterator<Item = (&SignalId, &[InstrumentId], BookReach)> {
        self.engine.order.iter().enumerate().filter_map(|(i, id)| {
            let subs = &self.subscriptions[i];
            (!subs.book.is_empty()).then_some((id, subs.book.as_slice(), subs.book_reach))
        })
    }

    pub fn clock_intervals_ns(&self) -> impl Iterator<Item = u64> + '_ {
        self.clocks.keys().copied()
    }

    /// Advance time to `now_ns` and run `#[on(clock(...))]` handlers
    /// subscribed to the intervals in `intervals_ns`.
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
                // Without a signal, the field belongs to whoever holds the graph.
                if let Some(id) = signal {
                    write!(f, "signal {id} ")?;
                }
                write!(f, "invalid field {field}: {message}")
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

fn order_signals(
    definitions: &BTreeMap<&SignalId, Definition>,
    references: &BTreeMap<SignalId, (usize, PortType)>,
) -> Result<Vec<SignalId>, BuildError> {
    let ids: Vec<_> = definitions.keys().copied().collect();
    let mut parents = vec![Vec::new(); ids.len()];
    for (index, (&id, definition)) in definitions.iter().enumerate() {
        for (field, dep, expected) in definition.inputs() {
            let message = match references.get(dep) {
                Some((_, actual)) if expected.id() != actual.id() => {
                    let mut message = format!(
                        "needs {}, but {dep} outputs {}",
                        expected.name(),
                        actual.name()
                    );
                    if matches!((expected, actual), (PortType::Number, PortType::Integer)) {
                        message.push_str("; use ToNumber to convert it");
                    }
                    message
                }
                Some(&(source, _)) => {
                    parents[index].push(source);
                    continue;
                }
                None => unknown_reference(dep, ids.iter().copied(), references.keys()),
            };
            return Err(BuildError::InvalidField {
                signal: Some(id.clone()),
                field: field.into(),
                message,
            });
        }
    }
    let names = |indices: Vec<usize>| indices.into_iter().map(|i| ids[i].clone()).collect();
    topological_order(&parents)
        .map(names)
        .map_err(|cycle| BuildError::DependencyCycle(names(cycle)))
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

    pub(crate) fn validity_clock_inputs() -> Vec<SignalConfig> {
        vec![
            signal_config(
                "Midpoint:a",
                "Midpoint",
                vec![("instrument", Value::String("EX.B".to_owned()))],
            ),
            signal_config("trade", "Trade", vec![("instrument", "EX.A".into())]),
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
                    ("condition", Value::String("trade.quantity".to_owned())),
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
mod gate_tests;
#[cfg(test)]
mod tests;
