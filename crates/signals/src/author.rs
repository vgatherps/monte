use crate::{Action, BuildError, Calculation, Dependency, SignalContext, SignalValue};
pub use monte_config::SignalConfig;
use monte_core::{InstrumentId, SignalId};
use std::ops::Range;

#[derive(Clone, Copy)]
pub struct Number(f64);

impl Number {
    pub fn finite(self) -> Option<f64> {
        self.0.is_finite().then_some(self.0)
    }

    pub fn active(self) -> bool {
        self.0.is_finite() && self.0 != 0.0
    }
}

#[derive(Clone, Copy)]
pub struct Numbers<'a> {
    ctx: &'a SignalContext,
    inputs: &'a [Dependency],
}

impl Numbers<'_> {
    pub fn get(self, index: usize) -> Option<Number> {
        Some(Number(self.ctx.numeric_or_nan(self.inputs.get(index)?)))
    }

    pub fn iter(self) -> impl ExactSizeIterator<Item = Number> {
        self.inputs
            .iter()
            .map(move |d| Number(self.ctx.numeric_or_nan(d)))
    }
}

#[derive(Clone, Copy)]
pub struct Value<'a>(Option<&'a SignalValue>);

impl<'a> Value<'a> {
    pub fn valid(self) -> Option<&'a SignalValue> {
        self.0
    }
}

pub struct Emit<T>(pub T);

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

pub struct Last<T>(pub T);
pub struct Arity(pub usize);

pub enum Out<T> {
    Set(T),
    Invalid,
    Keep,
}

impl<T> From<Option<T>> for Out<T> {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Invalid, Self::Set)
    }
}

pub struct ParamError {
    field: String,
    message: String,
}

impl ParamError {
    pub fn new(field: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            message: message.into(),
        }
    }

    pub fn at(self, config: &SignalConfig) -> BuildError {
        BuildError::InvalidField {
            signal: config.id.clone(),
            field: self.field,
            message: self.message,
        }
    }
}

pub trait SignalParam: Sized {
    fn read(config: &SignalConfig, key: &str) -> Result<Self, BuildError>;
}

impl SignalParam for String {
    fn read(config: &SignalConfig, key: &str) -> Result<Self, BuildError> {
        crate::required_string_param(config, key)
    }
}

impl SignalParam for InstrumentId {
    fn read(config: &SignalConfig, key: &str) -> Result<Self, BuildError> {
        crate::required_string_param(config, key).map(Into::into)
    }
}

impl SignalParam for bool {
    fn read(config: &SignalConfig, key: &str) -> Result<Self, BuildError> {
        if !config.params.contains_key(key) {
            return Err(BuildError::MissingField {
                signal: config.id.clone(),
                field: key.into(),
            });
        }
        crate::optional_bool_param(config, key, false)
    }
}

impl SignalParam for f64 {
    fn read(config: &SignalConfig, key: &str) -> Result<Self, BuildError> {
        crate::required_f64_param(config, key)
    }
}

impl SignalParam for usize {
    fn read(config: &SignalConfig, key: &str) -> Result<Self, BuildError> {
        crate::required_usize_param(config, key)
    }
}

pub fn optional_input(
    config: &SignalConfig,
    key: &str,
    ids: &mut Vec<SignalId>,
) -> Result<Option<usize>, BuildError> {
    match config.params.get(key) {
        Some(serde_json::Value::String(value)) => {
            let index = ids.len();
            ids.push(SignalId::from(value.as_str()));
            Ok(Some(index))
        }
        Some(serde_json::Value::Null) | None => Ok(None),
        Some(_) => Err(ParamError::new(key, "must be a signal id string or null").at(config)),
    }
}

pub type Built<C> = (C, <C as Calculation>::Params, Vec<SignalId>);

pub struct Reads<'a, P> {
    pub params: &'a P,
    pub(crate) ctx: &'a SignalContext,
    pub(crate) inputs: &'a [Dependency],
    pub(crate) index: usize,
    pub(crate) negative_zero: bool,
}

impl<'a, P> Reads<'a, P> {
    pub fn number(&self, index: usize) -> Number {
        Number(self.ctx.numeric_or_nan(&self.inputs[index]))
    }

    pub fn numbers(&self, range: Range<usize>) -> Numbers<'a> {
        Numbers {
            ctx: self.ctx,
            inputs: &self.inputs[range],
        }
    }

    pub fn value(&self, index: usize) -> Value<'a> {
        let slot = self.ctx.dependency_snapshot(&self.inputs[index]);
        Value(slot.is_valid.then_some(&slot.value))
    }

    pub fn last(&self) -> Last<f64> {
        let x = self
            .ctx
            .snapshot_by_index(self.index)
            .unwrap()
            .value
            .as_f64()
            .unwrap();
        Last(if x == 0.0 {
            if self.negative_zero { -0.0 } else { 0.0 }
        } else {
            x
        })
    }

    #[inline(always)]
    pub fn emit<T: Into<SignalValue>>(&self, Emit(value): Emit<T>) -> Action {
        Action::Emit(value.into())
    }

    #[inline(always)]
    pub fn output<T: Into<SignalValue>>(&self, out: Out<T>) -> Action {
        match out {
            Out::Set(value) => Action::Set(value.into()),
            Out::Invalid => Action::Invalid,
            Out::Keep => Action::Keep,
        }
    }
}

impl From<f64> for SignalValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<&SignalValue> for SignalValue {
    fn from(value: &SignalValue) -> Self {
        value.clone()
    }
}
