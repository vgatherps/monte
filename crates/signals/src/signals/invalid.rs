//! `Invalid` signal.
//!
//! Parameters: none.
//!
//! Behavior:
//! - Always invalid.
//! - Has no dependencies or feed subscriptions.
//! - Useful as a `Cond` branch when the selected output should become invalid.

#[cfg(test)]
use monte_core::SignalId;
use crate::prelude::*;

#[derive(Default)]
pub(crate) struct InvalidSignal;

#[derive(Io)]
pub(crate) struct InvalidIo<'a> { out: Output<'a, f64> }

/// An output that stays invalid.
#[signal(name = "Invalid")]
impl InvalidSignal {
    #[on(startup)]
    fn start(&mut self, io: InvalidIo<'_>) { io.out.invalidate(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SignalGraph, SignalRegistry, test_support::signal_config};

    #[test]
    fn invalid_is_never_valid() {
        let runtime = SignalGraph::from_configs(
            &[signal_config("Invalid:none", "Invalid", vec![])],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        assert!(!runtime.is_valid(&SignalId::from("Invalid:none")));
        assert_eq!(
            runtime.signal_value(&SignalId::from("Invalid:none")),
            Some(SignalValue::Number(0.0))
        );
    }
}
