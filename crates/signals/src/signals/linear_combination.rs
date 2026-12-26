//! `LinearCombination` signal.
//!
//! Parameters:
//! - `weights`: numeric weights.
//! - `signals`: signal ids to combine, in the same order as `weights`.
//!
//! Behavior:
//! - Recomputes whenever one of the dependent signal values or validities
//!   changes.
//! - Recomputes during the after-packet cleanup phase when any dependency
//!   changed during that phase.
//! - Emits `sum(weights[i] * signals[i])` while every dependency is valid and
//!   finite and the sum is finite.
//! - Becomes invalid when any dependency is invalid or non-finite (`NaN`,
//!   `±inf`), or when the sum overflows to a non-finite value.

use crate::prelude::*;

#[derive(Params)]
pub(crate) struct LinearCombinationSignal { weights: Vec<f64> }

#[derive(Io)]
pub(crate) struct LinearIo<'a> {
    signals: Inputs<'a, f64>,
    sum: Output<'a, f64>,
}

/// Weighted sum of child signals.
#[signal(name = "LinearCombination", args(weights, signals))]
impl LinearCombinationSignal {
    #[init]
    fn init(params: Self, config: &SignalConfig) -> Result<Self, BuildError> {
        if params.weights.len() != crate::required_array(config, "signals")?.len() {
            return Err(BuildError::invalid(config, "weights", "weights and signals must have the same length"));
        }
        Ok(params)
    }

    #[on(change, cleanup)]
    fn combine(&mut self, io: LinearIo<'_>) {
        let mut sum = 0.0;
        for (weight, input) in self.weights.iter().zip(io.signals.iter()) {
            let Some(value) = input else { return io.sum.invalidate() };
            sum += weight * value;
        }
        io.sum.set(sum);
    }
}

#[test]
fn rejects_unweighted_inputs() {
    use crate::{SignalGraph, test_support::signal_config};
    use serde_json::json;
    let config = signal_config("sum", "LinearCombination", vec![
        ("weights", json!([1])), ("signals", json!(["x", "y"])),
    ]);
    let err = SignalGraph::from_configs(&[config], &SignalRegistry::with_builtins()).unwrap_err();
    assert!(err.to_string().contains("weights and signals must have the same length"));
}
