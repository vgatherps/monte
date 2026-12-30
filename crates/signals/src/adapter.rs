//! Present just the declared inputs to a Signal callback. Its return value
//! decides whether to publish, including repeated values from impulse signals.
use super::*;
use crate::author::{Kind, Output, Spec, Subscriptions};
use crate::book_pricing::{BookPricingCache, BookWithoutOwn};
use crate::nodes::{Callback, Hot, Out};
use monte_core::Side;

/// A signal's read of another signal: the dependency's id and, once the graph
/// is built, its index in the `SignalContext`. Reading through the index costs
/// a `Vec` access instead of an id lookup, which matters because ids sharing
/// long prefixes (`Expression:...`) make each map comparison a long `memcmp`.
#[derive(Clone, Debug)]
pub struct Dependency {
    id: SignalId,
    index: usize,
}

impl Dependency {
    pub fn new(id: SignalId) -> Self {
        Self {
            id,
            index: usize::MAX,
        }
    }

    pub fn id(&self) -> &SignalId {
        &self.id
    }

    /// Panics if `ctx` has no signal with this id. The graph checks that every
    /// dependency exists before it resolves any.
    pub fn resolve(&mut self, ctx: &SignalContext) {
        self.index = ctx
            .signal_index(&self.id)
            .unwrap_or_else(|| panic!("dependency {:?} is not in the signal graph", self.id));
    }
}

struct Input {
    id: SignalId,
    address: crate::author::Address,
    ty: ValueType,
    snapshot: SignalSnapshot,
}

pub struct SignalContext<'a> {
    services: &'a context::SignalContext,
    inputs: &'a [Input],
    propagation: u64,
}

impl std::ops::Deref for SignalContext<'_> {
    type Target = context::SignalContext;
    fn deref(&self) -> &Self::Target {
        self.services
    }
}

impl<'a> SignalContext<'a> {
    #[cfg(test)]
    pub(crate) fn empty(services: &'a context::SignalContext) -> Self {
        Self {
            services,
            inputs: &[],
            propagation: 0,
        }
    }

    pub fn propagation_id(&self) -> u64 {
        self.propagation
    }
    pub fn signal_index(&self, id: &SignalId) -> Option<usize> {
        self.inputs.iter().position(|input| input.id == *id)
    }
    pub fn snapshot(&self, id: &SignalId) -> Option<&SignalSnapshot> {
        self.snapshot_by_index(self.signal_index(id)?)
    }
    pub fn snapshot_by_index(&self, index: usize) -> Option<&SignalSnapshot> {
        self.inputs.get(index).map(|i| &i.snapshot)
    }
    pub fn value_type_by_index(&self, index: usize) -> Option<ValueType> {
        self.inputs.get(index).map(|i| i.ty)
    }
    pub fn dependency_value_type(&self, dependency: &Dependency) -> ValueType {
        self.inputs[dependency.index].ty
    }
    pub fn dependency_snapshot(&self, dependency: &Dependency) -> &SignalSnapshot {
        &self.inputs[dependency.index].snapshot
    }
    pub(crate) fn numeric_or_nan(&self, dependency: &Dependency) -> f64 {
        self.valid_number(dependency).unwrap_or(f64::NAN)
    }
    pub fn dependency_is_valid(&self, dependency: &Dependency) -> bool {
        self.dependency_snapshot(dependency).is_valid
    }

    /// The dependency's numeric value if it is valid, else `None`.
    pub fn valid_number(&self, dependency: &Dependency) -> Option<f64> {
        let snapshot = self.dependency_snapshot(dependency);
        snapshot.is_valid.then(|| snapshot.value.as_f64()).flatten()
    }

    /// The dependency's numeric value if it is valid and finite, else `None`.
    pub fn valid_finite_number(&self, dependency: &Dependency) -> Option<f64> {
        let value = self.numeric_or_nan(dependency);
        value.is_finite().then_some(value)
    }

    pub fn number(&self, id: &SignalId) -> Option<f64> {
        self.snapshot(id)
            .and_then(|snapshot| snapshot.value.as_f64())
    }

    pub fn is_valid(&self, id: &SignalId) -> bool {
        self.snapshot(id)
            .map(|snapshot| snapshot.is_valid)
            .unwrap_or(false)
    }
    /// Prices `feed`'s book through the cache its signals share.
    pub(crate) fn price_book(
        &self,
        feed: &Feed,
        price: impl FnOnce(&mut BookPricingCache, &Feed) -> Option<f64>,
    ) -> Option<f64> {
        price(&mut self.book_pricing_cache.borrow_mut(), feed)
    }

    /// The same for `feed`'s book without `own`, this strategy's orders in it.
    pub(crate) fn price_adjusted_book(
        &self,
        feed: &Feed,
        own: &OwnRestingOrders,
        price: impl FnOnce(&mut BookPricingCache, &BookWithoutOwn) -> Option<f64>,
    ) -> Option<f64> {
        let book = BookWithoutOwn { feed, own };
        price(&mut self.adjusted_pricing_cache.borrow_mut(), &book)
    }

    pub fn price_for_size(
        &self,
        feed: &Feed,
        side: Side,
        target_qty: f64,
        invalid_if_out_of_size: bool,
        max_depth_bps: Option<f64>,
    ) -> Option<f64> {
        self.book_pricing_cache.borrow_mut().price_for_size(
            feed,
            side,
            target_qty,
            invalid_if_out_of_size,
            max_depth_bps,
        )
    }

    pub fn price_for_notional(
        &self,
        feed: &Feed,
        side: Side,
        target_notional: f64,
        invalid_if_out_of_size: bool,
        max_depth_bps: Option<f64>,
    ) -> Option<f64> {
        self.book_pricing_cache.borrow_mut().price_for_notional(
            feed,
            side,
            target_notional,
            invalid_if_out_of_size,
            max_depth_bps,
        )
    }

    pub fn resting_quantity(&self, feed: &Feed, side: Side, levels: usize) -> Option<f64> {
        self.book_pricing_cache
            .borrow_mut()
            .resting_quantity(feed, side, levels)
    }

    pub fn price_for_resting_quantity(
        &self,
        feed: &Feed,
        resting_side: Side,
        levels: usize,
        max_size: Option<f64>,
        max_depth_bps: f64,
    ) -> Option<f64> {
        self.book_pricing_cache
            .borrow_mut()
            .price_for_resting_quantity(feed, resting_side, levels, max_size, max_depth_bps)
    }
}

impl Spec {
    const INPUT: Self = Self::new(Kind::Required, PortType::Number);
    const NUMBER: Self = Self::new(Kind::Output, PortType::Number);
    const INTEGER: Self = Self::new(Kind::Output, PortType::Integer);
    const TEXT: Self = Self::new(Kind::Output, PortType::Text);
}

macro_rules! handler {
    ($route:ident, $method:expr) => {
        |_| |node, data, bits, frame| {
            // SAFETY: define installs an Adapter for every callback.
            let adapter = unsafe { &mut *node.cast::<Adapter>() };
            let hot = unsafe { Hot::new(data, bits, frame) };
            adapter.invoke(hot, Route::$route, $method)
        }
    };
}

macro_rules! callback {
    ($route:ident, $method:expr) => {
        Callback {
            routes: &[Route::$route],
            handler: handler!($route, $method),
            cleanup: None,
        }
    };
}

struct Adapter {
    signal: Box<dyn Signal>,
    inputs: Vec<Input>,
    out: Out,
    early: u16,
    after: Option<u32>,
    reset: Option<u32>,
    ty: ValueType,
    propagation: u64,
}

pub(super) enum Source {
    Signal(Box<dyn Signal>, Subscriptions),
    Typed(Definition),
}

impl Source {
    pub fn signal(signal: Box<dyn Signal>) -> Self {
        let subs = subscriptions(signal.as_ref());
        Self::Signal(signal, subs)
    }

    pub fn subscriptions(&self) -> &Subscriptions {
        match self {
            Self::Signal(_, subs) => subs,
            Self::Typed(definition) => &definition.subs,
        }
    }

    pub fn visit_inputs(&self, visit: &mut impl FnMut(&'static str, &SignalId)) {
        match self {
            Self::Signal(signal, _) => {
                for id in signal.dependencies() {
                    visit("signals", id);
                }
            }
            Self::Typed(definition) => definition.visit_inputs(&mut |key, id, _| visit(key, id)),
        }
    }

    pub fn resolve(
        self,
        id: &SignalId,
        services: &context::SignalContext,
        types: &[PortType],
    ) -> Result<Definition, BuildError> {
        match self {
            Self::Signal(signal, subs) => define(signal, subs, services, types),
            Self::Typed(definition) => {
                let mut error = None;
                definition.visit_inputs(&mut |field, dep, expected| {
                    let actual = types[services.signal_indices[dep]];
                    if error.is_none() && expected.id() != actual.id() {
                        let mut message = format!(
                            "needs {}, but {dep} outputs {}",
                            expected.name(),
                            actual.name()
                        );
                        if matches!((expected, actual), (PortType::Number, PortType::Integer)) {
                            message.push_str("; use ToNumber to convert it");
                        }
                        error = Some(BuildError::InvalidField {
                            signal: Some(id.clone()),
                            field: field.into(),
                            message,
                        });
                    }
                });
                if let Some(error) = error {
                    return Err(error);
                }
                Ok(definition)
            }
        }
    }
}

fn subscriptions(signal: &dyn Signal) -> Subscriptions {
    let mut callbacks = vec![
        callback!(Startup, |s, _, _, _| SignalUpdate {
            value_dirty: s.is_valid(),
            validity_changed: s.is_valid()
        }),
        Callback {
            routes: &[Route::Change],
            handler: handler!(Change, |s, ctx, reasons, _| {
            let mut update = SignalUpdate::none();
            if reasons.value_dirty {
                update.combine(s.on_signal_update(ctx));
            }
            if reasons.validity_changed {
                update.combine(s.on_signal_valid_update(ctx));
            }
            update
        }),
            cleanup: Some(handler!(Cleanup, |s, ctx, _, _| s.on_after_packet_signal_changed(ctx))),
        },
        callback!(BeforeEndOfPacket, |s, ctx, _, _| s
            .on_before_end_of_packet(ctx)),
        callback!(Clock, |s, ctx, _, _| s.on_time_clock(ctx)),
        callback!(Book, |s, ctx, _, event| {
            let (Event::Book(book) | Event::Books { last: book, .. }) = event else {
                unreachable!()
            };
            s.on_book_update(ctx, book)
        }),
        callback!(MultiBook, |s, ctx, _, event| {
            let Event::Books { batch, .. } = event else {
                unreachable!()
            };
            s.on_multi_level_book_update(ctx, batch)
        }),
        callback!(Trade, |s, ctx, _, event| {
            let Event::Trade(trade) = event else {
                unreachable!()
            };
            s.on_trade_update(ctx, trade)
        }),
        callback!(Scalar, |s, ctx, _, event| {
            let Event::Scalar(scalar) = event else {
                unreachable!()
            };
            s.on_scalar_update(ctx, scalar)
        }),
        callback!(MarketData, |s, ctx, _, event| {
            let Event::Raw(update) = event else {
                unreachable!()
            };
            s.on_market_data_update(ctx, update)
        }),
        callback!(OwnOrders, |s, ctx, _, event| {
            let Event::Orders(orders) = event else {
                unreachable!()
            };
            s.on_own_resting_orders_update_with_feed(ctx, orders.instrument, orders.feed)
        }),
        callback!(Candle, |s, ctx, _, event| {
            let Event::Candle(candle) = event else {
                unreachable!()
            };
            s.on_candle(ctx, candle)
        }),
    ];
    if signal.now_subscribed() {
        callbacks.push(callback!(Now, |s, ctx, _, _| s.on_now_changed(ctx)));
    }
    if signal.time_clock_interval_ns().is_some() {
        callbacks.push(callback!(ClockReset, |s, ctx, _, _| s.on_time_clock_cleanup(ctx)));
    }
    if signal.after_packet_subscribed() {
        callbacks.push(callback!(AfterPacket, |s, ctx, _, _| s.on_after_packet(ctx)));
    }
    Subscriptions {
        book: signal.book_update_subscriptions().to_vec(),
        book_reach: signal.book_reach(),
        trade: signal.trade_update_subscriptions().to_vec(),
        scalar: signal.scalar_update_subscriptions().to_vec(),
        market_data: Some((
            signal.market_data_update_subscriptions().to_vec(),
            signal.market_data_update_filter(),
        )),
        own_orders: Some((
            signal.own_resting_order_subscriptions().into(),
            signal.adjusted_depth(),
        )),
        declared: callbacks.into(),
        callbacks: Vec::new(),
        candle: signal.candle_instrument().cloned().into_iter().collect(),
        clock: signal.time_clock_interval_ns(),
        before: signal.before_end_of_packet_subscribed(),
    }
}

fn define(
    mut signal: Box<dyn Signal>,
    subs: Subscriptions,
    services: &context::SignalContext,
    types: &[PortType],
) -> Result<Definition, BuildError> {
    let mut inputs = Vec::new();
    let mut ports = Vec::new();
    for id in signal.dependencies() {
        let slot = services.signal_indices[id];
        let ty = match types[slot] {
            PortType::Number => ValueType::Number,
            PortType::Text => ValueType::Text,
            PortType::Integer => ValueType::Integer,
            PortType::Named(_) => {
                return Err(BuildError::InvalidField {
                    signal: Some(signal.id().clone()),
                    field: "signals".into(),
                    message: format!("{id} does not publish a column"),
                });
            }
        };
        ports.push((&Spec::INPUT, vec![id.clone()]));
        inputs.push(Input {
            id: id.clone(),
            address: crate::author::Address { slot: slot as u32, offset: 0 },
            ty,
            snapshot: SignalSnapshot {
                value: SignalValue::default(),
                is_valid: false,
            },
        });
    }
    let ctx = SignalContext {
        services,
        inputs: &inputs,
        propagation: 0,
    };
    signal.resolve_dependencies(&ctx);
    let ty = signal.value_type(&ctx);
    let outputs = match ty {
        ValueType::Number => vec![&Spec::NUMBER],
        ValueType::Text => vec![&Spec::TEXT],
        ValueType::Integer => vec![&Spec::INTEGER],
    };
    Ok(Definition {
        inputs: ports,
        outputs,
        subs,
        ty: signal.packet_formula().map(|f| f.starts_batch()),
        install: Box::new(move |wiring, arena| {
            let subs = wiring.subs;
            for input in &mut inputs {
                input.address = wiring.address(input.address.slot as usize);
            }
            if let Some((instruments, depth)) = &subs.own_orders
                && *depth != [0, 0]
            {
                for instrument in instruments.iter() {
                    wiring.context.request_book(instrument, *depth);
                }
            }
            let out = wiring.output("");
            // Only callbacks in the last word can return this output's local readers.
            let mut early = 0;
            for (i, callback) in &subs.callbacks {
                if i / 64 != wiring.word {
                    early |= 1 << callback.routes[0] as u16;
                }
            }
            arena.push(Adapter {
                signal,
                inputs,
                out,
                early,
                after: subs.bit(Route::AfterPacket).map(|bit| bit as u32),
                reset: subs.bit(Route::ClockReset).map(|bit| bit as u32),
                ty,
                propagation: 0,
            })
        }),
    })
}

impl Adapter {
    fn invoke(
        &mut self,
        hot: Hot<'_>,
        route: Route,
        callback: impl FnOnce(&mut dyn Signal, &SignalContext, SignalUpdate, Event<'_>) -> SignalUpdate,
    ) -> u64 {
        let mut reasons = SignalUpdate::none();
        if route != Route::Startup {
            for input in &mut self.inputs {
                let (word, mask) = hot.output_bits(input.address);
                let bits = word.get();
                let valid = bits.valid & mask != 0;
                let changed = input.snapshot.is_valid != valid;
                input.snapshot.is_valid = valid;
                reasons.validity_changed |= changed;
                if !valid {
                    continue;
                }
                // SAFETY: define resolves each input's type and offset. No producer
                // runs during this call.
                let next = unsafe {
                    let ptr = hot.data.add(input.address.offset as usize);
                    match input.ty {
                        ValueType::Number => SignalValue::Number(*ptr.cast::<f64>()),
                        ValueType::Integer => SignalValue::Integer(*ptr.cast::<i128>()),
                        ValueType::Text => SignalValue::Text((*ptr.cast::<String>()).clone()),
                    }
                };
                // Deferred changes can arrive after the publishing pass has ended.
                reasons.value_dirty |=
                    input.snapshot.value != next || (!changed && bits.written & mask != 0);
                input.snapshot.value = next;
            }
        }
        self.propagation = self.propagation.wrapping_add(1);
        let ctx = SignalContext {
            services: hot.frame.ctx,
            inputs: &self.inputs,
            propagation: self.propagation,
        };
        if route == Route::Clock {
            let bit = self.reset.unwrap() as usize;
            let word = &hot.frame.resets[bit / 64];
            word.set(word.get() | data::bit(bit));
        }
        let update = callback(self.signal.as_mut(), &ctx, reasons, hot.frame.event);
        if let Some(after) = self.after
            && (!self.signal.after_packet_only_when_updated()
                || !matches!(
                    route,
                    Route::Startup | Route::Cleanup | Route::AfterPacket | Route::ClockReset
                ) && (update.has_changes() || self.signal.needs_after_packet_cleanup()))
        {
            let word = &hot.frame.after[after as usize / 64];
            word.set(word.get() | data::bit(after as usize));
        }
        if !update.has_changes() {
            return 0;
        }
        let fired = std::cell::Cell::new(false);
        macro_rules! write {
            ($kind:ty, $variant:ident) => {{
                let output = Output::<$kind> {
                    out: &self.out,
                    hot,
                    fired: &fired,
                    value: std::marker::PhantomData,
                };
                if self.signal.is_valid() {
                    let SignalValue::$variant(value) = self.signal.value() else {
                        panic!(
                            "{} returned a different type than declared",
                            self.signal.id()
                        );
                    };
                    output.write_noeq(value);
                } else {
                    output.invalidate();
                }
            }};
        }
        match self.ty {
            ValueType::Number => write!(f64, Number),
            ValueType::Integer => write!(i128, Integer),
            ValueType::Text => write!(String, Text),
        }
        if !fired.get() {
            return 0;
        }
        let route = if route == Route::Cleanup { Route::Change } else { route };
        let early = self.early & (1 << route as u16) != 0;
        if early {
            self.out.wake::<1, true>(hot.frame, 0)
        } else {
            self.out.wake::<1, false>(hot.frame, 0)
        }
    }
}
