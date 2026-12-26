use crate::{BuildError, Dependency, SignalContext, SignalUpdate, SignalValue};
pub use monte_config::SignalConfig;
use monte_core::{InstrumentId, SignalId};
use std::any::{Any, TypeId, type_name};
use std::marker::PhantomData;

/// Opt a Rust type into `Input<T>` and `Output<T>`.
pub trait CustomValue: PartialEq + 'static {}

#[derive(Clone, Copy)]
pub struct ValueType {
    pub(crate) id: TypeId,
    pub(crate) name: fn() -> &'static str,
}

// Keep Io one pointer wide, including in recursive expression evaluation.
pub(crate) struct Values {
    pub ctx: SignalContext,
    pub custom: Vec<Option<Box<dyn Any>>>,
}

pub trait ValueKind: Sized {
    const TYPE: Option<ValueType>;
    fn apply(out: &mut Output<Self>, publish: &mut Publish<'_>, index: usize) -> SignalUpdate;
}

impl ValueKind for f64 {
    const TYPE: Option<ValueType> = None;

    #[inline(always)]
    fn apply(out: &mut Output<Self>, p: &mut Publish<'_>, index: usize) -> SignalUpdate {
        p.values.ctx.apply_number(index, out.take(), &mut out.negative_zero)
    }
}

impl ValueKind for SignalValue {
    const TYPE: Option<ValueType> = None;

    #[inline(always)]
    fn apply(out: &mut Output<Self>, p: &mut Publish<'_>, index: usize) -> SignalUpdate {
        p.values.ctx.apply(index, out.take(), &mut out.negative_zero)
    }
}

impl<T: CustomValue> ValueKind for T {
    const TYPE: Option<ValueType> = Some(ValueType {
        id: TypeId::of::<T>(),
        name: type_name::<T>,
    });

    fn apply(out: &mut Output<Self>, p: &mut Publish<'_>, index: usize) -> SignalUpdate {
        let write = out.take();
        let emit = matches!(write, Write::Emit(_));
        let value_dirty = match write {
            Write::Keep => return SignalUpdate::none(),
            Write::Invalid => return p.values.ctx.set_custom_validity(index, false, false),
            Write::Set(value) | Write::Emit(value) => match &mut p.values.custom[index] {
                Some(slot) => {
                    let stored = slot.downcast_mut::<T>().expect("checked signal output type");
                    let changed = emit || *stored != value;
                    if changed {
                        *stored = value;
                    }
                    changed
                }
                slot @ None => {
                    *slot = Some(Box::new(value));
                    true
                }
            },
        };
        p.values.ctx.set_custom_validity(index, true, value_dirty)
    }
}

pub struct OutputSpec {
    pub name: &'static str,
    pub initial: Option<f64>,
    pub(crate) value: Option<ValueType>,
}

pub(crate) fn build<C: crate::Calculation>(config: &SignalConfig) -> Result<(C, usize), BuildError> {
    let output = select_output::<C>(config)?;
    Ok((C::assemble(config, C::fields(config)?)?, output))
}

fn select_output<C: crate::Calculation>(config: &SignalConfig) -> Result<usize, BuildError> {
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

pub trait Ports: Sized {
    type Fields;
    const INPUTS: &'static [&'static str];
    const OUTPUTS: &'static [OutputSpec];
    const DEFAULT_OUTPUT: Option<usize> = None;
    fn bind_outputs(&mut self, slots: &[usize]);
    fn wrote_output(&self) -> bool;
    fn publish(&mut self, publish: &mut Publish<'_>) -> SignalUpdate;

    fn assemble(
        config: &SignalConfig,
        fields: Self::Fields,
    ) -> Result<Self, BuildError>;
    fn resolve(&mut self, ctx: &SignalContext);
    fn visit_inputs(&self, visit: &mut InputVisitor<'_>);
}

pub type InputVisitor<'a> = dyn FnMut(&str, &SignalId, Option<ValueType>) + 'a;

pub trait InputPort: Sized {
    const TYPE: Option<ValueType>;
    fn read(config: &SignalConfig, key: &str) -> Result<Self, BuildError>;
    fn resolve(&mut self, ctx: &SignalContext);
    fn visit(&self, visit: &mut dyn FnMut(&SignalId));
}

pub struct Input<T>(Dependency, PhantomData<T>);

impl<T: ValueKind> InputPort for Input<T> {
    const TYPE: Option<ValueType> = T::TYPE;
    fn read(config: &SignalConfig, key: &str) -> Result<Self, BuildError> {
        let id = crate::required_signal_id_param(config, key)?;
        Ok(Self(Dependency::new(id), PhantomData))
    }

    fn resolve(&mut self, ctx: &SignalContext) {
        self.0.resolve(ctx);
    }

    fn visit(&self, visit: &mut dyn FnMut(&SignalId)) {
        visit(&self.0.id);
    }
}

impl Input<f64> {
    #[inline]
    pub fn get(&self, io: Io<'_>) -> Option<f64> {
        io.values.ctx.valid_finite_number(&self.0)
    }

    #[inline]
    pub fn active(&self, io: Io<'_>) -> bool {
        self.get(io).is_some_and(|value| value != 0.0)
    }
}

impl Input<SignalValue> {
    pub fn get<'a>(&self, io: Io<'a>) -> Option<&'a SignalValue> {
        let slot = io.values.ctx.dependency_snapshot(&self.0);
        slot.is_valid.then_some(&slot.value)
    }
}

impl<T: CustomValue> Input<T> {
    pub fn get<'a>(&self, io: Io<'a>) -> Option<&'a T> {
        io.custom(&self.0)
    }
}

impl<T: ValueKind> InputPort for Option<Input<T>> {
    const TYPE: Option<ValueType> = T::TYPE;
    fn read(config: &SignalConfig, key: &str) -> Result<Self, BuildError> {
        match config.params.get(key) {
            Some(serde_json::Value::String(_)) => Input::read(config, key).map(Some),
            Some(serde_json::Value::Null) | None => Ok(None),
            Some(_) => Err(BuildError::invalid(config, key, "must be a signal id string or null")),
        }
    }

    fn resolve(&mut self, ctx: &SignalContext) {
        if let Some(input) = self {
            input.resolve(ctx);
        }
    }

    fn visit(&self, visit: &mut dyn FnMut(&SignalId)) {
        if let Some(input) = self {
            input.visit(visit);
        }
    }
}

pub struct Inputs<T>(Box<[Dependency]>, PhantomData<T>);

impl<T: ValueKind> InputPort for Inputs<T> {
    const TYPE: Option<ValueType> = T::TYPE;
    fn read(config: &SignalConfig, key: &str) -> Result<Self, BuildError> {
        let inputs = crate::required_signal_id_array_param(config, key)?;
        Ok(Self(inputs.into_iter().map(Dependency::new).collect(), PhantomData))
    }

    fn resolve(&mut self, ctx: &SignalContext) {
        for input in &mut self.0 {
            input.resolve(ctx);
        }
    }

    fn visit(&self, visit: &mut dyn FnMut(&SignalId)) {
        for input in &self.0 {
            visit(&input.id);
        }
    }
}

impl<T> Inputs<T> {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl Inputs<f64> {
    #[inline]
    pub fn get(&self, io: Io<'_>, index: usize) -> Option<f64> {
        io.values.ctx.valid_finite_number(self.0.get(index)?)
    }

    pub fn iter(&self, io: Io<'_>) -> impl ExactSizeIterator<Item = Option<f64>> {
        self.0.iter().map(move |d| io.values.ctx.valid_finite_number(d))
    }
}

impl<T: CustomValue> Inputs<T> {
    pub fn get<'a>(&self, io: Io<'a>, index: usize) -> Option<&'a T> {
        io.custom(self.0.get(index)?)
    }

    pub fn iter<'a>(&self, io: Io<'a>) -> impl ExactSizeIterator<Item = Option<&'a T>> {
        self.0.iter().map(move |d| io.custom(d))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AfterPacket {
    Never,
    Always,
    Updated,
}

#[derive(Default)]
pub struct Subscriptions<'a> {
    pub book: Option<&'a InstrumentId>,
    pub trade: Option<&'a InstrumentId>,
    pub market_data: Option<(&'a InstrumentId, crate::MarketDataUpdateFilter)>,
    pub now: bool,
    pub before: bool,
}

#[derive(Clone, Copy)]
pub struct Io<'a> {
    pub(crate) values: &'a Values,
}

impl<'a> Io<'a> {
    fn custom<T: CustomValue>(self, dep: &Dependency) -> Option<&'a T> {
        self.values.ctx.dependency_is_valid(dep).then(|| {
            self.values.custom[dep.index].as_ref()
                .and_then(|v| v.downcast_ref::<T>())
                .expect("checked signal input type")
        })
    }
    pub fn now_ns(self) -> u64 {
        self.values.ctx.now_ns()
    }
}

pub(crate) enum Write<T> {
    Keep,
    Set(T),
    Emit(T),
    Invalid,
}

pub(crate) const UNUSED: usize = usize::MAX;

pub struct Output<T> {
    slot: usize,
    write: Write<T>,
    negative_zero: bool,
}

impl<T: ValueKind> Output<T> {
    #[doc(hidden)]
    pub const fn spec(name: &'static str, initial: Option<f64>) -> OutputSpec {
        assert!(initial.is_none() || T::TYPE.is_none(), "custom outputs cannot have an initial value");
        OutputSpec { name, initial, value: T::TYPE }
    }
}

impl<T> Output<T> {
    #[doc(hidden)]
    pub fn new(initial: Option<f64>) -> Self {
        Self {
            slot: UNUSED,
            write: Write::Keep,
            negative_zero: initial.is_some_and(f64::is_sign_negative),
        }
    }

    #[doc(hidden)]
    pub fn bind(&mut self, slot: usize) {
        self.slot = slot;
    }

    #[doc(hidden)]
    pub fn written(&self) -> bool {
        !matches!(self.write, Write::Keep)
    }

    fn take(&mut self) -> Write<T> {
        std::mem::replace(&mut self.write, Write::Keep)
    }

    pub fn is_used(&self) -> bool {
        self.slot != UNUSED
    }

    #[inline]
    pub fn set(&mut self, value: T) {
        self.write = Write::Set(value);
    }

    #[inline]
    pub fn emit(&mut self, value: T) {
        self.write = Write::Emit(value);
    }

    #[inline]
    pub fn invalidate(&mut self) {
        self.write = Write::Invalid;
    }

    #[inline]
    pub fn set_or_invalidate(&mut self, value: Option<T>) {
        self.write = value.map_or(Write::Invalid, Write::Set);
    }
}

impl Output<f64> {
    pub fn last(&self, io: Io<'_>) -> f64 {
        let x = io.values.ctx.snapshot_by_index(self.slot)
            .expect("last requires a configured output")
            .value.as_f64().unwrap();
        if x == 0.0 {
            if self.negative_zero { -0.0 } else { 0.0 }
        } else {
            x
        }
    }
}

pub struct Publish<'a> {
    pub(crate) staged: &'a mut [SignalUpdate],
    pub(crate) cleanup: Option<&'a mut crate::pending::PendingSignals>,
    pub(crate) values: &'a mut Values,
    pub(crate) index: usize,
}

impl Publish<'_> {
    #[inline(always)]
    pub fn lead<T: ValueKind>(&mut self, out: &mut Output<T>) -> SignalUpdate {
        T::apply(out, self, self.index)
    }

    #[inline(always)]
    pub fn output<T: ValueKind>(&mut self, out: &mut Output<T>) -> SignalUpdate {
        if !out.is_used() {
            out.write = Write::Keep;
            return SignalUpdate::none();
        }
        let update = T::apply(out, self, out.slot);
        if out.slot == self.index {
            return update;
        }
        if update.has_changes() {
            self.staged[out.slot].combine(update);
            if let Some(cleanup) = &mut self.cleanup {
                cleanup.insert(out.slot);
            }
        }
        SignalUpdate::none()
    }
}

impl From<f64> for SignalValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

