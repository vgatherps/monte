use crate::prelude::*;

#[derive(Params)]
struct Interval {
    #[param(gt = 0)]
    interval_seconds: f64,
}

pub(crate) struct TimeClockSignal {
    interval_ns: u64,
}

#[derive(Io)]
pub(crate) struct ClockIo<'a> {
    tick: Output<'a, f64>,
}

/// Pulse once per clock interval in seconds.
#[signal(name = "TimeClock")]
impl TimeClockSignal {
    #[init]
    fn init(params: Interval, config: &SignalConfig) -> Result<Self, BuildError> {
        let ns = (params.interval_seconds * 1_000_000_000.0).round();
        if !(1.0..u64::MAX as f64).contains(&ns) {
            return Err(BuildError::invalid(config, "interval_seconds", "must map to a positive u64 nanosecond interval"));
        }
        Ok(Self { interval_ns: ns as u64 })
    }

    #[on(clock(interval_ns))]
    fn pulse(&mut self, io: ClockIo<'_>) {
        io.tick.set(1.0);
    }

    #[on(startup, after_packet)]
    fn reset(&mut self, io: ClockIo<'_>) {
        io.tick.set(0.0);
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_notification, assert_signal_number_close, signal_config},
    };
    use serde_json::Value;

    #[test]
    fn time_clock_fires_on_matching_interval_and_cleans_up() {
        let mut runtime = SignalGraph::from_configs(
            &[signal_config(
                "TimeClock:100ms",
                "TimeClock",
                vec![("interval_seconds", Value::from(0.1))],
            )],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        assert_signal_number_close(&runtime, "TimeClock:100ms", 0.0);

        let updates = runtime.on_time_clock(100_000_000, &[100_000_000]);
        assert_notification(&updates, "TimeClock:100ms", true, false);
        assert_signal_number_close(&runtime, "TimeClock:100ms", 1.0);

        let updates = runtime.on_after_packet();
        assert_notification(&updates, "TimeClock:100ms", true, false);
        assert_signal_number_close(&runtime, "TimeClock:100ms", 0.0);
    }

    /// Each tick reaches only the clocks whose interval fired on it, whatever
    /// its timestamp: at 0.3 s only the 300 ms clock pulses, at 0.6 s both.
    #[test]
    fn time_clock_pulses_only_on_ticks_of_its_own_interval() {
        let mut runtime = SignalGraph::from_configs(
            &[
                signal_config(
                    "TimeClock:200ms",
                    "TimeClock",
                    vec![("interval_seconds", Value::from(0.2))],
                ),
                signal_config(
                    "TimeClock:300ms",
                    "TimeClock",
                    vec![("interval_seconds", Value::from(0.3))],
                ),
            ],
            &SignalRegistry::with_builtins(),
        )
        .unwrap();

        let updates = runtime.on_time_clock(300_000_123, &[300_000_000]);
        assert_eq!(updates.len(), 1);
        assert_notification(&updates, "TimeClock:300ms", true, false);
        assert_signal_number_close(&runtime, "TimeClock:200ms", 0.0);
        runtime.on_after_packet();

        let updates = runtime.on_time_clock(600_000_456, &[200_000_000, 300_000_000]);
        assert_notification(&updates, "TimeClock:200ms", true, false);
        assert_notification(&updates, "TimeClock:300ms", true, false);
        runtime.on_after_packet();

        assert!(
            runtime
                .on_time_clock(700_000_000, &[100_000_000])
                .is_empty()
        );
        assert_signal_number_close(&runtime, "TimeClock:200ms", 0.0);
        assert_signal_number_close(&runtime, "TimeClock:300ms", 0.0);
    }
}
