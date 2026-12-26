use crate::{BuildError, Calculation, SignalContext, SignalUpdate, SignalValue};
pub use monte_config::SignalConfig;
use monte_core::{InstrumentId, SignalId};
use serde::Serialize;
use std::any::{Any, TypeId};
use std::cell::Cell;

/// Opt a Rust type into `Input<T>` and `Output<T>`.
pub trait CustomValue: 'static { const NAME: &'static str; }

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct ValueType {
    pub(crate) id: TypeId,
    pub(crate) name: &'static str,
    commit: fn(&mut dyn Any, bool) -> bool,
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
    const TYPE: Option<ValueType> = None;
    #[inline(always)]
    fn store(self, out: Output<'_, Self>, equal: Option<fn(&Self, &Self) -> bool>) {
        if !self.is_finite() { return out.invalidate(); }
        let cell = out.cell.unwrap();
        if equal.is_some() && cell.get() == self && out.flags.get() == 0 { return; }
        cell.set(self);
        out.flags.set(if equal.is_some() { VALID } else { VALID | EMITTED });
    }
}

impl ValueKind for SignalValue {
    type Cell = Cell<Value>;
    type Read<'a> = &'a SignalValue;
    type Source<'a> = &'a SignalContext;
    fn source<'a>(call: &'a Call<'a>) -> Self::Source<'a> { call.ctx }
    fn read(input: Resolved<'_, Self>) -> Option<&SignalValue> {
        input.source.snapshot_by_index(input.index).filter(|s| s.is_valid).map(|s| &s.value)
    }
    fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell { call.extra(ordinal) }
    const TEXT: bool = true;
    const TYPE: Option<ValueType> = None;
    #[inline(always)]
    fn store(self, out: Output<'_, Self>, equal: Option<fn(&Self, &Self) -> bool>) {
        if matches!(self, Self::Number(n) if !n.is_finite()) { return out.invalidate(); }
        let cell = out.cell.unwrap();
        let mut data = cell.take().unwrap_or_else(|| Box::<Self>::default());
        *data.downcast_mut::<Self>().unwrap() = self;
        cell.set(Some(data));
        out.flags.set(if equal.is_some() { VALID } else { VALID | EMITTED });
    }
}

// Keep the published value until the handler returns. A later write can undo a set.
struct Versions<T> { current: Option<T>, next: Option<T> }

impl<T: CustomValue> ValueKind for T {
    type Cell = Cell<Value>;
    type Read<'a> = &'a T;
    type Source<'a> = &'a Call<'a>;
    fn source<'a>(call: &'a Call<'a>) -> Self::Source<'a> { call }
    fn read(input: Resolved<'_, Self>) -> Option<&T> {
        input.source.ctx.snapshot_by_index(input.index).filter(|s| s.is_valid)?;
        input.source.inputs.get(input.index)?.as_ref()?.downcast_ref::<Versions<T>>()?.current.as_ref()
    }
    fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell { call.extra(ordinal) }
    const TYPE: Option<ValueType> = Some(ValueType {
        id: TypeId::of::<T>(), name: T::NAME,
        commit: |data, valid| {
            let v = data.downcast_mut::<Versions<T>>().unwrap();
            let Some(next) = v.next.take() else { return false };
            if valid { v.current = Some(next); }
            valid
        },
    });
    #[inline(always)]
    fn store(self, out: Output<'_, Self>, equal: Option<fn(&Self, &Self) -> bool>) {
        let cell = out.cell.unwrap();
        let mut data = cell.take().unwrap_or_else(|| Box::new(Versions::<T> { current: None, next: None }));
        let v = data.downcast_mut::<Versions<T>>().unwrap();
        if equal.is_some_and(|eq| v.current.as_ref().is_some_and(|old| eq(old, &self))) {
            v.next = None;
        } else {
            v.next = Some(self);
        }
        cell.set(Some(data));
        out.flags.set(if equal.is_some() { VALID } else { VALID | EMITTED });
    }
}

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct Spec {
    pub(crate) key: &'static str,
    pub(crate) value: Option<ValueType>,
    kind: Kind,
    text: bool,
    default: bool,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind { One, Optional, List, Now, Output }

impl Spec {
    const fn new(kind: Kind, value: Option<ValueType>) -> Self {
        Self { key: "", value, kind, text: false, default: false }
    }
    pub const fn named(self, key: &'static str, default: bool) -> Self {
        assert!(self.is_output() || !default, "expected an output");
        Self { key, default, ..self }
    }
    fn describe(&self, named: bool) -> PortSchema {
        let ty = match self.value {
            Some(ty) => PortType::Custom(ty.name),
            None if self.text => PortType::Scalar,
            None => PortType::Number,
        };
        PortSchema { name: named.then_some(self.key), ty }
    }
    pub const fn is_output(&self) -> bool { matches!(self.kind, Kind::Output) }
    const fn width(&self) -> usize {
        match self.kind { Kind::Now => 0, Kind::List => 2, _ => 1 }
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
        Self::PORTS.iter().filter(|p| !matches!(p.kind, Kind::Now | Kind::Output))
    }
    fn view(call: &'a Call<'a>) -> Self;
    fn for_each_output(visit: impl FnMut(usize));
}

pub(crate) type Ports<C> = <C as Calculation>::Io<'static>;
pub(crate) type Slots<C> = <Ports<C> as Io<'static>>::Slots;

// A hand-written Io may choose the array length, but only the graph fills it.
mod layout {
    use super::{Call, Cell, Output, Resolved, ValueType};

    pub trait ValueKind: Sized + 'static {
        type Cell;
        type Read<'a>;
        type Source<'a>: Copy;
        fn source<'a>(call: &'a Call<'a>) -> Self::Source<'a>;
        fn read(input: Resolved<'_, Self>) -> Option<Self::Read<'_>>;
        fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell;
        const TEXT: bool = false;
        const TYPE: Option<ValueType>;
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

pub(crate) type InputVisitor<'a> = dyn FnMut(&str, &SignalId, Option<ValueType>) + 'a;
pub(crate) const UNUSED: usize = usize::MAX;

pub(crate) struct Binding<C: Calculation> {
    pub signal: C,
    pub outputs: Vec<usize>,
    inputs: Vec<Vec<SignalId>>,
}

impl<C: Calculation> Binding<C> {
    pub fn visit(&self, visit: &mut InputVisitor<'_>) {
        for (spec, ids) in Ports::<C>::inputs().zip(&self.inputs) {
            for id in ids { visit(spec.key, id, spec.value); }
        }
    }

    pub fn resolve(&self, ctx: &SignalContext, storage: &mut Storage) -> Slots<C> {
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
        let outputs = self.outputs.iter().map(|&slot| (if slot == UNUSED { storage.visible } else { slot }) as u32);
        Slots::<C>::from_iter(outputs.chain(inputs))
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum PortType { Number, Scalar, #[serde(untagged)] Custom(&'static str) }

#[derive(Clone, Serialize)]
struct PortSchema {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'static str>,
    #[serde(rename = "type")]
    ty: PortType,
}

#[derive(Clone, Serialize)]
struct InputSchema {
    #[serde(flatten)]
    port: PortSchema,
    kind: Kind,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    omit_default: bool,
}

#[derive(Clone, Serialize)]
#[serde(untagged)]
enum Outputs {
    One(PortSchema),
    Many {
        key: &'static str,
        choices: Vec<PortSchema>,
        #[serde(skip_serializing_if = "Option::is_none")]
        default: Option<&'static str>,
    },
}

#[derive(Clone, Serialize)]
pub struct SignalSchema {
    name: &'static str,
    doc: &'static str,
    args: Vec<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    keyword_only: Vec<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    inputs: Vec<InputSchema>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    params: Vec<crate::params::ParamSchema>,
    outputs: Outputs,
}

#[doc(hidden)]
pub fn schema<C: Calculation, P: crate::params::Params>(
    doc: &'static str, args: &[&'static str], keyword_only: &'static [&'static str], omit: &[&str],
) -> SignalSchema {
    let inputs: Vec<_> = Ports::<C>::inputs().map(|s| InputSchema {
        port: s.describe(true), kind: s.kind, omit_default: omit.contains(&s.key),
    }).collect();
    for key in omit {
        assert!(inputs.iter().any(|input| input.port.name == Some(*key) && matches!(input.kind, Kind::Optional)),
            "{}: omit_default({key}) requires an optional input", C::NAME);
    }
    let mut params = Vec::new();
    P::describe(&mut params);
    let ports = Ports::<C>::OUTPUTS;
    let outputs = match crate::selector::<C>() {
        None => Outputs::One(ports[0].describe(false)),
        Some(key) => Outputs::Many {
            key, choices: ports.iter().map(|s| s.describe(true)).collect(),
            default: ports.iter().find(|s| s.default).map(|s| s.key),
        },
    };
    let fields = Ports::<C>::inputs().map(|s| (s.key, matches!(s.kind, Kind::Optional)))
        .chain(params.iter().map(|p| (p.name, p.default.is_some())))
        .chain(crate::selector::<C>().map(|key| (key, ports.iter().any(|s| s.default))));
    let mut seen = std::collections::BTreeSet::new();
    let properties = ports.iter().filter(|_| ports.len() > 1).map(|s| s.key);
    for name in fields.clone().map(|(name, _)| name).chain(properties) {
        assert!(seen.insert(name), "{}: duplicate field {name:?}", C::NAME);
        assert!(!matches!(name, "name" | "params" | "id" | "signal_type" | "to_json" | "dependencies" | "closure"
            | "readable_str" | "required_instruments" | "instruments" | "self" | "super" | "_defaults"
            | "_instrument_fields"), "{}: field {name:?} is reserved by Signal", C::NAME);
    }
    let args = if args.is_empty() {
        let mut positional: Vec<_> = fields.filter(|(name, _)| !keyword_only.contains(name)).collect();
        positional.sort_by_key(|&(_, has_default)| has_default);
        positional.into_iter().map(|(name, _)| name).collect()
    } else { args.to_vec() };
    SignalSchema { name: C::NAME, doc, args, keyword_only: keyword_only.to_vec(), inputs, params, outputs }
}

pub(crate) fn build<C: Calculation>(config: &SignalConfig) -> Result<(Binding<C>, usize), BuildError> {
    let output = select_output::<C>(config)?;
    let signal = C::build(config)?;
    let inputs = Ports::<C>::inputs().map(|spec| {
        let key = spec.key;
        match spec.kind {
            Kind::List => crate::required_signal_id_array_param(config, key),
            Kind::Optional if config.params.get(key).is_none_or(serde_json::Value::is_null) => Ok(vec![]),
            Kind::Optional if !config.params[key].is_string() => Err(BuildError::invalid(config, key, "must be a signal id string or null")),
            _ => crate::required_signal_id_param(config, key).map(|id| vec![id]),
        }
    }).collect::<Result<_, _>>()?;
    Ok((Binding { signal, inputs, outputs: Vec::new() }, output))
}

fn select_output<C: Calculation>(config: &SignalConfig) -> Result<usize, BuildError> {
    let Some(key) = crate::selector::<C>() else { return Ok(0) };
    if !config.params.contains_key(key) && let Some(index) = Ports::<C>::OUTPUTS.iter().position(|o| o.default) {
        return Ok(index);
    }
    let selected = crate::required_string_param(config, key)?;
    if let Some(index) = Ports::<C>::OUTPUTS.iter().position(|o| o.key == selected) {
        return Ok(index);
    }
    let (last, rest) = Ports::<C>::OUTPUTS.split_last().unwrap();
    let names = rest.iter().map(|o| o.key).collect::<Vec<_>>().join(", ");
    let comma = if rest.len() > 1 { "," } else { "" };
    Err(BuildError::invalid(config, key, format!("must be {names}{comma} or {}, got {selected}", last.key)))
}

const VALID: u8 = 1;
const EMITTED: u8 = 2;
const INVALID: u8 = 4;
type Value = Option<Box<dyn Any>>;

pub(crate) struct Storage {
    visible: usize,
    values: Vec<Value>,
    lists: Vec<u32>,
}

impl Storage {
    pub fn new(visible: usize) -> Self {
        Self { visible, values: (0..=visible).map(|_| None).collect(), lists: vec![] }
    }

    pub fn finish(&mut self, ctx: &mut SignalContext) {
        // Even a list offset or length used as a scalar by a manual impl must fit.
        let len = self.visible.max(self.lists.len()) + 1;
        assert!(u32::try_from(len).is_ok());
        ctx.numeric.resize(len, Cell::new(f64::NAN));
    }

    #[inline(always)]
    pub fn call<'a>(&'a mut self, ctx: &'a SignalContext, slots: &'a [u32], flags: &'a [Cell<u8>], lead: usize) -> Call<'a> {
        // SAFETY: the node's lead is visible; values has one entry per visible slot plus the sink.
        let (inputs, outputs) = unsafe { self.values.split_at_mut_unchecked(lead) };
        Call { ctx, numbers: &ctx.numeric, slots, flags, lists: &self.lists, inputs,
            outputs: Cell::from_mut(outputs).as_slice_of_cells() }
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
        if let Some(custom) = spec.value {
            if let Some(data) = self.values[index].as_deref_mut() {
                update.value_dirty = (custom.commit)(data, valid);
            }
        } else if !valid {
            n.set(f64::NAN);
        } else if spec.text {
            let value = self.values[index].as_mut().unwrap().downcast_mut::<SignalValue>().unwrap();
            update.value_dirty |= snapshot.value != *value;
            if update.value_dirty { std::mem::swap(&mut snapshot.value, value); }
            n.set(SignalContext::numeric_value(snapshot));
        } else if let SignalValue::Number(old) = &mut snapshot.value {
            update.value_dirty |= *old != n.get();
            if update.value_dirty { *old = n.get(); } else { n.set(*old); }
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
    inputs: &'a [Value],
    outputs: &'a [Cell<Value>],
}

impl<'a> Call<'a> {
    #[inline(always)]
    pub fn port<T: Port<'a>>(&'a self, next: &mut [usize; 2]) -> T {
        let cursor = &mut next[T::SPEC.is_output() as usize];
        let start = *cursor;
        *cursor += T::SPEC.width();
        T::view(self, start)
    }
    fn extra(&self, ordinal: usize) -> &Cell<Value> {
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
    const SPEC: Spec = Spec { text: T::TEXT, ..Spec::new(Kind::One, T::TYPE) };
    #[inline(always)]
    fn view(call: &'a Call<'a>, ordinal: usize) -> Self {
        let slot = Resolved { source: T::source(call), index: call.slots[ordinal] as usize };
        Self { slot, fired: &call.ctx.fired }
    }
}

impl<'a, T: ValueKind> Port<'a> for Option<Input<'a, T>> {
    const SPEC: Spec = Spec { text: T::TEXT, ..Spec::new(Kind::Optional, T::TYPE) };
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
    const SPEC: Spec = Spec { text: T::TEXT, ..Spec::new(Kind::List, T::TYPE) };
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

#[derive(Clone, Copy)]
pub struct Now<'a>(&'a SignalContext);
impl<'a> Port<'a> for Now<'a> {
    const SPEC: Spec = Spec::new(Kind::Now, None);
    fn view(call: &'a Call<'a>, _: usize) -> Self { Self(call.ctx) }
}
impl Now<'_> {
    pub fn ns(self) -> u64 { self.0.now_ns() }
}

#[doc(hidden)]
#[derive(Default)]
pub struct Subscriptions<'a> {
    pub book: Option<&'a InstrumentId>,
    pub trade: Option<&'a InstrumentId>,
    pub market_data: Option<(&'a InstrumentId, crate::MarketDataUpdateFilter)>,
    pub now: bool,
    pub before: bool,
}

pub struct Output<'a, T: ValueKind> {
    cell: Option<&'a T::Cell>,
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
copy_port!(Output);

impl<'a, T: ValueKind> Port<'a> for Output<'a, T> {
    const SPEC: Spec = Spec { text: T::TEXT, ..Spec::new(Kind::Output, T::TYPE) };
    #[inline(always)]
    fn view(call: &'a Call<'a>, ordinal: usize) -> Self {
        let index = call.slots[ordinal] as usize;
        let cell = (index < call.ctx.snapshots.len()).then(|| T::cell(call, ordinal));
        Self { cell, flags: &call.flags[ordinal] }
    }
}

impl<T: ValueKind> Output<'_, T> {
    pub fn is_used(&self) -> bool { self.cell.is_some() }
    #[inline(always)]
    pub fn set(self, value: T) where T: PartialEq {
        if self.is_used() { value.store(self, (self.flags.get() & EMITTED == 0).then_some(T::eq)); }
    }
    #[inline(always)]
    pub fn emit(self, value: T) {
        if self.is_used() { value.store(self, None); }
    }
    pub fn invalidate(self) {
        if self.is_used() { self.flags.set((self.flags.get() & EMITTED) | INVALID); }
    }
    pub fn set_or_invalidate(self, value: Option<T>) where T: PartialEq {
        match value { Some(value) => self.set(value), None => self.invalidate() }
    }
    pub fn emit_or_invalidate(self, value: Option<T>) {
        match value { Some(value) => self.emit(value), None => self.invalidate() }
    }
}
