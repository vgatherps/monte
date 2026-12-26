use crate::{BuildError, Calculation, SignalContext, SignalSnapshot, SignalUpdate, SignalValue};
pub use monte_config::SignalConfig;
use monte_core::{InstrumentId, SignalId};
use std::any::{Any, TypeId, type_name};
use std::cell::Cell;
use std::marker::PhantomData;

/// Opt a Rust type into `Input<T>` and `Output<T>`.
pub trait CustomValue: PartialEq + 'static {}

#[derive(Clone, Copy)]
pub struct ValueType {
    pub(crate) id: TypeId,
    pub(crate) name: fn() -> &'static str,
}

impl ValueKind for f64 {
    type Cell = Cell<f64>;
    #[inline(always)]
    fn valid(out: Output<'_, Self>) -> bool {
        !out.cell.get().is_nan() || out.ctx.snapshots[out.index].is_valid
    }
    #[inline(always)]
    fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell {
        let index = call.slots[ordinal] as usize;
        // SAFETY: the checked ordinal selects a graph-owned, resolved offset.
        unsafe { call.ctx.numeric.get_unchecked(index) }
    }
    const TYPE: Option<ValueType> = None;
    #[inline(always)]
    fn store(self, out: Output<'_, Self>, emit: bool) -> u8 {
        debug_assert!(self.is_finite(), "non-finite signal output: {self}");
        let old = out.cell.get();
        if !emit && old == self { return 0; }
        let mut changes = DIRTY;
        if old.is_nan() {
            let snapshot = &out.ctx.snapshots[out.index];
            if !snapshot.is_valid { changes |= TOGGLED; }
            if !emit && let SignalValue::Number(previous) = snapshot.value && previous == self {
                out.cell.set(previous);
                return changes & TOGGLED;
            }
        }
        out.cell.set(self);
        changes
    }
}

impl ValueKind for SignalValue {
    type Cell = Cell<Value>;
    fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell { call.extra(ordinal) }
    const TEXT: bool = true;
    const TYPE: Option<ValueType> = None;
    fn store(self, out: Output<'_, Self>, emit: bool) -> u8 {
        debug_assert!(!matches!(self, Self::Number(n) if !n.is_finite()), "non-finite signal output: {self:?}");
        out.replace(self, emit)
    }
}

impl<T: CustomValue> ValueKind for T {
    type Cell = Cell<Value>;
    fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell { call.extra(ordinal) }
    const TYPE: Option<ValueType> = Some(ValueType { id: TypeId::of::<T>(), name: type_name::<T> });
    fn store(self, out: Output<'_, Self>, emit: bool) -> u8 { out.replace(self, emit) }
}

pub struct OutputSpec {
    pub name: &'static str,
    pub initial: Option<f64>,
    pub(crate) value: Option<ValueType>,
    text: bool,
}

pub struct InputSpec {
    pub key: &'static str,
    value: Option<ValueType>,
    kind: Kind,
}

enum Kind { One, Optional, List, Now }

impl InputSpec {
    #[doc(hidden)]
    pub const fn width(&self) -> usize { if matches!(self.kind, Kind::List) { 2 } else { 1 } }
}

pub trait Ports: Sized {
    type Fields: 'static;
    type Slots: layout::Array;
    const INPUTS: &'static [InputSpec];
    const OUTPUTS: &'static [OutputSpec];
    fn for_each_output(visit: impl FnMut(usize));
    const DEFAULT_OUTPUT: Option<usize> = None;
}

// Only the graph constructs or reads the offsets. Even a hand-written Ports
// impl chooses only the array length, never its contents.
mod layout {
    use super::{Call, Cell, Output, ValueType};

    pub trait ValueKind: Sized + 'static {
        type Cell;
        fn cell<'a>(call: &'a Call<'a>, ordinal: usize) -> &'a Self::Cell;
        const TEXT: bool = false;
        fn valid(out: Output<'_, Self>) -> bool { out.ctx.snapshots[out.index].is_valid }
        const TYPE: Option<ValueType>;
        fn store(self, out: Output<'_, Self>, emit: bool) -> u8;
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

pub type InputVisitor<'a> = dyn FnMut(&str, &SignalId, Option<ValueType>) + 'a;
pub(crate) const UNUSED: usize = usize::MAX;

pub(crate) struct Binding<C: Calculation> {
    pub fields: C::Fields,
    pub outputs: Vec<usize>,
    inputs: Vec<Vec<SignalId>>,
}

impl<C: Calculation> Binding<C> {
    pub fn visit(&self, visit: &mut InputVisitor<'_>) {
        for (spec, ids) in C::INPUTS.iter().zip(&self.inputs) {
            for id in ids { visit(spec.key, id, spec.value); }
        }
    }

    pub fn resolve(&self, ctx: &SignalContext, storage: &mut Storage) -> C::Slots {
        let index = |id: &SignalId| ctx.signal_indices[id] as u32;
        let inputs = C::INPUTS.iter().zip(&self.inputs).flat_map(|(spec, ids)| {
            let offsets = if matches!(spec.kind, Kind::List) {
                let start = storage.lists.len();
                storage.lists.extend(ids.iter().map(index));
                [start as u32, ids.len() as u32]
            } else {
                [ids.first().map_or(storage.visible as u32, index), 0]
            };
            offsets.into_iter().take(spec.width())
        });
        let outputs = C::OUTPUTS.iter().zip(&self.outputs).map(|(spec, &slot)| {
            if slot == UNUSED { return storage.visible as u32; }
            if spec.text {
                storage.values[slot] = Some(Box::new(SignalValue::Number(spec.initial.unwrap_or(0.0))));
            }
            slot as u32
        });
        C::Slots::from_iter(outputs.chain(inputs))
    }
}

pub(crate) fn build<C: Calculation>(config: &SignalConfig) -> Result<(Binding<C>, usize), BuildError> {
    let output = select_output::<C>(config)?;
    let fields = C::fields(config)?;
    let inputs = C::INPUTS.iter().map(|spec| {
        let key = spec.key;
        match spec.kind {
            Kind::Now => Ok(vec![]),
            Kind::List => crate::required_signal_id_array_param(config, key),
            Kind::Optional if config.params.get(key).is_none_or(serde_json::Value::is_null) => Ok(vec![]),
            Kind::Optional if !config.params[key].is_string() => Err(BuildError::invalid(config, key, "must be a signal id string or null")),
            _ => crate::required_signal_id_param(config, key).map(|id| vec![id]),
        }
    }).collect::<Result<_, _>>()?;
    Ok((Binding { fields, inputs, outputs: Vec::new() }, output))
}

fn select_output<C: Calculation>(config: &SignalConfig) -> Result<usize, BuildError> {
    let Some(key) = crate::selector::<C>() else { return Ok(0) };
    if let Some(index) = C::DEFAULT_OUTPUT && !config.params.contains_key(key) {
        return Ok(index);
    }
    let selected = crate::required_string_param(config, key)?;
    if let Some(index) = C::OUTPUTS.iter().position(|o| o.name == selected) {
        return Ok(index);
    }
    let (last, rest) = C::OUTPUTS.split_last().unwrap();
    let names = rest.iter().map(|o| o.name).collect::<Vec<_>>().join(", ");
    let comma = if rest.len() > 1 { "," } else { "" };
    Err(BuildError::invalid(config, key, format!("must be {names}{comma} or {}, got {selected}", last.name)))
}

const VALID: u8 = 1;
const WRITTEN: u8 = 2;
const DIRTY: u8 = 4;
const TOGGLED: u8 = 8;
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
        Call { ctx, slots, flags, lists: &self.lists, inputs,
            outputs: Cell::from_mut(outputs).as_slice_of_cells() }
    }

    #[inline(always)]
    pub fn finish_output(&self, ctx: &mut SignalContext, index: usize, spec: &OutputSpec, bits: u8) {
        let valid = bits & VALID != 0;
        // SAFETY: an unused output only sets WRITTEN. A change comes from a
        // visible graph slot, or the node's own visible index for one output.
        let (snapshot, n) = unsafe {
            (ctx.snapshots.get_unchecked_mut(index), ctx.numeric.get_unchecked(index))
        };
        snapshot.is_valid = valid;
        if spec.text {
            // SAFETY: values covers every visible slot, just like snapshots.
            let value = unsafe { self.values.get_unchecked(index) };
            snapshot.value = value.as_ref().unwrap().downcast_ref::<SignalValue>().unwrap().clone();
            n.set(SignalContext::numeric_value(snapshot));
        } else if spec.value.is_none() {
            if let SignalValue::Number(old) = &mut snapshot.value { *old = n.get(); }
            if !valid { n.set(f64::NAN); }
        }
    }
}

#[inline(always)]
pub(super) fn update(bits: u8) -> Option<SignalUpdate> {
    (bits & (DIRTY | TOGGLED) != 0).then_some(SignalUpdate {
        value_dirty: bits & DIRTY != 0, validity_changed: bits & TOGGLED != 0,
    })
}

pub struct Call<'a> {
    ctx: &'a SignalContext,
    slots: &'a [u32],
    flags: &'a [Cell<u8>],
    lists: &'a [u32],
    inputs: &'a [Value],
    outputs: &'a [Cell<Value>],
}

impl Call<'_> {
    fn extra(&self, ordinal: usize) -> &Cell<Value> {
        &self.outputs[self.slots[ordinal] as usize - self.inputs.len()]
    }
}

pub struct Input<'a, T> {
    number: &'a Cell<f64>,
    snapshot: Option<&'a SignalSnapshot>,
    custom: Option<&'a dyn Any>,
    marker: PhantomData<T>,
}

impl<'a, T: ValueKind> Input<'a, T> {
    pub const fn spec(key: &'static str) -> InputSpec { InputSpec { key, value: T::TYPE, kind: Kind::One } }
    pub const fn optional(key: &'static str) -> InputSpec { InputSpec { kind: Kind::Optional, ..Self::spec(key) } }
    pub fn is_connected(self) -> bool { self.snapshot.is_some() }
    #[inline(always)]
    pub fn view(call: &'a Call<'a>, ordinal: usize) -> Self { Self::at(call.ctx, call.inputs, call.slots[ordinal]) }
    #[inline(always)]
    fn at(ctx: &'a SignalContext, inputs: &'a [Value], slot: u32) -> Self {
        let index = slot as usize;
        // SAFETY: only the node's private offsets or a resolved list supply a slot.
        // Both belong to this call's graph, and finish covers even list ordinals.
        let number = unsafe { ctx.numeric.get_unchecked(index) };
        Self { number, snapshot: ctx.snapshot_by_index(index),
            custom: inputs.get(index).and_then(Option::as_deref), marker: PhantomData }
    }
}

impl Input<'_, f64> {
    #[inline(always)]
    pub fn get(self) -> Option<f64> { let n = self.number.get(); n.is_finite().then_some(n) }
    pub fn active(self) -> bool { self.get().is_some_and(|n| n != 0.0) }
}

impl Input<'_, SignalValue> {
    pub fn get(self) -> Option<SignalValue> { self.snapshot.filter(|s| s.is_valid).map(|s| s.value.clone()) }
}

impl<'a, T: CustomValue> Input<'a, T> {
    pub fn get(self) -> Option<&'a T> { self.snapshot.filter(|s| s.is_valid)?; self.custom?.downcast_ref() }
}

pub struct Inputs<'a, T> {
    slots: &'a [u32],
    ctx: &'a SignalContext,
    custom: &'a [Value],
    marker: PhantomData<T>,
}

impl<'a, T: ValueKind> Inputs<'a, T> {
    pub const fn spec(key: &'static str) -> InputSpec { InputSpec { key, value: T::TYPE, kind: Kind::List } }
    pub fn view(call: &'a Call<'a>, ordinal: usize) -> Self {
        let start = call.slots[ordinal] as usize;
        let len = call.slots[ordinal + 1] as usize;
        Self { slots: &call.lists[start..start + len], ctx: call.ctx,
            custom: if T::TYPE.is_some() { call.inputs } else { &[] }, marker: PhantomData }
    }
    pub fn len(self) -> usize { self.slots.len() }
    pub fn is_empty(self) -> bool { self.slots.is_empty() }
}

impl Inputs<'_, f64> {
    pub fn get(self, index: usize) -> Option<f64> { Input::<f64>::at(self.ctx, self.custom, *self.slots.get(index)?).get() }
    pub fn iter(self) -> impl ExactSizeIterator<Item = Option<f64>> {
        self.slots.iter().map(move |&s| Input::<f64>::at(self.ctx, self.custom, s).get())
    }
}

impl<'a, T: CustomValue> Inputs<'a, T> {
    pub fn get(self, index: usize) -> Option<&'a T> { Input::<T>::at(self.ctx, self.custom, *self.slots.get(index)?).get() }
    pub fn iter(self) -> impl ExactSizeIterator<Item = Option<&'a T>> {
        self.slots.iter().map(move |&s| Input::<T>::at(self.ctx, self.custom, s).get())
    }
}

#[derive(Clone, Copy)]
pub struct Now<'a>(&'a SignalContext);
impl<'a> Now<'a> {
    pub const fn spec(key: &'static str) -> InputSpec { InputSpec { key, value: None, kind: Kind::Now } }
    pub fn view(call: &'a Call<'a>, _: usize) -> Self { Self(call.ctx) }
    pub fn ns(self) -> u64 { self.0.now_ns() }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AfterPacket { Never, Always, Updated }

#[derive(Default)]
pub struct Subscriptions<'a> {
    pub book: Option<&'a InstrumentId>,
    pub trade: Option<&'a InstrumentId>,
    pub market_data: Option<(&'a InstrumentId, crate::MarketDataUpdateFilter)>,
    pub now: bool,
    pub before: bool,
}

pub struct Output<'a, T: ValueKind> {
    cell: &'a T::Cell,
    flags: &'a Cell<u8>,
    ctx: &'a SignalContext,
    index: usize,
}

macro_rules! copy_port {
    ($name:ident) => {
        impl<T: ValueKind> Copy for $name<'_, T> {}
        impl<T: ValueKind> Clone for $name<'_, T> { fn clone(&self) -> Self { *self } }
    };
}
copy_port!(Input);
copy_port!(Inputs);
copy_port!(Output);

impl<'a, T: ValueKind> Output<'a, T> {
    pub const fn spec(name: &'static str, initial: Option<f64>) -> OutputSpec {
        assert!(initial.is_none() || T::TYPE.is_none(), "custom outputs cannot have an initial value");
        OutputSpec { name, initial, value: T::TYPE, text: T::TEXT }
    }

    #[inline(always)]
    pub fn view(call: &'a Call<'a>, ordinal: usize) -> Self {
        let index = call.slots[ordinal] as usize;
        Self { cell: T::cell(call, ordinal), flags: &call.flags[ordinal], ctx: call.ctx, index }
    }

    fn replace(self, value: T, emit: bool) -> u8 where T: PartialEq + ValueKind<Cell = Cell<Value>> {
        let cell = self.cell;
        let mut data = cell.take();
        let changed = if let Some(old) = &mut data {
            let old = old.downcast_mut::<T>().unwrap();
            let changed = emit || *old != value;
            if changed { *old = value; }
            changed
        } else {
            data = Some(Box::new(value));
            true
        };
        cell.set(data);
        (changed as u8) * DIRTY | (!T::valid(self) as u8) * TOGGLED
    }

    pub fn is_used(&self) -> bool { self.index < self.ctx.snapshots.len() }

    #[inline(always)]
    fn write(self, value: T, emit: bool) {
        if !self.is_used() { return self.flags.set(WRITTEN); }
        // Once validity differs from the initial snapshot, TOGGLED stays set.
        self.flags.set(self.flags.get() | VALID | WRITTEN | value.store(self, emit));
    }
    pub fn set(self, value: T) { self.write(value, false); }
    pub fn emit(self, value: T) { self.write(value, true); }
    pub fn invalidate(self) {
        if !self.is_used() { return self.flags.set(WRITTEN); }
        let old = self.flags.get();
        self.flags.set((old & !VALID) | WRITTEN | (T::valid(self) as u8) * TOGGLED);
    }
    pub fn set_or_invalidate(self, value: Option<T>) {
        match value { Some(value) => self.set(value), None => self.invalidate() }
    }
}
