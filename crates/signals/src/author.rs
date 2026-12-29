use crate::{BuildError, Calculation, SignalContext};
use crate::data::{Builder, Span};
use crate::nodes::{Definition, Out};
pub use crate::nodes::{Frame, Handlers, Node, Wiring};
pub use monte_config::SignalConfig;
use monte_core::{InstrumentId, Side, SignalId};
use monte_feed::Feed;
use serde::Serialize;
use std::any::TypeId;
use std::cell::Cell;
use std::marker::PhantomData;

/// A named value travels between signals, never to a sampled column.
pub trait Value: 'static {
    const NAME: &'static str;
    fn validate(&self) -> bool { true }
}

/// Equality for ordinary writes. Impulses do not compare values.
pub trait ValueEq: PartialEq {
    fn check_eq(&self, other: &Self) -> bool { self == other }
}
impl ValueEq for f64 {}
impl ValueEq for i128 {}
impl ValueEq for String {}

#[derive(Clone, Copy)]
pub enum PortType {
    Number,
    Integer,
    Text,
    Named(&'static NamedType),
}

#[doc(hidden)]
pub struct NamedType {
    pub(crate) id: TypeId,
    pub(crate) allocate: fn(&mut Builder) -> u32,
    pub(crate) name: &'static str,
}

impl PortType {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Number => "number",
            Self::Integer => "integer",
            Self::Text => "text",
            Self::Named(ty) => ty.name,
        }
    }

    pub(crate) fn accepts(self, actual: Self) -> bool {
        match (self, actual) {
            (Self::Number, Self::Integer) => true,
            _ => self.name() == actual.name(),
        }
    }
}

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct Spec {
    pub(crate) key: &'static str,
    pub(crate) value: PortType,
    kind: Kind,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    #[serde(rename = "one")]
    Required,
    Optional,
    List,
    Context,
    Output,
}

impl Spec {
    const fn new(kind: Kind, value: PortType) -> Self {
        Self { key: "", value, kind }
    }
    pub const fn named(self, key: &'static str) -> Self {
        Self { key, ..self }
    }
    fn describe(&self) -> PortSchema {
        PortSchema { name: self.key, ty: self.value.name() }
    }
    pub const fn is_output(&self) -> bool { matches!(self.kind, Kind::Output) }
    pub const fn output_count(ports: &[Self]) -> usize {
        let mut count = 0;
        let mut i = 0;
        while i < ports.len() {
            count += ports[i].is_output() as usize;
            i += 1;
        }
        assert!(count != 0, "Io needs at least one output");
        count
    }
    pub const fn outputs<const N: usize>(mut ports: &[Self]) -> [Self; N] {
        let mut outputs = [ports[0]; N];
        let mut i = 0;
        while let [port, rest @ ..] = ports {
            if port.is_output() { outputs[i] = *port; i += 1; }
            ports = rest;
        }
        outputs
    }
}

#[doc(hidden)]
pub trait Port<'a>: sealed::Port + Sized {
    type Layout: 'static;
    const SPEC: Spec;
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Self::Layout;
    /// # Safety
    /// `layout` is the field bound for this port and graph. Outputs must be unique.
    unsafe fn view(layout: &'a Self::Layout, frame: &'a Frame<'a>, local: &'a Cell<u64>, index: u32) -> Self;
}

/// # Safety
/// The derive binds and opens each field once, using the identical port type and name.
#[doc(hidden)]
pub unsafe trait Io<'a>: Sized {
    type Layout: 'static;
    const PORTS: &'static [Spec];
    const OUTPUTS: &'static [Spec];
    fn inputs() -> impl Iterator<Item = &'static Spec> + Clone {
        Self::PORTS.iter().filter(|p| !matches!(p.kind, Kind::Context | Kind::Output))
    }
    fn layout(wiring: &mut Wiring<'_>) -> Self::Layout;
    /// # Safety
    /// The caller has exclusive access to the current node's outputs during this callback.
    unsafe fn view(layout: &'a Self::Layout, frame: &'a Frame<'a>, local: &'a Cell<u64>, index: u32) -> Self;
}

pub(crate) type Ports<C> = <C as Calculation>::Io<'static>;

mod sealed {
    use super::*;
    pub trait Port {}
    pub trait ValueKind: Sized + 'static {
        type Address: Copy;
        type Read<'a>;
        const TYPE: PortType;
        fn address(slot: u32, offset: u32) -> Self::Address;
        fn slot(address: Self::Address) -> u32;
        unsafe fn read<'a>(frame: &'a Frame<'_>, address: Self::Address) -> Self::Read<'a>;
        fn store(self, output: Output<'_, Self>, eq: Option<fn(&Self, &Self) -> bool>);
    }
}
use sealed::ValueKind;

/// A signal value that can be captured by a generic calculation.
pub trait PortValue: ValueKind + Clone {
    #[doc(hidden)]
    const PORT_TYPE: PortType = Self::TYPE;
    #[doc(hidden)]
    fn capture(read: Self::Read<'_>) -> Self;
}

impl PortValue for f64 {
    fn capture(value: f64) -> Self { value }
}
impl PortValue for i128 {
    fn capture(value: i128) -> Self { value }
}
impl PortValue for String {
    fn capture(value: &str) -> Self { value.to_owned() }
}
impl<T: Value + Clone> PortValue for T {
    fn capture(value: &T) -> Self { value.clone() }
}

#[derive(Clone, Serialize)]
struct PortSchema {
    name: &'static str,
    #[serde(rename = "type")]
    ty: &'static str,
}

#[derive(Clone, Serialize)]
struct InputSchema {
    #[serde(flatten)]
    port: PortSchema,
    kind: Kind,
}

#[derive(Clone, Serialize)]
pub struct SignalSchema {
    pub(crate) name: std::borrow::Cow<'static, str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generic: Option<&'static str>,
    doc: &'static str,
    inputs: Vec<InputSchema>,
    params: Vec<crate::params::ParamSchema>,
    outputs: Vec<PortSchema>,
}

impl SignalSchema {
    pub(crate) fn input_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.inputs.iter().map(|i| i.port.name)
    }

    fn fields(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.input_names().chain(self.params.iter().map(|p| p.name))
    }

    pub(crate) fn check_keys(&self, config: &SignalConfig) -> Result<(), BuildError> {
        for key in config.params.keys() {
            if !self.fields().any(|field| field == key) {
                if self.outputs.len() > 1 {
                    let names = self.outputs.iter().map(|o| o.name).collect::<Vec<_>>().join(", ");
                    return Err(BuildError::invalid(config, key, format!("unknown setting; reference an output by name: {names}")));
                }
                return Err(BuildError::invalid(config, key, "unknown setting"));
            }
        }
        Ok(())
    }
}

#[doc(hidden)]
pub fn schema<C: Calculation, P: crate::params::Params>(doc: &'static str) -> SignalSchema {
    let inputs = Ports::<C>::inputs().map(|s| InputSchema {
        port: s.describe(), kind: s.kind,
    }).collect();
    let mut params = Vec::new();
    P::describe(&mut params);
    let outputs = Ports::<C>::OUTPUTS.iter().map(Spec::describe).collect();
    let suffix = match C::VARIANT {
        None | Some(PortType::Number) => "",
        Some(PortType::Integer) => "Integer",
        Some(PortType::Text) => "Text",
        Some(PortType::Named(ty)) => ty.name,
    };
    let name = if suffix.is_empty() { C::NAME.into() } else { format!("{}{suffix}", C::NAME).into() };
    let generic = C::VARIANT.map(|_| C::NAME);
    let schema = SignalSchema { name, generic, doc, inputs, params, outputs };
    let mut seen = std::collections::BTreeSet::new();
    for key in schema.fields() {
        assert!(!matches!(key, "type" | "id"), "{}: reserved field {key:?}", C::NAME);
        assert!(seen.insert(key), "{}: duplicate field {key:?}", C::NAME);
    }
    schema
}

pub(crate) fn build<C: Calculation>(config: &SignalConfig) -> Result<Definition, BuildError> {
    let signal = C::build(config)?;
    let subscriptions = signal.subscriptions();
    if let Some(gate) = subscriptions.gate
        && !Ports::<C>::inputs().any(|p| p.key == gate && matches!(p.kind, Kind::Required | Kind::Optional)
            && matches!(p.value, PortType::Number))
    {
        return Err(BuildError::invalid(config, gate, "gating clock must be a numeric input"));
    }
    let parse = |spec: &Spec| -> Result<Vec<SignalId>, BuildError> {
        let key = spec.key;
        if matches!(spec.kind, Kind::List) {
            return crate::params::array(config, key)?.iter().map(|v| {
                v.as_str().map(SignalId::from)
                    .ok_or_else(|| BuildError::invalid(config, key, "array values must be signal id strings"))
            }).collect();
        }
        let optional = matches!(spec.kind, Kind::Optional);
        match config.params.get(key) {
            None | Some(serde_json::Value::Null) if optional => Ok(Vec::new()),
            None => Err(BuildError::missing(config, key)),
            Some(serde_json::Value::String(id)) => Ok(vec![SignalId::from(id.as_str())]),
            _ => Err(BuildError::invalid(config, key, if optional {
                "must be a signal id string or null"
            } else { "must be a signal id string" })),
        }
    };
    let inputs = Ports::<C>::inputs().map(|spec| Ok((spec, parse(spec)?))).collect::<Result<_, BuildError>>()?;
    Ok(Definition::new(signal, inputs, subscriptions))
}

/// Shared depth calculations for the current book update.
#[derive(Clone, Copy)]
pub struct BookPricing<'a>(&'a SignalContext);
impl sealed::Port for BookPricing<'_> {}
impl<'a> Port<'a> for BookPricing<'a> {
    type Layout = ();
    const SPEC: Spec = Spec::new(Kind::Context, PortType::Number);
    fn layout(_: &mut Wiring<'_>, _: &'static str) {}
    unsafe fn view(_: &'a (), frame: &'a Frame<'a>, _: &'a Cell<u64>, _: u32) -> Self { Self(frame.ctx) }
}
impl BookPricing<'_> {
    pub fn price_for_size(
        &self,
        feed: &Feed,
        side: Side,
        target_qty: f64,
        invalid_if_out_of_size: bool,
        max_depth_bps: Option<f64>,
    ) -> Option<f64> {
        self.0.book_pricing_cache.borrow_mut().price_for_size(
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
        self.0.book_pricing_cache.borrow_mut().price_for_notional(
            feed,
            side,
            target_notional,
            invalid_if_out_of_size,
            max_depth_bps,
        )
    }

    pub fn price_for_resting_quantity(
        &self,
        feed: &Feed,
        resting_side: Side,
        levels: usize,
        max_size: Option<f64>,
        max_depth_bps: f64,
    ) -> Option<f64> {
        self.0.book_pricing_cache
            .borrow_mut()
            .price_for_resting_quantity(feed, resting_side, levels, max_size, max_depth_bps)
    }
}

#[derive(Clone, Copy)]
pub struct OwnOrders<'a>(&'a SignalContext, u32);
impl sealed::Port for OwnOrders<'_> {}
impl<'a> Port<'a> for OwnOrders<'a> {
    type Layout = ();
    const SPEC: Spec = Spec::new(Kind::Context, PortType::Number);
    fn layout(_: &mut Wiring<'_>, _: &'static str) {}
    unsafe fn view(_: &'a (), frame: &'a Frame<'a>, _: &'a Cell<u64>, index: u32) -> Self { Self(frame.ctx, index) }
}
impl<'a> OwnOrders<'a> {
    pub fn get(self, instrument: &InstrumentId) -> Option<&'a crate::OwnRestingOrders> {
        self.0.own_resting_orders(instrument)
    }

    pub(crate) fn best(self, instrument: &InstrumentId) -> (Option<crate::AdjustedLevel>, Option<crate::AdjustedLevel>) {
        self.0.adjusted_books[instrument].best()
    }

    /// The level after removing our resting orders, best first on each side.
    pub fn level(self, instrument: &InstrumentId, side: monte_core::Side, index: usize) -> Option<&'a crate::AdjustedLevel> {
        self.0.adjusted_books.get(instrument)?.reader_level(self.1, side, index)
    }
}

#[derive(Clone, Copy)]
pub struct Now<'a>(&'a SignalContext);
impl sealed::Port for Now<'_> {}
impl<'a> Port<'a> for Now<'a> {
    type Layout = ();
    const SPEC: Spec = Spec::new(Kind::Context, PortType::Number);
    fn layout(_: &mut Wiring<'_>, _: &'static str) {}
    unsafe fn view(_: &'a (), frame: &'a Frame<'a>, _: &'a Cell<u64>, _: u32) -> Self { Self(frame.ctx) }
}
impl Now<'_> {
    pub fn ns(self) -> u64 { self.0.now_ns() }
}

#[doc(hidden)]
pub trait Instruments {
    fn instruments(&self) -> &[InstrumentId];
}
impl Instruments for InstrumentId {
    fn instruments(&self) -> &[InstrumentId] { std::slice::from_ref(self) }
}
impl Instruments for Option<InstrumentId> {
    fn instruments(&self) -> &[InstrumentId] { self.as_slice() }
}
#[doc(hidden)]
#[derive(Default)]
pub struct Subscriptions {
    pub book: Vec<InstrumentId>,
    pub book_reach: crate::BookReach,
    pub trade: Vec<InstrumentId>,
    pub scalar: Vec<InstrumentId>,
    pub market_data: Option<(Vec<InstrumentId>, crate::MarketDataUpdateFilter)>,
    pub own_orders: Option<(Vec<InstrumentId>, [usize; 2])>,
    pub single_book: bool,
    pub candle: Vec<InstrumentId>,
    pub clock: Option<u64>,
    pub now: bool,
    pub change: bool,
    pub gate: Option<&'static str>,
    pub before: bool,
}
impl Subscriptions {
    pub(crate) fn feeds(&self) -> impl Iterator<Item = &InstrumentId> {
        let raw = self.market_data.as_ref().map_or(&[][..], |(instruments, _)| instruments);
        let own = self.own_orders.as_ref().map_or(&[][..], |(instruments, _)| instruments);
        self.book.iter().chain(&self.trade).chain(&self.scalar).chain(raw).chain(own)
    }
}

pub struct Input<'a, T: ValueKind> {
    frame: &'a Frame<'a>,
    address: T::Address,
}

impl<'a, T: ValueKind> Input<'a, T> {
    #[inline(always)]
    pub fn get(self) -> Option<T::Read<'a>> {
        if !self.is_valid() { return None; }
        // SAFETY: the builder checked the type and the source precedes this node.
        Some(unsafe { T::read(self.frame, self.address) })
    }
    pub fn cloned(self) -> Option<T> where T: PortValue { self.get().map(T::capture) }
    #[inline(always)]
    pub fn is_valid(self) -> bool {
        // SAFETY: the input address was resolved against this graph's slots.
        unsafe { self.frame.test(self.frame.valid, T::slot(self.address)) }
    }
    pub fn fired(self) -> Option<T::Read<'a>> {
        let slot = T::slot(self.address);
        // SAFETY: both bit arrays cover every resolved input slot.
        if unsafe { self.frame.test(self.frame.changed, slot) || self.frame.test(self.frame.flipped, slot) } {
            self.get()
        } else { None }
    }
}

impl Input<'_, f64> {
    pub fn active(self) -> bool { self.get().is_some_and(|n| n != 0.0) }
}

fn address<T: ValueKind>(wiring: &Wiring<'_>, id: &SignalId) -> T::Address {
    let slot = wiring.indices[id];
    T::address(slot as u32, wiring.offsets[slot])
}

impl<T: ValueKind> sealed::Port for Input<'_, T> {}
impl<'a, T: ValueKind> Port<'a> for Input<'a, T> {
    type Layout = T::Address;
    const SPEC: Spec = Spec::new(Kind::Required, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Self::Layout {
        address::<T>(wiring, &wiring.input(key)[0])
    }
    #[inline(always)]
    unsafe fn view(layout: &'a Self::Layout, frame: &'a Frame<'a>, _: &'a Cell<u64>, _: u32) -> Self {
        Self { frame, address: *layout }
    }
}

impl<T: ValueKind> sealed::Port for Option<Input<'_, T>> {}
impl<'a, T: ValueKind> Port<'a> for Option<Input<'a, T>> {
    type Layout = T::Address;
    const SPEC: Spec = Spec::new(Kind::Optional, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Self::Layout {
        wiring.input(key).first().map_or_else(|| T::address(u32::MAX, 0), |id| address::<T>(wiring, id))
    }
    #[inline(always)]
    unsafe fn view(layout: &'a Self::Layout, frame: &'a Frame<'a>, _: &'a Cell<u64>, _: u32) -> Self {
        (T::slot(*layout) != u32::MAX).then_some(Input { frame, address: *layout })
    }
}

pub struct Inputs<'a, T: ValueKind> {
    frame: &'a Frame<'a>,
    addresses: &'a [T::Address],
}

impl<T: ValueKind> sealed::Port for Inputs<'_, T> {}
impl<'a, T: ValueKind> Port<'a> for Inputs<'a, T> {
    type Layout = Span;
    const SPEC: Spec = Spec::new(Kind::List, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Span {
        let addresses = wiring.input(key).iter().map(|id| address::<T>(wiring, id)).collect();
        wiring.arena.slice(addresses)
    }
    #[inline(always)]
    unsafe fn view(span: &'a Span, frame: &'a Frame<'a>, _: &'a Cell<u64>, _: u32) -> Self {
        // SAFETY: layout stored a slice of exactly T::Address in this frame's arena.
        Self { frame, addresses: unsafe { frame.slice(*span) } }
    }
}

impl<'a, T: ValueKind> Inputs<'a, T> {
    pub fn len(self) -> usize { self.addresses.len() }
    pub fn is_empty(self) -> bool { self.addresses.is_empty() }
    #[inline(always)]
    fn at(self, address: T::Address) -> Option<T::Read<'a>> {
        Input::<T> { frame: self.frame, address }.get()
    }
    pub fn get(self, index: usize) -> Option<T::Read<'a>> { self.at(*self.addresses.get(index)?) }
    pub fn iter(self) -> impl ExactSizeIterator<Item = Option<T::Read<'a>>> {
        self.addresses.iter().map(move |&s| self.at(s))
    }
}

macro_rules! copy_port {
    ($name:ident) => {
        impl<T: ValueKind> Copy for $name<'_, T> {}
        impl<T: ValueKind> Clone for $name<'_, T> { fn clone(&self) -> Self { *self } }
    };
}
copy_port!(Input);
copy_port!(Inputs);

pub struct Output<'a, T: ValueKind> {
    out: &'a Out,
    frame: &'a Frame<'a>,
    local: &'a Cell<u64>,
    value: PhantomData<&'a mut T>,
}

impl<T: ValueKind> sealed::Port for Output<'_, T> {}
impl<'a, T: ValueKind> Port<'a> for Output<'a, T> {
    type Layout = Out;
    const SPEC: Spec = Spec::new(Kind::Output, T::TYPE);
    fn layout(wiring: &mut Wiring<'_>, key: &'static str) -> Out { wiring.output(key) }
    #[inline(always)]
    unsafe fn view(out: &'a Out, frame: &'a Frame<'a>, local: &'a Cell<u64>, _: u32) -> Self {
        Self { out, frame, local, value: PhantomData }
    }
}

impl<T: ValueKind> Output<'_, T> {
    #[inline(always)]
    fn valid(&self) -> bool {
        // SAFETY: this port owns an output slot in the same frame.
        unsafe { self.frame.test(self.frame.valid, self.out.slot) }
    }

    #[inline(always)]
    fn publish(&self, changed: bool) {
        let word = self.out.slot as usize / 64;
        let mask = 1 << (self.out.slot % 64);
        // SAFETY: the non-copyable port owns this slot; callbacks run sequentially.
        unsafe {
            let valid = self.frame.valid.add(word);
            if *valid & mask == 0 {
                *valid |= mask;
                *self.frame.flipped.add(word) |= mask;
            }
            if changed { *self.frame.changed.add(word) |= mask; }
        }
        self.out.wake(self.frame, self.local);
    }

    #[inline(always)]
    pub fn invalidate(self) {
        let word = self.out.slot as usize / 64;
        let mask = 1 << (self.out.slot % 64);
        // SAFETY: all three bit arrays have one bit per slot.
        unsafe {
            let valid = self.frame.valid.add(word);
            if *valid & mask == 0 { return; }
            *valid &= !mask;
            *self.frame.flipped.add(word) |= mask;
        }
        self.out.wake(self.frame, self.local);
    }

    #[inline(always)]
    pub fn write(self, value: T) where T: ValueEq { value.store(self, Some(T::check_eq)); }
    #[inline(always)]
    pub fn write_noeq(self, value: T) { value.store(self, None); }
    #[inline(always)]
    pub fn write_or_invalidate(self, value: Option<T>) where T: ValueEq {
        match value { Some(value) => self.write(value), None => self.invalidate() }
    }
    pub fn write_or_invalidate_noeq(self, value: Option<T>) {
        match value { Some(value) => self.write_noeq(value), None => self.invalidate() }
    }
}

impl ValueKind for f64 {
    type Read<'a> = f64;
    type Address = u32;
    const TYPE: PortType = PortType::Number;
    fn address(slot: u32, _: u32) -> u32 { slot }
    fn slot(slot: u32) -> u32 { slot }
    #[inline(always)]
    unsafe fn read(frame: &Frame<'_>, slot: u32) -> f64 {
        // SAFETY: the slot addresses the leading array, including integer producers.
        unsafe { *frame.data.cast::<f64>().add(slot as usize) }
    }
    #[inline(always)]
    fn store(self, out: Output<'_, Self>, eq: Option<fn(&Self, &Self) -> bool>) {
        if !self.is_finite() { return out.invalidate(); }
        // SAFETY: only this port writes the slot, and no input aliases it.
        let old = unsafe { &mut *out.frame.data.cast::<f64>().add(out.out.slot as usize) };
        if eq.is_some_and(|equal| equal(old, &self)) {
            if out.valid() { return; }
            // A recovered -0 replaces +0 even though only validity changed.
            *old = self;
            out.publish(false);
        } else {
            *old = self;
            out.publish(true);
        }
    }
}

macro_rules! wide_address {
    () => {
        type Address = (u32, u32);
        fn address(slot: u32, offset: u32) -> Self::Address { (slot, offset) }
        fn slot(address: Self::Address) -> u32 { address.0 }
    };
}

impl ValueKind for i128 {
    wide_address!();
    type Read<'a> = i128;
    const TYPE: PortType = PortType::Integer;
    unsafe fn read(frame: &Frame<'_>, (_, offset): Self::Address) -> i128 {
        // SAFETY: this input accepts only an integer producer.
        unsafe { *frame.data.add(offset as usize).cast::<i128>() }
    }
    fn store(self, out: Output<'_, Self>, eq: Option<fn(&Self, &Self) -> bool>) {
        // SAFETY: this port owns both cells. Number inputs accept integers, so
        // update the f64 conversion together with the exact i128.
        unsafe {
            let old = &mut *out.frame.data.add(out.out.offset as usize).cast::<i128>();
            let changed = !eq.is_some_and(|equal| equal(old, &self));
            if !changed && out.valid() { return; }
            *old = self;
            *out.frame.data.cast::<f64>().add(out.out.slot as usize) = self as f64;
            out.publish(changed);
        }
    }
}

impl ValueKind for String {
    wide_address!();
    type Read<'a> = &'a str;
    const TYPE: PortType = PortType::Text;
    unsafe fn read<'a>(frame: &'a Frame<'_>, (_, offset): Self::Address) -> &'a str {
        // SAFETY: this input reads an earlier String, immutable during the callback.
        unsafe { &*frame.data.add(offset as usize).cast::<String>() }
    }
    fn store(self, out: Output<'_, Self>, eq: Option<fn(&Self, &Self) -> bool>) {
        // SAFETY: this port owns the String initialized by Data::new.
        let old = unsafe { &mut *out.frame.data.add(out.out.offset as usize).cast::<String>() };
        let changed = !eq.is_some_and(|equal| equal(old, &self));
        if changed { *old = self; } else if out.valid() { return; }
        out.publish(changed);
    }
}

impl Output<'_, String> {
    pub fn write_str(self, value: &str) { self.store_str(value, false); }
    pub fn write_str_noeq(self, value: &str) { self.store_str(value, true); }

    fn store_str(self, value: &str, noeq: bool) {
        // SAFETY: the destination is this port's String, disjoint from every input.
        let old = unsafe { &mut *self.frame.data.add(self.out.offset as usize).cast::<String>() };
        let changed = noeq || old != value;
        if changed { value.clone_into(old); } else if self.valid() { return; }
        self.publish(changed);
    }
}

impl<T: Value> ValueKind for T {
    wide_address!();
    type Read<'a> = &'a T;
    const TYPE: PortType = PortType::Named(&NamedType {
        id: TypeId::of::<T>(), name: T::NAME, allocate: |builder| builder.push(None::<T>),
    });
    unsafe fn read<'a>(frame: &'a Frame<'_>, (_, offset): Self::Address) -> &'a T {
        // SAFETY: registration enforces distinct custom types, and only initialized
        // values can become valid. Inputs precede the current writer.
        unsafe { (&*frame.data.add(offset as usize).cast::<Option<T>>()).as_ref().unwrap_unchecked() }
    }
    fn store(self, mut out: Output<'_, Self>, eq: Option<fn(&Self, &Self) -> bool>) {
        if !self.validate() { return out.invalidate(); }
        let changed = !eq.is_some_and(|equal| out.cell().as_ref().is_some_and(|old| equal(old, &self)));
        if !changed && out.valid() { return; }
        *out.cell() = Some(self);
        out.publish(changed);
    }
}

impl<T: Value> Output<'_, T> {
    fn cell(&mut self) -> &mut Option<T> {
        // SAFETY: the borrow cannot outlive the unique port. The slot was
        // initialized by this exact type's allocator, even before its first write.
        unsafe { &mut *self.frame.data.add(self.out.offset as usize).cast::<Option<T>>() }
    }
    pub fn untriggered_mut(&mut self) -> &mut T where T: Default {
        self.cell().get_or_insert_with(T::default)
    }
    pub fn triggered_mut(&mut self) -> &mut T where T: Default {
        self.untriggered_mut();
        self.publish(true);
        self.cell().as_mut().unwrap()
    }
    pub fn trigger(mut self) {
        assert!(self.cell().is_some(), "trigger requires an initialized value");
        self.publish(true);
    }
}
