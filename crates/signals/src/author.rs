use crate::{BuildError, Dependency, SignalContext, SignalUpdate, SignalValue};
pub use monte_config::SignalConfig;
use monte_core::InstrumentId;
pub use monte_core::SignalId;
use std::marker::PhantomData;

pub struct OutputSpec {
    pub name: &'static str,
    pub initial: Option<f64>,
}

pub fn select_output<C: crate::Calculation>(config: &SignalConfig) -> Result<usize, BuildError> {
    let Some(key) = C::OUTPUT_KEY else { return Ok(0) };
    let selected = crate::required_string_param(config, key)?;
    if let Some(index) = C::OUTPUTS.iter().position(|o| o.name == selected) {
        return Ok(index);
    }
    let (last, rest) = C::OUTPUTS.split_last().unwrap();
    let names = rest.iter().map(|o| o.name).collect::<Vec<_>>().join(", ");
    let comma = if rest.len() > 1 { "," } else { "" };
    Err(BuildError::InvalidField {
        signal: config.id.clone(),
        field: key.into(),
        message: format!("must be {names}{comma} or {}, got {selected}", last.name),
    })
}

pub trait Ports: Sized {
    type Fields;
    const INPUTS: &'static [&'static str];
    const OUTPUTS: &'static [OutputSpec];
    fn bind_outputs(&mut self, slots: &[usize]);
    fn publish(&mut self, publish: &mut Publish<'_>) -> SignalUpdate;

    fn assemble(
        config: &SignalConfig,
        ids: &mut Vec<SignalId>,
        fields: Self::Fields,
    ) -> Result<Self, BuildError>;
    fn resolve(&mut self, ctx: &SignalContext);
    fn visit_inputs(&self, visit: &mut dyn FnMut(&SignalId));
}

pub trait InputPort: Sized {
    fn read(config: &SignalConfig, key: &str, ids: &mut Vec<SignalId>) -> Result<Self, BuildError>;
    fn resolve(&mut self, ctx: &SignalContext);
    fn visit(&self, visit: &mut dyn FnMut(&SignalId));
}

pub struct Input<T>(Dependency, PhantomData<T>);

impl<T> InputPort for Input<T> {
    fn read(config: &SignalConfig, key: &str, ids: &mut Vec<SignalId>) -> Result<Self, BuildError> {
        let id = crate::required_signal_id_param(config, key)?;
        ids.push(id.clone());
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
        io.ctx.valid_finite_number(&self.0)
    }

    #[inline]
    pub fn active(&self, io: Io<'_>) -> bool {
        self.get(io).is_some_and(|value| value != 0.0)
    }
}

impl Input<SignalValue> {
    pub fn get<'a>(&self, io: Io<'a>) -> Option<&'a SignalValue> {
        let slot = io.ctx.dependency_snapshot(&self.0);
        slot.is_valid.then_some(&slot.value)
    }
}

impl<T> InputPort for Option<Input<T>> {
    fn read(config: &SignalConfig, key: &str, ids: &mut Vec<SignalId>) -> Result<Self, BuildError> {
        match config.params.get(key) {
            Some(serde_json::Value::String(_)) => Input::read(config, key, ids).map(Some),
            Some(serde_json::Value::Null) | None => Ok(None),
            Some(_) => Err(BuildError::InvalidField {
                signal: config.id.clone(),
                field: key.into(),
                message: "must be a signal id string or null".into(),
            }),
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

impl<T> InputPort for Inputs<T> {
    fn read(config: &SignalConfig, key: &str, ids: &mut Vec<SignalId>) -> Result<Self, BuildError> {
        let inputs = crate::required_signal_id_array_param(config, key)?;
        ids.extend_from_slice(&inputs);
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
        io.ctx.valid_finite_number(self.0.get(index)?)
    }

    pub fn iter(&self, io: Io<'_>) -> impl ExactSizeIterator<Item = Option<f64>> {
        self.0.iter().map(move |d| io.ctx.valid_finite_number(d))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum After {
    Never,
    Always,
    Updated,
}

#[derive(Default)]
pub struct Subscriptions<'a> {
    pub book: Option<&'a InstrumentId>,
    pub trade: Option<&'a InstrumentId>,
    pub before: bool,
}

pub type Built<C> = (C, Vec<SignalId>, usize);

#[derive(Clone, Copy)]
pub struct Io<'a> {
    pub(crate) ctx: &'a SignalContext,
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
        let x = io.ctx.snapshot_by_index(self.slot)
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
    pub(crate) ctx: &'a mut SignalContext,
    pub(crate) index: usize,
}

impl Publish<'_> {
    #[inline(always)]
    pub fn lead<T: Into<SignalValue>>(&mut self, out: &mut Output<T>) -> SignalUpdate {
        let write = std::mem::replace(&mut out.write, Write::Keep);
        self.ctx.apply(self.index, write, &mut out.negative_zero)
    }

    #[inline(always)]
    pub fn output<T: Into<SignalValue>>(&mut self, out: &mut Output<T>) -> SignalUpdate {
        let write = std::mem::replace(&mut out.write, Write::Keep);
        if !out.is_used() {
            return SignalUpdate::none();
        }
        let update = self.ctx.apply(out.slot, write, &mut out.negative_zero);
        if out.slot == self.index {
            return update;
        }
        if update.has_changes() {
            self.staged[out.slot].combine(update);
        }
        SignalUpdate::none()
    }
}

impl From<f64> for SignalValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

