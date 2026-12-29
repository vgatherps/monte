use crate::{BuildError, Calculation, SignalContext, SignalUpdate, SignalValue};
pub use monte_config::SignalConfig;
use monte_core::{InstrumentId, Side, SignalId};
use monte_feed::Feed;
use serde::Serialize;
use std::any::{Any, TypeId};
use std::cell::Cell;

/// A named value travels between signals, never to a sampled column.
pub trait Value: 'static {
    const NAME: &'static str;
}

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

impl ValueKind for f64 {
    type Cell = Cell<f64>;
    type Read<'a> = f64;
    type Source<'a> = &'a [Cell<f64>];
    fn source<'a>(call: &'a Call<'a>) -> Self::Source<'a> { call.numbers }
    #[inline(always)]
    fn read(input: Resolved<'_, Self>) -> Option<f64> {
        // SAFETY: the private index comes from this call's offsets or a resolved list.
        let n = unsafe { input.source.get_unchecked(input.index) }.get();
        n.is_finite().then_some(n)
    }
    #[inline(always)]
    fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell {
        let index = call.slots[ordinal] as usize;
        // SAFETY: the checked ordinal selects a graph-owned, resolved offset.
        unsafe { call.numbers.get_unchecked(index) }
    }
    const TYPE: PortType = PortType::Number;
    #[inline(always)]
    fn store(self, out: Output<'_, Self>, equal: Option<fn(&Self, &Self) -> bool>) {
        if !self.is_finite() { return out.invalidate(); }
        let cell = out.cell;
        if equal.is_some() && cell.get() == self { return; }
        cell.set(self);
        out.flags.set(if equal.is_some() { VALID } else { VALID | EMITTED });
    }
}

impl ValueKind for i128 {
    type Cell = Cell<Stored>;
    type Read<'a> = i128;
    type Source<'a> = &'a SignalContext;
    fn source<'a>(call: &'a Call<'a>) -> Self::Source<'a> { call.ctx }
    fn read(input: Resolved<'_, Self>) -> Option<Self> {
        let snapshot = input.source.snapshot_by_index(input.index).filter(|s| s.is_valid)?;
        match snapshot.value { SignalValue::Integer(n) => Some(n), _ => None }
    }
    fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell { call.extra(ordinal) }
    const TYPE: PortType = PortType::Integer;
    fn store(self, out: Output<'_, Self>, equal: Option<fn(&Self, &Self) -> bool>) {
        store_column(out, SignalValue::Integer(self), equal.is_none());
    }
}

impl ValueKind for String {
    type Cell = Cell<Stored>;
    type Read<'a> = &'a str;
    type Source<'a> = &'a SignalContext;
    fn source<'a>(call: &'a Call<'a>) -> Self::Source<'a> { call.ctx }
    fn read(input: Resolved<'_, Self>) -> Option<&str> {
        let snapshot = input.source.snapshot_by_index(input.index).filter(|s| s.is_valid)?;
        match &snapshot.value { SignalValue::Text(text) => Some(text), _ => None }
    }
    fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell { call.extra(ordinal) }
    const TYPE: PortType = PortType::Text;
    fn store(self, out: Output<'_, Self>, equal: Option<fn(&Self, &Self) -> bool>) {
        store_column(out, SignalValue::Text(self), equal.is_none());
    }
}

fn store_column<T: ValueKind<Cell = Cell<Stored>>>(out: Output<'_, T>, value: SignalValue, emit: bool) {
    let cell = out.cell;
    let mut data = cell.take().unwrap_or_else(|| Box::<SignalValue>::default());
    *data.downcast_mut::<SignalValue>().unwrap() = value;
    cell.set(Some(data));
    out.flags.set(VALID | COLUMN | if emit { EMITTED } else { 0 });
}

impl<T: Value> ValueKind for T {
    type Cell = Cell<Stored>;
    type Read<'a> = &'a T;
    type Source<'a> = &'a Call<'a>;
    fn source<'a>(call: &'a Call<'a>) -> Self::Source<'a> { call }
    fn read(input: Resolved<'_, Self>) -> Option<&T> {
        input.source.ctx.snapshot_by_index(input.index).filter(|s| s.is_valid)?;
        input.source.inputs.get(input.index)?.as_ref()?.downcast_ref::<T>()
    }
    fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell { call.extra(ordinal) }
    const TYPE: PortType = PortType::Named(&NamedType {
        id: TypeId::of::<T>(), name: T::NAME,
    });
    #[inline(always)]
    fn store(self, out: Output<'_, Self>, equal: Option<fn(&Self, &Self) -> bool>) {
        let cell = out.cell;
        let mut changed = true;
        if let Some(mut data) = cell.take() {
            let old = data.downcast_mut::<T>().unwrap();
            changed = !equal.is_some_and(|eq| eq(old, &self));
            if changed { *old = self; }
            cell.set(Some(data));
        } else {
            cell.set(Some(Box::new(self)));
        }
        out.flags.set(if changed { VALID | EMITTED } else { VALID });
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
enum Kind { One, Optional, List, Context, Output }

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
    const fn width(&self) -> usize {
        match self.kind { Kind::Context => 0, Kind::List => 2, _ => 1 }
    }
    pub const fn counts(mut ports: &[Self]) -> (usize, usize) {
        let (mut outputs, mut slots) = (0, 0);
        while let [port, rest @ ..] = ports {
            outputs += port.is_output() as usize;
            slots += port.width();
            ports = rest;
        }
        assert!(outputs != 0, "Io needs at least one output");
        (outputs, slots)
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
pub trait Port<'a>: Sized {
    const SPEC: Spec;
    fn view(call: &'a Call<'a>, ordinal: usize) -> Self;
}

#[doc(hidden)]
pub trait Io<'a>: Sized {
    type Slots: layout::Array;
    const PORTS: &'static [Spec];
    const OUTPUTS: &'static [Spec];
    fn inputs() -> impl Iterator<Item = &'static Spec> + Clone {
        Self::PORTS.iter().filter(|p| !matches!(p.kind, Kind::Context | Kind::Output))
    }
    fn view(call: &'a Call<'a>) -> Self;
    fn for_each_output(visit: impl FnMut(usize));
}

pub(crate) type Ports<C> = <C as Calculation>::Io<'static>;
pub(crate) type Slots<C> = <Ports<C> as Io<'static>>::Slots;

// A hand-written Io may choose the array length, but only the graph fills it.
mod layout {
    use super::{Call, Cell, Output, Resolved, PortType};

    pub trait ValueKind: Sized + 'static {
        type Cell;
        type Read<'a>;
        type Source<'a>: Copy;
        fn source<'a>(call: &'a Call<'a>) -> Self::Source<'a>;
        fn read(input: Resolved<'_, Self>) -> Option<Self::Read<'_>>;
        fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell;
        const TYPE: PortType;
        fn store(self, out: Output<'_, Self>, equal: Option<fn(&Self, &Self) -> bool>);
    }

    pub trait Array: 'static {
        type Flags: AsRef<[Cell<u8>]>;
        fn flags() -> Self::Flags;
        fn from_iter(iter: impl Iterator<Item = u32>) -> Self;
        fn offsets(&self) -> &[u32];
    }
    impl<const N: usize> Array for [u32; N] {
        type Flags = [Cell<u8>; N];
        fn flags() -> Self::Flags { [const { Cell::new(0) }; N] }
        fn from_iter(mut iter: impl Iterator<Item = u32>) -> Self {
            let slots = std::array::from_fn(|_| iter.next().unwrap());
            assert!(iter.next().is_none(), "too few slots for signal ports");
            slots
        }
        fn offsets(&self) -> &[u32] { self }
    }
}
pub(crate) use layout::Array;
use layout::ValueKind;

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

pub(crate) type InputVisitor<'a> = dyn FnMut(&'static str, &SignalId, PortType) + 'a;

pub(crate) struct Binding<C: Calculation> {
    pub signal: C,
    inputs: Vec<Vec<SignalId>>,
}

impl<C: Calculation> Binding<C> {
    pub fn visit(&self, visit: &mut InputVisitor<'_>) {
        for (spec, ids) in Ports::<C>::inputs().zip(&self.inputs) {
            for id in ids { visit(spec.key, id, spec.value); }
        }
    }

    pub fn resolve(&self, first: usize, ctx: &SignalContext, storage: &mut Storage) -> Slots<C> {
        // Reserve the reusable publication slot before the first event.
        for (i, port) in Ports::<C>::OUTPUTS.iter().enumerate() {
            if matches!(port.value, PortType::Integer | PortType::Text) {
                storage.values[first + i] = Some(Box::<SignalValue>::default());
            }
        }
        let index = |id: &SignalId| ctx.signal_indices[id] as u32;
        let inputs = Ports::<C>::inputs().zip(&self.inputs).flat_map(|(spec, ids)| {
            let offsets = if matches!(spec.kind, Kind::List) {
                let start = storage.lists.len();
                storage.lists.extend(ids.iter().map(index));
                [start as u32, ids.len() as u32]
            } else {
                [ids.first().map_or(storage.visible as u32, index), 0]
            };
            offsets.into_iter().take(spec.width())
        });
        let outputs = (first..first + Ports::<C>::OUTPUTS.len()).map(|slot| slot as u32);
        Slots::<C>::from_iter(outputs.chain(inputs))
    }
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

pub(crate) fn build<C: Calculation>(config: &SignalConfig) -> Result<Binding<C>, BuildError> {
    let signal = C::build(config)?;
    if let Some(gate) = signal.subscriptions().gate
        && !Ports::<C>::inputs().any(|p| p.key == gate && matches!(p.kind, Kind::One | Kind::Optional)
            && matches!(p.value, PortType::Number))
    {
        return Err(BuildError::invalid(config, gate, "gating clock must be a numeric input"));
    }
    let inputs = Ports::<C>::inputs().map(|spec| {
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
    }).collect::<Result<_, _>>()?;
    Ok(Binding { signal, inputs })
}

const VALID: u8 = 1;
const EMITTED: u8 = 2;
const INVALID: u8 = 4;
const COLUMN: u8 = 8;
type Stored = Option<Box<dyn Any>>;

pub(crate) struct Storage {
    visible: usize,
    values: Vec<Stored>,
    lists: Vec<u32>,
}

impl Storage {
    pub fn new(visible: usize) -> Self {
        Self { visible, values: (0..visible).map(|_| None).collect(), lists: vec![] }
    }

    pub fn finish(&mut self, ctx: &mut SignalContext) {
        // Even a list offset or length used as a scalar by a manual impl must fit.
        let len = self.visible.max(self.lists.len()) + 1;
        assert!(u32::try_from(len).is_ok());
        ctx.numeric.resize(len, Cell::new(f64::NAN));
    }

    #[inline(always)]
    pub fn call<'a>(&'a mut self, ctx: &'a SignalContext, slots: &'a [u32], flags: &'a [Cell<u8>]) -> Call<'a> {
        // Every node has an output. Topological order puts all its inputs before it.
        let (inputs, outputs) = self.values.split_at_mut(slots[0] as usize);
        Call { ctx, numbers: &ctx.numeric, slots, flags, lists: &self.lists, inputs,
            outputs: Cell::from_mut(outputs).as_slice_of_cells() }
    }

    pub fn finish_formula(&mut self, ctx: &mut SignalContext, index: usize, value: Option<f64>) -> SignalUpdate {
        if let Some(n) = value { ctx.numeric[index].set(n); }
        self.finish_output(ctx, index, &Output::<f64>::SPEC, if value.is_some() { VALID } else { INVALID })
    }

    #[inline(always)]
    pub fn finish_output(&mut self, ctx: &mut SignalContext, index: usize, spec: &Spec, bits: u8) -> SignalUpdate {
        // SAFETY: only visible slots can set a change flag.
        let (snapshot, n) = unsafe {
            (ctx.snapshots.get_unchecked_mut(index), ctx.numeric.get_unchecked(index))
        };
        let valid = bits & VALID != 0;
        let mut update = SignalUpdate { validity_changed: snapshot.is_valid != valid,
            value_dirty: valid && bits & EMITTED != 0 };
        snapshot.is_valid = valid;
        if matches!(spec.value, PortType::Named(_)) { return update; }
        if !valid {
            n.set(f64::NAN);
        } else if bits & COLUMN != 0 {
            let value = self.values[index].as_mut().unwrap().downcast_mut::<SignalValue>().unwrap();
            update.value_dirty |= snapshot.value != *value;
            if update.value_dirty { std::mem::swap(&mut snapshot.value, value); }
            n.set(SignalContext::numeric_value(snapshot));
        } else if let SignalValue::Number(old) = &mut snapshot.value {
            update.value_dirty |= *old != n.get();
            if update.value_dirty || update.validity_changed { *old = n.get(); } else { n.set(*old); }
        }
        update
    }
}

#[doc(hidden)]
pub struct Call<'a> {
    ctx: &'a SignalContext,
    numbers: &'a [Cell<f64>],
    slots: &'a [u32],
    flags: &'a [Cell<u8>],
    lists: &'a [u32],
    inputs: &'a [Stored],
    outputs: &'a [Cell<Stored>],
}

impl<'a> Call<'a> {
    #[inline(always)]
    pub fn port<T: Port<'a>>(&'a self, next: &mut [usize; 2]) -> T {
        let cursor = &mut next[T::SPEC.is_output() as usize];
        let start = *cursor;
        *cursor += T::SPEC.width();
        T::view(self, start)
    }
    fn extra(&self, ordinal: usize) -> &Cell<Stored> {
        &self.outputs[self.slots[ordinal] as usize - self.inputs.len()]
    }
}

#[doc(hidden)]
pub struct Resolved<'a, T: ValueKind> {
    source: T::Source<'a>,
    index: usize,
}

pub struct Input<'a, T: ValueKind> {
    slot: Resolved<'a, T>,
    fired: &'a [u64],
}

impl<'a, T: ValueKind> Input<'a, T> {
    #[inline(always)]
    pub fn get(self) -> Option<T::Read<'a>> { T::read(self.slot) }
    pub fn cloned(self) -> Option<T> where T: PortValue { self.get().map(T::capture) }
    pub fn is_valid(self) -> bool { self.get().is_some() }
    pub fn fired(self) -> Option<T::Read<'a>> {
        let word = self.fired.get(self.slot.index / 64)?;
        if word & (1 << (self.slot.index % 64)) != 0 { self.get() } else { None }
    }
}

impl Input<'_, f64> {
    pub fn active(self) -> bool { self.get().is_some_and(|n| n != 0.0) }
}

impl<'a, T: ValueKind> Port<'a> for Input<'a, T> {
    const SPEC: Spec = Spec::new(Kind::One, T::TYPE);
    #[inline(always)]
    fn view(call: &'a Call<'a>, ordinal: usize) -> Self {
        let slot = Resolved { source: T::source(call), index: call.slots[ordinal] as usize };
        Self { slot, fired: &call.ctx.fired }
    }
}

impl<'a, T: ValueKind> Port<'a> for Option<Input<'a, T>> {
    const SPEC: Spec = Spec::new(Kind::Optional, T::TYPE);
    fn view(call: &'a Call<'a>, ordinal: usize) -> Self {
        let input = Input::view(call, ordinal);
        (input.slot.index < call.ctx.snapshots.len()).then_some(input)
    }
}

pub struct Inputs<'a, T: ValueKind> {
    slots: &'a [u32],
    source: T::Source<'a>,
}

impl<'a, T: ValueKind> Port<'a> for Inputs<'a, T> {
    const SPEC: Spec = Spec::new(Kind::List, T::TYPE);
    fn view(call: &'a Call<'a>, ordinal: usize) -> Self {
        let start = call.slots[ordinal] as usize;
        let len = call.slots[ordinal + 1] as usize;
        Self { slots: &call.lists[start..start + len], source: T::source(call) }
    }
}

impl<'a, T: ValueKind> Inputs<'a, T> {
    pub fn len(self) -> usize { self.slots.len() }
    pub fn is_empty(self) -> bool { self.slots.is_empty() }
    #[inline(always)]
    fn at(self, slot: u32) -> Option<T::Read<'a>> {
        T::read(Resolved { source: self.source, index: slot as usize })
    }
    #[inline(always)]
    pub fn get(self, index: usize) -> Option<T::Read<'a>> { self.at(*self.slots.get(index)?) }
    pub fn iter(self) -> impl ExactSizeIterator<Item = Option<T::Read<'a>>> {
        self.slots.iter().map(move |&s| self.at(s))
    }
}

/// Shared depth calculations for the current book update.
#[derive(Clone, Copy)]
pub struct BookPricing<'a>(&'a SignalContext);
impl<'a> Port<'a> for BookPricing<'a> {
    const SPEC: Spec = Spec::new(Kind::Context, PortType::Number);
    fn view(call: &'a Call<'a>, _: usize) -> Self { Self(call.ctx) }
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
impl<'a> Port<'a> for OwnOrders<'a> {
    const SPEC: Spec = Spec::new(Kind::Context, PortType::Number);
    fn view(call: &'a Call<'a>, _: usize) -> Self { Self(call.ctx, call.slots[0]) }
}
impl<'a> OwnOrders<'a> {
    pub fn get(self, instrument: &InstrumentId) -> Option<&'a crate::OwnRestingOrders> {
        self.0.own_resting_orders(instrument)
    }

    pub(crate) fn best(self, instrument: &InstrumentId) -> (Option<crate::AdjustedLevel>, Option<crate::AdjustedLevel>) {
        self.0.adjusted_books[instrument].best()
    }

    /// The level after removing our resting orders, best first on each side.
    pub fn level(self, instrument: &InstrumentId, side: monte_core::Side, index: usize) -> Option<crate::AdjustedLevel> {
        self.0.adjusted_books.get(instrument)?.reader_level(self.1, side, index)
    }
}

#[derive(Clone, Copy)]
pub struct Now<'a>(&'a SignalContext);
impl<'a> Port<'a> for Now<'a> {
    const SPEC: Spec = Spec::new(Kind::Context, PortType::Number);
    fn view(call: &'a Call<'a>, _: usize) -> Self { Self(call.ctx) }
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
pub struct Subscriptions<'a> {
    pub book: &'a [InstrumentId],
    pub book_reach: crate::BookReach,
    pub trade: &'a [InstrumentId],
    pub scalar: &'a [InstrumentId],
    pub market_data: Option<(&'a [InstrumentId], crate::MarketDataUpdateFilter)>,
    pub own_orders: Option<(&'a [InstrumentId], [usize; 2])>,
    pub single_book: bool,
    pub candle: &'a [InstrumentId],
    pub clock: Option<u64>,
    pub now: bool,
    pub change: bool,
    pub gate: Option<&'static str>,
    pub before: bool,
}
impl<'a> Subscriptions<'a> {
    pub(crate) fn feeds(&self) -> impl Iterator<Item = &'a InstrumentId> {
        let raw = self.market_data.map_or(&[][..], |(instruments, _)| instruments);
        let own = self.own_orders.map_or(&[][..], |(instruments, _)| instruments);
        self.book.iter().chain(self.trade).chain(self.scalar).chain(raw).chain(own)
    }
}

pub struct Output<'a, T: ValueKind> {
    cell: &'a T::Cell,
    flags: &'a Cell<u8>,
}

macro_rules! copy_port {
    ($name:ident) => {
        impl<T: ValueKind> Copy for $name<'_, T> {}
        impl<T: ValueKind> Clone for $name<'_, T> { fn clone(&self) -> Self { *self } }
    };
}
copy_port!(Resolved);
copy_port!(Input);
copy_port!(Inputs);

impl<'a, T: ValueKind> Port<'a> for Output<'a, T> {
    const SPEC: Spec = Spec::new(Kind::Output, T::TYPE);
    #[inline(always)]
    fn view(call: &'a Call<'a>, ordinal: usize) -> Self {
        Self { cell: T::cell(call, ordinal), flags: &call.flags[ordinal] }
    }
}

// A custom output shares its cell with the graph, not with its inputs. Keep
// ownership of the allocation until the mutable borrow of the port ends.
struct StoredMut<'a, T: Value> {
    cell: &'a Cell<Stored>,
    value: Option<Box<T>>,
}

impl<T: Value> std::ops::Deref for StoredMut<'_, T> {
    type Target = T;
    fn deref(&self) -> &T { self.value.as_deref().unwrap() }
}

impl<T: Value> std::ops::DerefMut for StoredMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T { self.value.as_deref_mut().unwrap() }
}

impl<T: Value> Drop for StoredMut<'_, T> {
    fn drop(&mut self) { self.cell.set(Some(self.value.take().unwrap())); }
}

impl<T: Value> Output<'_, T> {
    /// Publish the stored value and wake readers, even if it compares equal.
    pub fn trigger(self) { self.flags.set(VALID | EMITTED); }

    /// Mutate the stored value in place without publishing or changing validity.
    pub fn untriggered_mut(&mut self) -> impl std::ops::DerefMut<Target = T> + '_ where T: Default {
        let value = self.cell.take().map_or_else(Box::<T>::default, |v| v.downcast::<T>().unwrap());
        StoredMut { cell: self.cell, value: Some(value) }
    }

    /// Mutate the stored value in place and publish it after this callback.
    pub fn triggered_mut(&mut self) -> impl std::ops::DerefMut<Target = T> + '_ where T: Default {
        self.flags.set(VALID | EMITTED);
        self.untriggered_mut()
    }
}

impl<T: ValueKind> Output<'_, T> {
    #[inline(always)]
    pub fn set(self, value: T) where T: PartialEq {
        value.store(self, Some(T::eq));
    }
    #[inline(always)]
    pub fn emit(self, value: T) {
        value.store(self, None);
    }
    pub fn invalidate(self) {
        self.flags.set(INVALID);
    }
    pub fn set_or_invalidate(self, value: Option<T>) where T: PartialEq {
        match value { Some(value) => self.set(value), None => self.invalidate() }
    }
    pub fn emit_or_invalidate(self, value: Option<T>) {
        match value { Some(value) => self.emit(value), None => self.invalidate() }
    }
}
