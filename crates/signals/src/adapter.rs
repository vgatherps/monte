//! Present just the declared inputs to a Signal callback. Its return value
//! decides whether to publish, including repeated values from impulse signals.
use super::*;
use crate::author::{Kind, Output, Spec, Subscriptions};
use crate::book_pricing::{BookPricingCache, BookWithoutOwn};
use crate::nodes::{Frame, Handlers, Out};
use monte_core::Side;
use std::cell::Cell;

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
    slot: u32,
    offset: u32,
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
    fn deref(&self) -> &Self::Target { self.services }
}

impl<'a> SignalContext<'a> {
    #[cfg(test)]
    pub(crate) fn empty(services: &'a context::SignalContext) -> Self {
        Self { services, inputs: &[], propagation: 0 }
    }

    pub fn propagation_id(&self) -> u64 { self.propagation }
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
    const CLOCK: Self = Self::INPUT.named("clock");
    const NUMBER: Self = Self::new(Kind::Output, PortType::Number);
    const INTEGER: Self = Self::new(Kind::Output, PortType::Integer);
    const TEXT: Self = Self::new(Kind::Output, PortType::Text);
}

struct Adapter {
    signal: Box<dyn Signal>,
    inputs: Vec<Input>,
    out: Out,
    index: u32,
    ty: ValueType,
    propagation: u64,
}

pub(super) enum Source {
    Signal(Box<dyn Signal>),
    Typed(Definition),
}

impl Source {
    pub fn visit_inputs(&self, visit: &mut impl FnMut(&'static str, &SignalId)) {
        match self {
            Self::Signal(signal) => {
                for id in signal.dependencies() { visit("signals", id); }
            }
            Self::Typed(definition) => definition.visit_inputs(&mut |key, id, _| visit(key, id)),
        }
    }

    pub fn resolve(self, id: &SignalId, services: &context::SignalContext, types: &[PortType]) -> Result<Definition, BuildError> {
        match self {
            Self::Signal(signal) => define(signal, services, types),
            Self::Typed(definition) => {
                let mut error = None;
                definition.visit_inputs(&mut |field, dep, expected| {
                    let actual = types[services.signal_indices[dep]];
                    if error.is_none() && expected.name() != actual.name() {
                        let message = format!("needs {}, but {dep} outputs {}", expected.name(), actual.name());
                        error = Some(BuildError::InvalidField { signal: Some(id.clone()), field: field.into(), message });
                    }
                });
                if let Some(error) = error { return Err(error); }
                Ok(definition)
            }
        }
    }
}

fn define(
    mut signal: Box<dyn Signal>, services: &context::SignalContext, types: &[PortType],
) -> Result<Definition, BuildError> {
    let mut inputs = Vec::new();
    let mut ports = Vec::new();
    let gate = signal.gating_clock();
    if let Some(clock) = gate {
        assert!(signal.dependencies().contains(clock),
            "{}: gating clock {clock} is not one of its dependencies", signal.id());
    }
    for id in signal.dependencies() {
        let slot = services.signal_indices[id];
        let ty = match types[slot] {
            PortType::Number => ValueType::Number,
            PortType::Text => ValueType::Text,
            PortType::Integer => ValueType::Integer,
            PortType::Named(_) => return Err(BuildError::InvalidField {
                signal: Some(signal.id().clone()), field: "signals".into(),
                message: format!("{id} does not publish a column"),
            }),
        };
        let port = if Some(id) == gate { &Spec::CLOCK } else { &Spec::INPUT };
        ports.push((port, vec![id.clone()]));
        inputs.push(Input { id: id.clone(), slot: slot as u32, offset: 0, ty,
            snapshot: SignalSnapshot { value: SignalValue::default(), is_valid: false } });
    }
    let subs = Subscriptions {
        book: signal.book_update_subscriptions().to_vec(),
        book_reach: signal.book_reach(),
        trade: signal.trade_update_subscriptions().to_vec(),
        scalar: signal.scalar_update_subscriptions().to_vec(),
        market_data: Some((signal.market_data_update_subscriptions().to_vec(), signal.market_data_update_filter())),
        own_orders: Some((signal.own_resting_order_subscriptions().to_vec(), signal.adjusted_depth())),
        single_book: true,
        candle: signal.candle_instrument().cloned().into_iter().collect(),
        clock: signal.time_clock_interval_ns(), now: signal.now_subscribed(), change: true,
        gate: gate.map(|_| "clock"), before: signal.before_end_of_packet_subscribed(),
    };
    let ctx = SignalContext { services, inputs: &inputs, propagation: 0 };
    signal.resolve_dependencies(&ctx);
    let ty = signal.value_type(&ctx);
    let outputs = match ty {
        ValueType::Number => &[Spec::NUMBER],
        ValueType::Text => &[Spec::TEXT],
        ValueType::Integer => &[Spec::INTEGER],
    };
    Ok(Definition {
        inputs: ports, outputs, subs, handlers: &HANDLERS,
        ty: signal.packet_formula().map(|f| f.starts_batch()),
        install: Box::new(move |wiring| {
            for input in &mut inputs { input.offset = wiring.offsets[input.slot as usize]; }
            let out = wiring.output("");
            wiring.arena.push(Adapter { signal, inputs, out, index: wiring.index as u32, ty, propagation: 0 })
        }),
    })
}

impl Adapter {
    fn invoke<const EVENT: bool>(&mut self, frame: &Frame<'_>, callback: impl FnOnce(&mut dyn Signal, &SignalContext, SignalUpdate) -> SignalUpdate) -> u64 {
        let mut reasons = SignalUpdate::none();
        for input in &mut self.inputs {
            // SAFETY: define resolved each slot against the producer's type and
            // the producer cannot run during this callback.
            unsafe {
                let ptr = frame.data.add(input.offset as usize);
                input.snapshot.value = match input.ty {
                    ValueType::Number => SignalValue::Number(*ptr.cast::<f64>().add(input.slot as usize)),
                    ValueType::Integer => SignalValue::Integer(*ptr.cast::<i128>()),
                    ValueType::Text => SignalValue::Text((*ptr.cast::<String>()).clone()),
                };
                input.snapshot.is_valid = frame.test(frame.valid, input.slot);
                reasons.value_dirty |= frame.test(frame.changed, input.slot);
                reasons.validity_changed |= frame.test(frame.flipped, input.slot);
            }
        }
        // A packet preview may have been rolled back. A formula's only state
        // is its own retained number and validity.
        if let Some(formula) = self.signal.packet_formula() {
            // SAFETY: a PacketFormula owns one numeric output.
            unsafe {
                *formula.value_mut() = SignalValue::Number(*frame.data.cast::<f64>().add(self.out.slot as usize));
                *formula.valid_mut() = frame.test(frame.valid, self.out.slot);
            }
            reasons.value_dirty = true;
        }
        self.propagation = self.propagation.wrapping_add(1);
        let ctx = SignalContext { services: frame.ctx, inputs: &self.inputs, propagation: self.propagation };
        let update = callback(self.signal.as_mut(), &ctx, reasons);
        if self.signal.after_packet_subscribed() && (!self.signal.after_packet_only_when_updated()
            || EVENT && (update.has_changes() || self.signal.needs_after_packet_cleanup())) {
            // SAFETY: index is this installed node's index.
            unsafe { frame.schedule_after(self.index) };
        }
        if !update.has_changes() { return 0; }
        let local = Cell::new(0);
        let output = Output::<SignalValue> { out: &self.out, frame, local: &local, value: std::marker::PhantomData };
        // The callback already checked equality. Preserve its dirty bit
        // even on a repeated impulse or a validity-only recovery.
        // SAFETY: only this callback writes this slot; the match verifies
        // the stored representation before dereferencing its offset.
        unsafe {
            let ptr = frame.data.add(self.out.offset as usize);
            match (self.ty, self.signal.value()) {
                (ValueType::Number, SignalValue::Number(v)) => *ptr.cast::<f64>().add(self.out.slot as usize) = v,
                (ValueType::Integer, SignalValue::Integer(v)) => *ptr.cast::<i128>() = v,
                (ValueType::Text, SignalValue::Text(v)) => *ptr.cast::<String>() = v,
                _ => panic!("{} returned a different type than declared", self.signal.id()),
            }
        }
        if self.signal.is_valid() {
            output.publish(update.value_dirty);
        } else {
            output.invalidate();
        }
        local.get()
    }
}

// SAFETY: only define installs this table and it always stores an Adapter.
macro_rules! call {
    ($ptr:ident, $frame:ident, $callback:expr) => {
        call!($ptr, $frame, $callback, true)
    };
    ($ptr:ident, $frame:ident, $callback:expr, $event:literal) => {
        unsafe { &mut *$ptr.cast::<Adapter>() }.invoke::<$event>($frame, $callback)
    };
}

static HANDLERS: Handlers = Handlers {
    startup: Some(|p, f| call!(p, f, |s, _, _| SignalUpdate { value_dirty: s.is_valid(), validity_changed: s.is_valid() }, false)),
    change: Some(|p, f| call!(p, f, |s, ctx, reasons| {
        let mut update = SignalUpdate::none();
        if reasons.value_dirty { update.combine(s.on_signal_update(ctx)); }
        if reasons.validity_changed { update.combine(s.on_signal_valid_update(ctx)); }
        update
    })),
    cleanup: Some(|p, f| call!(p, f, |s, ctx, _| s.on_after_packet_signal_changed(ctx), false)),
    after_packet: Some(|p, f| call!(p, f, |s, ctx, _| s.on_after_packet(ctx), false)),
    before_end_of_packet: Some(|p, f| call!(p, f, |s, ctx, _| s.on_before_end_of_packet(ctx))),
    now: Some(|p, f| call!(p, f, |s, ctx, _| s.on_now_changed(ctx))),
    clock: Some(|p, f| {
        // SAFETY: this clock schedules only its own reset.
        unsafe { f.schedule_reset((*p.cast::<Adapter>()).index) };
        call!(p, f, |s, ctx, _| s.on_time_clock(ctx))
    }),
    clock_reset: Some(|p, f| call!(p, f, |s, ctx, _| s.on_time_clock_cleanup(ctx))),
    book: Some(|p, f, e| call!(p, f, |s, ctx, _| s.on_book_update(ctx, e))),
    multi_book: Some(|p, f, e| call!(p, f, |s, ctx, _| s.on_multi_level_book_update(ctx, e))),
    trade: Some(|p, f, e| call!(p, f, |s, ctx, _| s.on_trade_update(ctx, e))),
    scalar: Some(|p, f, e| call!(p, f, |s, ctx, _| s.on_scalar_update(ctx, e))),
    market_data: Some(|p, f, e| call!(p, f, |s, ctx, _| s.on_market_data_update(ctx, e))),
    own_orders: Some(|p, f, e| call!(p, f, |s, ctx, _| s.on_own_resting_orders_update_with_feed(ctx, e.instrument, e.feed))),
    candle: Some(|p, f, e| call!(p, f, |s, ctx, _| s.on_candle(ctx, e))),
};
