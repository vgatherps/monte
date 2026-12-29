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
pub(crate) struct LinearCombinationSignal {
    weights: Vec<f64>,
}

#[derive(Io)]
pub(crate) struct LinearIo<'a> {
    signals: Inputs<'a, f64>,
    sum: Output<'a, f64>,
}

/// Weighted sum of child signals.
#[signal(name = "LinearCombination", pure)]
impl LinearCombinationSignal {
    #[init]
    fn init(params: Self, config: &SignalConfig) -> Result<Self, BuildError> {
        if params.weights.len() != crate::params::array(config, "signals")?.len() {
            return Err(BuildError::invalid(
                config,
                "weights",
                "weights and signals must have the same length",
            ));
        }
        Ok(params)
    }

    #[on(startup, change, cleanup)]
    fn combine(&mut self, io: LinearIo<'_>) {
        let mut sum = 0.0;
        for (weight, value) in self.weights.iter().zip(io.signals.iter_raw()) {
            sum += weight * value;
        }
        io.sum.write(sum);
    }
}

#[test]
fn a_zero_weight_still_requires_a_valid_input() {
    use crate::test_support::{apply_book, apply_book_from_levels, signal_config};
    use crate::{SignalGraph, SignalValue};
    use serde_json::json;
    let configs = [
        signal_config("mid", "Midpoint", vec![("instrument", json!("EX.A"))]),
        signal_config(
            "sum",
            "LinearCombination",
            vec![("weights", json!([0])), ("signals", json!(["mid"]))],
        ),
    ];
    let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
    let sum = "sum".into();
    assert_eq!(graph.signal(&sum), None);
    apply_book(&mut graph, "EX.A", 10., 12.);
    assert_eq!(graph.signal_value(&sum), Some(SignalValue::Number(0.)));
    apply_book_from_levels(&mut graph, "EX.A", vec![], vec![]);
    assert_eq!(graph.signal(&sum), None);
}

#[test]
fn rejects_unweighted_inputs() {
    use crate::{SignalGraph, test_support::signal_config};
    use serde_json::json;
    let config = signal_config(
        "sum",
        "LinearCombination",
        vec![("weights", json!([1])), ("signals", json!(["x", "y"]))],
    );
    let err = SignalGraph::from_configs(&[config], &SignalRegistry::with_builtins()).unwrap_err();
    assert!(
        err.to_string()
            .contains("weights and signals must have the same length")
    );
}
