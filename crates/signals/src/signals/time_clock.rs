use crate::prelude::*;

#[derive(Params)]
struct Interval {
    #[param(min = 0.5e-9, lt = u64::MAX as f64 / 1e9)]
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
    fn init(params: Interval) -> Result<Self, BuildError> {
        Ok(Self { interval_ns: (params.interval_seconds * 1e9).round() as u64 })
    }

    #[on(clock(interval_ns))]
    fn pulse(&mut self, io: ClockIo<'_>) {
        io.tick.set(1.0);
    }

    #[on(startup, clock_reset)]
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

    #[test]
    fn falling_edge_reaches_readers_before_previous_packet_publishes() {
        let configs: Vec<monte_config::SignalConfig> = serde_json::from_value(serde_json::json!([
            {"id":"tick", "type":"TimeClock", "interval_seconds":1},
            {"id":"one", "type":"Constant", "value":1},
            {"id":"length", "type":"Constant", "value":3},
            {"id":"ema", "type":"EMA", "input":"tick", "clock":"one", "length":"length"},
            {"id":"idle", "type":"Expression", "signals":["tick"], "expression":"s0 == 0"},
            {"id":"samples.count", "type":"Aggregate", "mode":"count", "input_signal":"tick", "sample_signal":"idle"},
            {"id":"previous", "type":"PreviousPacket", "input_signal":"tick"}
        ])).unwrap();
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        for (second, sample, count) in [(1, 0.5, 1.), (2, 0.625, 2.), (3, 0.65625, 3.)] {
            graph.on_time_clock(second * 1_000_000_000, &[1_000_000_000]);
            graph.on_before_end_of_packet();
            assert_signal_number_close(&graph, "ema", sample);
            assert_signal_number_close(&graph, "samples.count", count);
            let changes = graph.on_after_packet();
            assert_notification(&changes, "ema", true, false);
            assert_notification(&changes, "samples.count", true, false);
            assert_signal_number_close(&graph, "ema", sample / 2.);
            assert_signal_number_close(&graph, "samples.count", count + 1.);
            assert_signal_number_close(&graph, "previous", 0.);
        }
        graph.on_time_clock(4_000_000_000, &[1_000_000_000]);
        graph.on_before_end_of_packet();
        graph.on_after_candle();
        assert_signal_number_close(&graph, "previous", 1.);
        assert_signal_number_close(&graph, "samples.count", 4.);
        assert_signal_number_close(&graph, "ema", 0.6640625);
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
        let resets = runtime.on_after_packet();
        assert_eq!(resets.len(), 1);
        assert_notification(&resets, "TimeClock:300ms", true, false);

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
