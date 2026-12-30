use crate::prelude::*;
use std::collections::VecDeque;

#[derive(Params)]
struct LagParams {
    #[param(min = 0.5e-9, lt = u64::MAX as f64 / 1e9)]
    lag_seconds: f64,
}

pub(crate) struct TimeLagSignal {
    lag_ns: u64,
    history: VecDeque<(u64, Option<f64>)>,
}

#[derive(Io)]
pub(crate) struct LagIo<'a> {
    now: Now<'a>,
    input: Input<'a, f64>,
    lagged: Output<'a, f64>,
}

/// Read the most recent observation at or before the lagged timestamp.
#[signal(name = "TimeLag")]
impl TimeLagSignal {
    #[init]
    fn init(params: LagParams) -> Result<Self, BuildError> {
        Ok(Self {
            lag_ns: (params.lag_seconds * 1e9).round() as u64,
            history: VecDeque::new(),
        })
    }

    #[on(now)]
    fn advance(&mut self, io: LagIo<'_>) {
        let now = io.now.ns();
        // Initially valid inputs have no timestamp until the first event.
        if self.history.is_empty() {
            self.history.push_back((now, io.input.get()));
        }
        let Some(target) = now.checked_sub(self.lag_ns) else {
            return io.lagged.invalidate();
        };
        while self.history.get(1).is_some_and(|&(ts, _)| ts <= target) {
            self.history.pop_front();
        }
        let (ts, value) = self.history[0];
        io.lagged
            .write_or_invalidate(if ts <= target { value } else { None });
    }

    #[on(change, cleanup)]
    fn record(&mut self, io: LagIo<'_>) {
        let Some((ts, value)) = self.history.back_mut() else {
            return;
        };
        let now = io.now.ns();
        if *ts == now {
            *value = io.input.get();
        } else if *ts < now {
            self.history.push_back((now, io.input.get()));
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{apply_book, assert_signal_number_close, signal_config},
    };
    use monte_core::SignalId;
    use serde_json::Value;

    fn lag_runtime(lag_seconds: f64) -> SignalGraph {
        SignalGraph::from_configs(
            &[
                signal_config(
                    "Midpoint:a",
                    "Midpoint",
                    vec![("instrument", Value::String("EX.A".to_owned()))],
                ),
                signal_config(
                    "TimeLag:a",
                    "TimeLag",
                    vec![
                        ("input", Value::String("Midpoint:a".to_owned())),
                        ("lag_seconds", Value::from(lag_seconds)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap()
    }

    #[test]
    fn time_lag_stays_invalid_until_lag_elapses_and_follows_event_time() {
        let mut runtime = lag_runtime(1.0);
        let lag_id = SignalId::from("TimeLag:a");

        runtime.set_now_ns(10_000_000_000);
        apply_book(&mut runtime, "EX.A", 99.0, 101.0); // mid = 100
        assert!(!runtime.is_valid(&lag_id));

        runtime.set_now_ns(10_500_000_000);
        apply_book(&mut runtime, "EX.A", 101.0, 103.0); // mid = 102
        assert!(!runtime.is_valid(&lag_id));

        // Exactly 1.0s after first sample -> should emit 100.0 even without a book update.
        runtime.set_now_ns(11_000_000_000);
        assert!(runtime.is_valid(&lag_id));
        assert_signal_number_close(&runtime, "TimeLag:a", 100.0);

        // At 11.4s, still 100.0; at 11.5s, advances to 102.0.
        runtime.set_now_ns(11_400_000_000);
        assert_signal_number_close(&runtime, "TimeLag:a", 100.0);

        runtime.set_now_ns(11_500_000_000);
        assert_signal_number_close(&runtime, "TimeLag:a", 102.0);
    }

    #[test]
    fn time_lag_coalesces_same_timestamp_updates() {
        let mut runtime = lag_runtime(0.5);

        runtime.set_now_ns(2_000_000_000);
        apply_book(&mut runtime, "EX.A", 99.0, 101.0); // mid = 100
        apply_book(&mut runtime, "EX.A", 103.0, 105.0); // mid = 104 at same ts

        runtime.set_now_ns(2_500_000_000);
        assert_signal_number_close(&runtime, "TimeLag:a", 104.0);
    }

    #[test]
    fn time_lag_propagates_invalidity_after_lag() {
        let mut runtime = lag_runtime(1.0);
        let lag_id = SignalId::from("TimeLag:a");

        runtime.set_now_ns(5_000_000_000);
        apply_book(&mut runtime, "EX.A", 99.0, 101.0); // valid 100

        runtime.set_now_ns(5_500_000_000);
        apply_book(&mut runtime, "EX.A", 105.0, 101.0); // crossed -> invalid

        runtime.set_now_ns(6_000_000_000);
        assert_signal_number_close(&runtime, "TimeLag:a", 100.0);

        runtime.set_now_ns(6_500_000_000);
        assert!(!runtime.is_valid(&lag_id));
    }

    #[test]
    fn time_lag_rejects_non_positive_lag() {
        let res = SignalGraph::from_configs(
            &[
                signal_config("Constant:x", "Constant", vec![("value", Value::from(1.0))]),
                signal_config(
                    "TimeLag:bad",
                    "TimeLag",
                    vec![
                        ("input", Value::String("Constant:x".to_owned())),
                        ("lag_seconds", Value::from(0.0)),
                    ],
                ),
            ],
            &SignalRegistry::with_builtins(),
        );
        assert!(res.is_err());
    }

    #[test]
    fn time_lag_rejects_first_unrepresentable_nanosecond_duration() {
        let seconds = (u64::MAX as f64) / 1e9;
        let config = |lag_seconds: f64| {
            signal_config(
                "lag",
                "TimeLag",
                vec![("input", "mid".into()), ("lag_seconds", lag_seconds.into())],
            )
        };
        let registry = SignalRegistry::with_builtins();
        let build = |seconds| {
            SignalGraph::from_configs(
                &[
                    signal_config("mid", "Constant", vec![("value", 1.into())]),
                    config(seconds),
                ],
                &registry,
            )
        };
        assert!(build(seconds.next_down()).is_ok());
        assert!(build(seconds).is_err());
    }

    #[test]
    fn initial_value_warms_up_from_first_event() {
        let mut runtime = SignalGraph::from_configs(
            &[
                signal_config("one", "Constant", vec![("value", 1.0.into())]),
                signal_config(
                    "lag",
                    "TimeLag",
                    vec![("input", "one".into()), ("lag_seconds", 1.0.into())],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();
        runtime.set_now_ns(10_000_000_000);
        assert!(!runtime.is_valid(&SignalId::from("lag")));
        runtime.set_now_ns(10_999_999_999);
        assert!(!runtime.is_valid(&SignalId::from("lag")));
        runtime.set_now_ns(11_000_000_000);
        assert!(runtime.is_valid(&SignalId::from("lag")));
        assert_signal_number_close(&runtime, "lag", 1.0);
    }
}
