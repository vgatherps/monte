use crate::{BuildError, SignalConfig, author::Setup};
use monte_core::InstrumentId;
use serde::Serialize;
pub use serde_json::Value;

pub(crate) fn array<'a>(config: &'a SignalConfig, field: &str) -> Result<&'a [Value], BuildError> {
    let value = config
        .params
        .get(field)
        .ok_or_else(|| BuildError::missing(config, field))?;
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| BuildError::invalid(config, field, "must be an array"))
}

/// Limits apply to individual numbers, not lists.
/// ```compile_fail
/// use monte_signals::prelude::*;
/// #[derive(Params)]
/// struct Weights { #[param(min = 0)] weights: Vec<f64> }
/// ```
pub trait Params: Sized {
    fn parse(setup: &Setup<'_>) -> Result<Self, BuildError>;
    fn describe(fields: &mut Vec<ParamSchema>);
}

impl Params for () {
    fn parse(_: &Setup<'_>) -> Result<Self, BuildError> {
        Ok(())
    }
    fn describe(_: &mut Vec<ParamSchema>) {}
}

#[derive(Clone, Copy, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Kind {
    Float,
    Int,
    Bool,
    String,
    Instrument,
    Floats,
    Trees,
    Choice { choices: &'static [&'static str] },
}

pub trait Param: Sized {
    const KIND: Kind;
    const NULLABLE: bool = false;
    fn parse(value: &Value) -> Option<Self>;
    fn to_json(self) -> Value;
}

impl<T: Param> Param for Option<T> {
    const KIND: Kind = T::KIND;
    const NULLABLE: bool = true;
    fn parse(value: &Value) -> Option<Self> {
        if value.is_null() {
            Some(None)
        } else {
            T::parse(value).map(Some)
        }
    }
    fn to_json(self) -> Value {
        self.map_or(Value::Null, T::to_json)
    }
}

macro_rules! param {
    ($ty:ty, $kind:ident, |$value:ident| $parse:expr) => {
        impl Param for $ty {
            const KIND: Kind = Kind::$kind;
            fn parse($value: &Value) -> Option<Self> {
                $parse
            }
            fn to_json(self) -> Value {
                self.into()
            }
        }
    };
}

param!(f64, Float, |v| v.as_f64());
param!(u64, Int, |v| v.as_u64());
param!(usize, Int, |v| v.as_u64()?.try_into().ok());
param!(bool, Bool, |v| v.as_bool());
param!(String, String, |v| v
    .as_str()
    .filter(|s| !s.trim().is_empty())
    .map(str::to_owned));
param!(Vec<f64>, Floats, |v| v
    .as_array()?
    .iter()
    .map(Value::as_f64)
    .collect());

impl Param for InstrumentId {
    const KIND: Kind = Kind::Instrument;
    fn parse(value: &Value) -> Option<Self> {
        value
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(Self::from)
    }
    fn to_json(self) -> Value {
        self.as_str().into()
    }
}

#[derive(Clone, Default, Serialize)]
pub struct Rule {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gt: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lt: Option<f64>,
}

#[derive(Clone, Serialize)]
pub struct ParamSchema {
    pub name: &'static str,
    #[serde(flatten)]
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub nullable: bool,
    #[serde(flatten)]
    pub rule: Rule,
}

impl Rule {
    pub fn read<T: Param>(
        &self,
        config: &SignalConfig,
        key: &str,
        default: Option<fn() -> T>,
    ) -> Result<T, BuildError> {
        let value = match (config.params.get(key), default) {
            (Some(v), _) => v,
            (None, Some(init)) => return Ok(init()),
            (None, None) if T::NULLABLE => &Value::Null,
            (None, None) => return Err(BuildError::missing(config, key)),
        };
        let invalid = |msg| BuildError::invalid(config, key, msg);
        let parsed = T::parse(value).ok_or_else(|| {
            invalid(match T::KIND {
                Kind::Choice { choices } => format!("must be one of {}", choices.join(", ")),
                Kind::Int => "must be a non-negative integer".into(),
                Kind::Float => "must be a number".into(),
                Kind::Bool => "must be a boolean".into(),
                Kind::Floats => "must be an array of numbers".into(),
                Kind::Instrument | Kind::String => "must be a non-empty string".into(),
                _ => "invalid value".into(),
            })
        })?;
        self.check(value).map_err(invalid)?;
        Ok(parsed)
    }

    fn check(&self, value: &Value) -> Result<(), String> {
        if let Some(n) = value.as_f64() {
            if let Some(min) = self.min
                && n < min
            {
                return Err(format!("must be at least {min}"));
            }
            if let Some(lt) = self.lt
                && n >= lt
            {
                return Err(format!("must be less than {lt}"));
            }
            if let Some(gt) = self.gt
                && n <= gt
            {
                return Err(format!("must be greater than {gt}"));
            }
        }
        Ok(())
    }

    pub fn describe<T: Param>(self, name: &'static str, default: Option<fn() -> T>) -> ParamSchema {
        let default = default
            .map(|f| f().to_json())
            .or_else(|| T::NULLABLE.then_some(Value::Null));
        if let Some(value) = &default {
            assert!(T::parse(value).is_some(), "{name}: invalid default");
            self.check(value)
                .unwrap_or_else(|reason| panic!("{name}: default {reason}"));
        }
        ParamSchema {
            name,
            kind: T::KIND,
            nullable: T::NULLABLE,
            default,
            rule: self,
        }
    }
}
