//! `BollingerBands` signal.
//!
//! Parameters:
//! - `input`: signal id whose numeric value is sampled.
//! - `clock`: signal id controlling when sampling occurs.
//! - `length`: signal id whose numeric value controls smoothing length.
//! - `num_std`: signal id whose non-negative numeric value sets the band
//!   half-width in standard deviations.
//!
//! Behavior:
//! - Samples `input` exactly when `EMA` with the same `input`, `clock`, and
//!   `length` would, using the same `alpha = 2.0 / (max(length, 2.0) + 1.0)`,
//!   so `middle` equals that `EMA`.
//! - Tracks the exponentially weighted variance with the incremental update
//!   `diff = input - previous_mean`,
//!   `variance = (1 - alpha) * (variance + alpha * diff^2)`, which avoids the
//!   cancellation of `EMA(input^2) - EMA(input)^2`. The mean uses `EMA`'s own
//!   arithmetic, so `middle` matches it bit for bit. The first sample sets the
//!   mean to the input and the variance to zero.
//! - `upper` and `lower` are `middle ± num_std * max(sqrt(variance), min_std)`.
//!   `percent_b` is `(input - lower) / (upper - lower)` for the last sampled
//!   input, invalid while the band has zero or non-finite width.
//! - A clocked update while `input` or `length` is invalid or non-finite
//!   invalidates the output and drops the state, so the next valid sample
//!   starts over, as `EMA` does.
//! - `min_std` is an optional non-negative floor on the standard deviation.
//! - `num_std` is read whenever the output is recomputed; `middle` ignores it.
//!   An invalid, non-finite, or negative `num_std` invalidates the other
//!   outputs without touching the state.

use super::{ema::EmaState, ema_alpha};
use crate::prelude::*;

#[derive(Clone, Copy, Debug)]
struct BandState {
    ema: EmaState,
    variance: f64,
    // Keep the actual input minus mean even when the EMA resets its anchor.
    residual: f64,
}

impl BandState {
    fn new(input: f64) -> Self {
        Self {
            ema: EmaState::new(input),
            variance: 0.0,
            residual: 0.0,
        }
    }

    fn step(self, input: f64, alpha: f64) -> Self {
        let (ema, diff) = self.ema.step(input, alpha);
        Self {
            ema,
            variance: (1.0 - alpha) * (self.variance + alpha * diff * diff),
            residual: (1.0 - alpha) * diff,
        }
    }

    fn percent_b(self, half_width: f64) -> Option<f64> {
        let mean = self.ema.mean();
        let width = 2.0 * half_width;
        if !width.is_finite() || half_width <= 0.0 || mean + half_width <= mean - half_width {
            return None;
        }
        Some(0.5 + self.residual / width)
    }
}

#[derive(Default)]
pub(crate) struct BollingerBandsSignal {
    state: Option<BandState>,
    std_dev: f64,
}

#[derive(Io)]
pub(crate) struct BandIo<'a> {
    input: Input<'a, f64>,
    clock: Input<'a, f64>,
    length: Input<'a, f64>,
    num_std: Input<'a, f64>,
    min_std: Option<Input<'a, f64>>,
    middle: Output<'a, f64>,
    upper: Output<'a, f64>,
    lower: Output<'a, f64>,
    percent_b: Output<'a, f64>,
}

/// Compute exponentially weighted Bollinger bands.
#[signal(name = "BollingerBands")]
impl BollingerBandsSignal {
    #[on(change)]
    fn sample(&mut self, io: BandIo<'_>) {
        if io.clock.active() {
            self.state = match (io.input.get(), io.length.get()) {
                (Some(input), Some(length)) => Some(match self.state {
                    Some(previous) => previous.step(input, ema_alpha(length)),
                    None => BandState::new(input),
                }),
                _ => None,
            }
            .filter(|s| s.ema.mean().is_finite() && s.variance.is_finite());
            if let Some(state) = self.state {
                self.std_dev = state.variance.max(0.0).sqrt();
            }
        }
        self.refresh(io);
    }

    // Cleanup can reset num_std but must not take another sample.
    #[on(cleanup)]
    fn refresh(&mut self, io: BandIo<'_>) {
        let Some(state) = self.state else {
            io.middle.invalidate();
            io.upper.invalidate();
            io.lower.invalidate();
            io.percent_b.invalidate();
            return;
        };
        let mean = state.ema.mean();
        io.middle.write(mean);
        let floor = io
            .min_std
            .map_or(Some(0.0), |s| s.get().filter(|n| *n >= 0.0));
        let half = io
            .num_std
            .get()
            .filter(|n| *n >= 0.0)
            .zip(floor)
            .map(|(n, floor)| n * self.std_dev.max(floor));
        io.upper.write_or_invalidate(half.map(|w| mean + w));
        io.lower.write_or_invalidate(half.map(|w| mean - w));
        io.percent_b
            .write_or_invalidate(half.and_then(|w| state.percent_b(w)));
    }
}

#[cfg(test)]
mod tests {
    use super::{BandState, ema_alpha};
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{apply_book, assert_signal_number_close, signal_config},
    };
    use monte_core::Side;
    use monte_core::SignalId;
    use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};
    use serde_json::Value;

    const OUTPUTS: [&str; 4] = ["middle", "upper", "lower", "percent_b"];

    fn band_id(output: &str) -> String {
        format!("band.{output}")
    }

    fn band_config(input: &str, clock: &str) -> monte_config::SignalConfig {
        signal_config(
            "band",
            "BollingerBands",
            vec![
                ("input", Value::String(input.to_owned())),
                ("clock", Value::String(clock.to_owned())),
                ("length", Value::String("Constant:length".to_owned())),
                ("num_std", Value::String("Constant:num_std".to_owned())),
            ],
        )
    }

    #[test]
    fn outputs_notify_once_across_an_end_of_packet_cutoff() {
        let configs: Vec<monte_config::SignalConfig> = serde_json::from_value(serde_json::json!([
            {"id":"c:x", "type":"Constant", "value":2.0},
            {"id":"c:one", "type":"Constant", "value":1.0},
            {"id":"c:len", "type":"Constant", "value":3.0},
            {"id":"c:std", "type":"Constant", "value":1.0},
            {"id":"a", "type":"Accumulator", "input_signal":"c:x", "snap_signal":"c:one"},
            {"id":"band", "type":"BollingerBands", "input":"a", "clock":"c:one",
             "length":"c:len", "num_std":"c:std"},
            {"id":"b2", "type":"Accumulator", "input_signal":"c:x", "snap_signal":"c:one"}
        ]))
        .unwrap();
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();

        // Both accumulators start at zero, so startup seeds the band at zero.
        for (total, mean, percent_b) in [
            (2.0, 1.0, 1.0),
            (4.0, 2.5, 0.5 + 1.5 / 11_f64.sqrt()),
            (6.0, 4.25, 0.5 + 3.5 / 71_f64.sqrt()),
        ] {
            let notes = graph.on_before_end_of_packet();
            let mut ids = notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>();
            ids.sort_unstable();
            // On the first sample the lower band stays at zero.
            if total == 2.0 {
                assert_eq!(
                    ids,
                    ["a", "b2", "band.middle", "band.percent_b", "band.upper"]
                );
            } else {
                assert_eq!(
                    ids,
                    [
                        "a",
                        "b2",
                        "band.lower",
                        "band.middle",
                        "band.percent_b",
                        "band.upper"
                    ]
                );
            }
            assert_signal_number_close(&graph, "a", total);
            assert_signal_number_close(&graph, "band.middle", mean);
            assert_signal_number_close(&graph, "b2", total);
            assert_signal_number_close(&graph, "band.percent_b", percent_b);
            graph.on_after_packet();
        }
    }

    #[test]
    fn num_std_reset_refreshes_width_without_sampling_again() {
        let mut configs = vec![
            signal_config("clock", "Constant", vec![("value", 1.0.into())]),
            signal_config("Constant:length", "Constant", vec![("value", 3.0.into())]),
            signal_config("trade", "Trade", vec![("instrument", "EX.A".into())]),
        ];
        let mut config = band_config("trade.price", "clock");
        config
            .params
            .insert("num_std".into(), "trade.quantity".into());
        configs.push(config);
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();

        apply_trade(&mut graph, 1, 10.0);
        assert_bands(&graph, 5.0, 5.0, Some(1.0));
        graph.on_after_packet();
        assert_bands(&graph, 5.0, 0.0, None);
    }

    /// Bands over the midpoint of `EX.A`, clocked by `Constant:clock`, next to
    /// an `EMA` with the same input, clock, and length.
    fn midpoint_runtime(clock: f64, length: f64, num_std: f64) -> SignalGraph {
        let mut configs = vec![
            signal_config(
                "Midpoint:a",
                "Midpoint",
                vec![("instrument", Value::String("EX.A".to_owned()))],
            ),
            signal_config(
                "Constant:clock",
                "Constant",
                vec![("value", Value::from(clock))],
            ),
            signal_config(
                "Constant:length",
                "Constant",
                vec![("value", Value::from(length))],
            ),
            signal_config(
                "Constant:num_std",
                "Constant",
                vec![("value", Value::from(num_std))],
            ),
            signal_config(
                "EMA:a",
                "EMA",
                vec![
                    ("input", Value::String("Midpoint:a".to_owned())),
                    ("clock", Value::String("Constant:clock".to_owned())),
                    ("length", Value::String("Constant:length".to_owned())),
                ],
            ),
        ];
        configs.push(band_config("Midpoint:a", "Constant:clock"));
        SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap()
    }

    fn assert_bands(runtime: &SignalGraph, middle: f64, half_width: f64, percent_b: Option<f64>) {
        assert_signal_number_close(runtime, &band_id("middle"), middle);
        assert_signal_number_close(runtime, &band_id("upper"), middle + half_width);
        assert_signal_number_close(runtime, &band_id("lower"), middle - half_width);
        match percent_b {
            Some(expected) => assert_signal_number_close(runtime, &band_id("percent_b"), expected),
            None => assert!(!runtime.is_valid(&SignalId::from(band_id("percent_b")))),
        }
    }

    #[test]
    fn bands_follow_exponentially_weighted_mean_and_variance() {
        // length 3 -> alpha 0.5.
        let mut runtime = midpoint_runtime(1.0, 3.0, 2.0);

        // First sample: mean 11, variance 0, so percent_b is undefined.
        apply_book(&mut runtime, "EX.A", 10.0, 12.0);
        assert_bands(&runtime, 11.0, 0.0, None);

        // diff 4 -> mean 13, variance 0.5 * (0 + 0.5 * 16) = 4, std 2.
        apply_book(&mut runtime, "EX.A", 14.0, 16.0);
        assert_bands(&runtime, 13.0, 4.0, Some((15.0 - 9.0) / 8.0));

        // diff -6 -> mean 10, variance 0.5 * (4 + 0.5 * 36) = 11.
        apply_book(&mut runtime, "EX.A", 6.0, 8.0);
        let half_width = 2.0 * 11.0_f64.sqrt();
        assert_bands(
            &runtime,
            10.0,
            half_width,
            Some((7.0 - (10.0 - half_width)) / (2.0 * half_width)),
        );
    }

    #[test]
    fn middle_matches_ema() {
        let mut runtime = midpoint_runtime(1.0, 5.0, 2.0);
        for (bid, ask) in [(10.0, 12.0), (11.0, 13.0), (9.0, 10.0), (15.0, 16.0)] {
            apply_book(&mut runtime, "EX.A", bid, ask);
            assert_eq!(
                runtime.signal_value(&SignalId::from(band_id("middle"))),
                runtime.signal_value(&SignalId::from("EMA:a"))
            );
        }
    }

    #[test]
    fn does_not_sample_while_clock_is_zero() {
        let mut runtime = midpoint_runtime(0.0, 3.0, 2.0);

        apply_book(&mut runtime, "EX.A", 10.0, 12.0);

        for output in OUTPUTS {
            assert!(!runtime.is_valid(&SignalId::from(band_id(output))));
        }
    }

    #[test]
    fn zero_num_std_collapses_the_band() {
        let mut runtime = midpoint_runtime(1.0, 3.0, 0.0);

        apply_book(&mut runtime, "EX.A", 10.0, 12.0);
        apply_book(&mut runtime, "EX.A", 14.0, 16.0);

        assert_bands(&runtime, 13.0, 0.0, None);
    }

    #[test]
    fn negative_num_std_invalidates_all_but_middle() {
        let mut runtime = midpoint_runtime(1.0, 3.0, -1.0);

        apply_book(&mut runtime, "EX.A", 10.0, 12.0);
        apply_book(&mut runtime, "EX.A", 14.0, 16.0);

        assert_signal_number_close(&runtime, &band_id("middle"), 13.0);
        for output in ["upper", "lower", "percent_b"] {
            assert!(!runtime.is_valid(&SignalId::from(band_id(output))));
        }
    }

    #[test]
    fn samples_once_per_trade_and_holds_through_impulse_cleanup() {
        let configs = vec![
            signal_config("trade", "Trade", vec![("instrument", "EX.A".into())]),
            signal_config(
                "Expression:clock",
                "Expression",
                vec![
                    ("expression", Value::String("s0 != 0".to_owned())),
                    (
                        "signals",
                        Value::Array(vec![Value::String("trade.quantity".to_owned())]),
                    ),
                ],
            ),
            signal_config(
                "Constant:length",
                "Constant",
                vec![("value", Value::from(3.0))],
            ),
            signal_config(
                "Constant:num_std",
                "Constant",
                vec![("value", Value::from(2.0))],
            ),
            band_config("trade.price", "Expression:clock"),
        ];
        let mut runtime =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();

        apply_trade(&mut runtime, 1, 10.0);
        runtime.on_after_packet();
        assert_bands(&runtime, 10.0, 0.0, None);

        // Same arithmetic as the midpoint test: mean 12, variance 4, std 2.
        apply_trade(&mut runtime, 2, 14.0);
        assert_bands(&runtime, 12.0, 4.0, Some((14.0 - 8.0) / 8.0));

        // Cleanup zeroes the price impulse and the clock; the band holds.
        runtime.on_after_packet();
        assert_bands(&runtime, 12.0, 4.0, Some((14.0 - 8.0) / 8.0));
    }

    #[test]
    fn validity_only_clock_tick_samples_bollinger_band() {
        let mut configs = vec![
            signal_config(
                "Midpoint:a",
                "Midpoint",
                vec![("instrument", Value::String("EX.B".to_owned()))],
            ),
            signal_config("trade", "Trade", vec![("instrument", "EX.A".into())]),
            signal_config(
                "Constant:one",
                "Constant",
                vec![("value", Value::from(1.0))],
            ),
            signal_config("Invalid:off", "Invalid", vec![]),
            signal_config(
                "Cond:clock",
                "Cond",
                vec![
                    ("condition", Value::String("trade.quantity".to_owned())),
                    ("signal_if_true", Value::String("Constant:one".to_owned())),
                    ("signal_if_false", Value::String("Invalid:off".to_owned())),
                ],
            ),
            signal_config(
                "Constant:length",
                "Constant",
                vec![("value", Value::from(3.0))],
            ),
            signal_config(
                "Constant:num_std",
                "Constant",
                vec![("value", Value::from(2.0))],
            ),
        ];
        configs.push(band_config("Midpoint:a", "Cond:clock"));
        let mut runtime =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();

        apply_book(&mut runtime, "EX.B", 10.0, 12.0);
        runtime.on_after_packet();
        apply_trade(&mut runtime, 1, 100.0);
        runtime.on_after_packet();
        assert_bands(&runtime, 11.0, 0.0, None);

        // Next trade flips Cond:clock invalid -> valid with the same value (1.0).
        apply_book(&mut runtime, "EX.B", 14.0, 16.0);
        runtime.on_after_packet();
        apply_trade(&mut runtime, 2, 100.0);
        runtime.on_after_packet();
        assert_bands(&runtime, 13.0, 4.0, Some((15.0 - 9.0) / 8.0));
    }

    #[test]
    fn variance_overflow_invalidates_and_resets_state() {
        let mut runtime = midpoint_runtime(1.0, 3.0, 2.0);

        // First sample at 1e200 is finite.
        apply_book(&mut runtime, "EX.A", 1e200, 1e200);
        assert!(runtime.is_valid(&SignalId::from(band_id("middle"))));

        // Second sample at 2e200 has diff = 1e200 -> diff * diff overflows to inf.
        // All outputs including middle must invalidate and clear state.
        apply_book(&mut runtime, "EX.A", 2e200, 2e200);
        for output in OUTPUTS {
            assert!(
                !runtime.is_valid(&SignalId::from(band_id(output))),
                "{output} should be invalid after variance overflow"
            );
        }

        // Next finite sample restarts cleanly with zero variance.
        apply_book(&mut runtime, "EX.A", 10.0, 12.0);
        assert_bands(&runtime, 11.0, 0.0, None);
    }

    #[test]
    fn after_packet_impulse_reset_does_not_double_sample_with_persistent_clock() {
        let mut configs = vec![
            signal_config("trade", "Trade", vec![("instrument", "EX.A".into())]),
            signal_config(
                "Constant:clock",
                "Constant",
                vec![("value", Value::from(1.0))],
            ),
            signal_config(
                "Constant:length",
                "Constant",
                vec![("value", Value::from(3.0))],
            ),
            signal_config(
                "Constant:num_std",
                "Constant",
                vec![("value", Value::from(2.0))],
            ),
        ];
        configs.push(band_config("trade.price", "Constant:clock"));
        let mut runtime =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();

        apply_trade(&mut runtime, 1, 100.0);
        let middle_before = runtime.signal_value(&SignalId::from(band_id("middle")));
        let upper_before = runtime.signal_value(&SignalId::from(band_id("upper")));

        runtime.on_after_packet();
        assert_eq!(
            runtime.signal_value(&SignalId::from(band_id("middle"))),
            middle_before
        );
        assert_eq!(
            runtime.signal_value(&SignalId::from(band_id("upper"))),
            upper_before
        );
    }

    #[test]
    fn long_flat_run_matches_closed_form_and_recovers_on_move() {
        let alpha = ema_alpha(20_000.0);
        let mut state = BandState::new(194.75);
        for _ in 0..720_000 {
            state = state.step(195.75, alpha);
        }
        // With unit step size, residual = q^n and variance = q^n * (1 - q^n).
        // Compute q^n independently, avoiding rounding 1 - alpha before powering.
        let residual = libm::exp(720_000.0 * libm::log1p(-alpha));
        let variance = residual * (1.0 - residual);
        assert!((state.residual / residual - 1.0).abs() < 1e-10);
        assert!((state.variance / variance - 1.0).abs() < 1e-10);
        assert_eq!(state.ema.mean(), 195.75);
        assert_eq!(state.percent_b(state.variance.sqrt()), None);
        let moved = state.step(196.75, alpha);
        assert!(moved.percent_b(moved.variance.sqrt()).unwrap() > 1.0);
    }

    #[test]
    fn changing_inputs_and_lengths_match_high_precision_reference() {
        // Python Decimal, precision 80, starting from the exact f64 inputs.
        // At each step use d = x - m, m += a*d, v = (1-a)*(v + a*d*d).
        for (initial, inputs, lengths, mean, variance, percent_b) in [
            (
                1e-9,
                [1e-8, 2e-9, -1e-8],
                [3.0, 20.0, 5.0],
                1.1111111111111113e-10,
                6.403527336860671e-17,
                -0.13177036944887005,
            ),
            (
                1e12,
                [1e12 + 0.125, 1e12 - 0.25, 1e12 + 0.5],
                [5.0, 20.0, 20_000.0],
                1000000000000.0139,
                0.010494361036310157,
                2.872379279668993,
            ),
            (
                0.0,
                [1e12, 0.0, -2e9],
                [20_000.0, 5.0, 3.0],
                -966668333.2500042,
                3.4397219083487494e19,
                0.4119056456880806,
            ),
        ] {
            let mut state = BandState::new(initial);
            for (input, length) in inputs.into_iter().zip(lengths) {
                state = state.step(input, ema_alpha(length));
            }
            assert!((state.ema.mean() / mean - 1.0).abs() < 1e-13);
            assert!((state.variance / variance - 1.0).abs() < 1e-13);
            assert!((state.percent_b(state.variance.sqrt()).unwrap() - percent_b).abs() < 1e-13);
        }
    }

    #[test]
    fn percent_b_requires_distinct_bounds_even_with_positive_variance() {
        let state = BandState::new(10.0).step(12.0, 0.5);
        assert_eq!(state.variance, 1.0);
        assert_eq!(state.percent_b(1e-16), None);
    }

    #[test]
    fn constant_price_keeps_percent_b_invalid_despite_ema_rounding() {
        for num_std in [1.0, 2.0] {
            let mut configs = vec![
                signal_config(
                    "Midpoint:a",
                    "Midpoint",
                    vec![("instrument", Value::String("EX.A".to_owned()))],
                ),
                signal_config(
                    "TimeClock:clk",
                    "TimeClock",
                    vec![("interval_seconds", Value::from(1.0))],
                ),
                signal_config(
                    "Constant:length",
                    "Constant",
                    vec![("value", Value::from(5.0))],
                ),
                signal_config(
                    "Constant:num_std",
                    "Constant",
                    vec![("value", Value::from(num_std))],
                ),
            ];
            configs.push(band_config("Midpoint:a", "TimeClock:clk"));
            let mut runtime =
                SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
            apply_book(&mut runtime, "EX.A", 195.5, 196.0);
            let interval = 1_000_000_000_u64;
            for k in 1..=5_u64 {
                runtime.on_time_clock(k * interval, &[interval]);
                runtime.on_before_end_of_packet();
                runtime.on_after_packet();
            }
            let upper = runtime
                .signal(&SignalId::from(band_id("upper")))
                .unwrap()
                .as_f64()
                .unwrap();
            let lower = runtime
                .signal(&SignalId::from(band_id("lower")))
                .unwrap()
                .as_f64()
                .unwrap();
            let percent_b = runtime.signal(&SignalId::from(band_id("percent_b")));
            assert_eq!(
                upper, lower,
                "num_std={num_std}: flat series has zero width"
            );
            assert!(
                percent_b.is_none(),
                "num_std={num_std}: percent_b must stay invalid on constant price, got {:?}",
                percent_b
            );
        }

        // After a move, percent_b becomes invalid when both bounds round to the mean.
        let mut configs = vec![
            signal_config(
                "Midpoint:a",
                "Midpoint",
                vec![("instrument", Value::String("EX.A".to_owned()))],
            ),
            signal_config(
                "TimeClock:clk",
                "TimeClock",
                vec![("interval_seconds", Value::from(1.0))],
            ),
            signal_config(
                "Constant:length",
                "Constant",
                vec![("value", Value::from(5.0))],
            ),
            signal_config(
                "Constant:num_std",
                "Constant",
                vec![("value", Value::from(1.0))],
            ),
        ];
        configs.push(band_config("Midpoint:a", "TimeClock:clk"));
        let mut runtime =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let interval = 1_000_000_000_u64;
        apply_book(&mut runtime, "EX.A", 195.5, 196.0);
        runtime.on_time_clock(interval, &[interval]);
        runtime.on_before_end_of_packet();
        runtime.on_after_packet();
        apply_book(&mut runtime, "EX.A", 196.5, 197.0);
        runtime.on_time_clock(2 * interval, &[interval]);
        runtime.on_before_end_of_packet();
        runtime.on_after_packet();
        apply_book(&mut runtime, "EX.A", 195.5, 196.0);
        for k in 3..=400_u64 {
            runtime.on_time_clock(k * interval, &[interval]);
            runtime.on_before_end_of_packet();
            runtime.on_after_packet();
        }
        assert!(
            !runtime.is_valid(&SignalId::from(band_id("percent_b"))),
            "percent_b must be invalid once the bounds coincide"
        );

        // Overflowing 2.0 * half_width to +inf must invalidate percent_b rather than emitting 0.0.
        let mut overflow_runtime = midpoint_runtime(1.0, 3.0, 1e308);
        apply_book(&mut overflow_runtime, "EX.A", -1.0, 1.0);
        apply_book(&mut overflow_runtime, "EX.A", 1.0, 3.0);
        assert!(
            !overflow_runtime.is_valid(&SignalId::from(band_id("percent_b"))),
            "percent_b must be invalid when 2.0 * half_width overflows to infinity"
        );
    }

    fn floored_id(output: &str) -> String {
        format!("floored.{output}")
    }

    fn floored_config(input: &str, clock: &str) -> monte_config::SignalConfig {
        let mut config = band_config(input, clock);
        config.id = Some(SignalId::from("floored"));
        config
            .params
            .insert("min_std".into(), Value::String("min_std".to_owned()));
        config
    }

    /// Unfloored and floored bands with length 60 and `num_std` 2 over the
    /// midpoint of `EX.A`. `min_std` is the signal used as the floor.
    fn floored_runtime(
        clock: monte_config::SignalConfig,
        min_std: Vec<monte_config::SignalConfig>,
    ) -> SignalGraph {
        let clock_id = clock.id.as_ref().unwrap().to_string();
        let mut configs = vec![
            clock,
            signal_config(
                "Midpoint:a",
                "Midpoint",
                vec![("instrument", Value::String("EX.A".to_owned()))],
            ),
            signal_config(
                "Constant:length",
                "Constant",
                vec![("value", Value::from(60.0))],
            ),
            signal_config(
                "Constant:num_std",
                "Constant",
                vec![("value", Value::from(2.0))],
            ),
        ];
        configs.extend(min_std);
        configs.push(band_config("Midpoint:a", &clock_id));
        configs.push(floored_config("Midpoint:a", &clock_id));
        SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap()
    }

    fn assert_floored_matches_unfloored(runtime: &SignalGraph, outputs: &[&str]) {
        for output in outputs {
            let floored = SignalId::from(floored_id(output));
            assert!(runtime.is_valid(&floored), "{output} should be valid");
            // Exact equality: an inactive floor must not change any bits.
            assert_eq!(
                runtime.signal_value(&floored),
                runtime.signal_value(&SignalId::from(band_id(output))),
                "{output}"
            );
        }
    }

    #[test]
    fn min_std_floors_quiet_bands_and_leaves_volatile_bands_unchanged() {
        let alpha = ema_alpha(60.0);
        let ceiling = 0.5 + ((1.0 - alpha) / alpha).sqrt() / 4.0;
        assert!((ceiling - 1.858).abs() < 1e-3);

        for tick in [1.0, 2.0] {
            let mut runtime = floored_runtime(
                signal_config(
                    "Constant:clock",
                    "Constant",
                    vec![("value", Value::from(1.0))],
                ),
                vec![signal_config(
                    "min_std",
                    "Constant",
                    vec![("value", Value::from(5.0))],
                )],
            );

            // Flat: zero variance, so only the floored percent_b is defined.
            for _ in 0..2 {
                apply_book(&mut runtime, "EX.A", 99.5, 100.5);
            }
            assert_bands(&runtime, 100.0, 0.0, None);
            assert_signal_number_close(&runtime, &floored_id("upper"), 110.0);
            assert_signal_number_close(&runtime, &floored_id("lower"), 90.0);
            assert_signal_number_close(&runtime, &floored_id("percent_b"), 0.5);
            assert_floored_matches_unfloored(&runtime, &["middle"]);

            // Any small move pins the unfloored percent_b to its ceiling; the
            // floored one is proportional to the move.
            apply_book(&mut runtime, "EX.A", 99.5 + tick, 100.5 + tick);
            assert_signal_number_close(&runtime, &band_id("percent_b"), ceiling);
            assert_signal_number_close(
                &runtime,
                &floored_id("percent_b"),
                0.5 + (1.0 - alpha) * tick / 20.0,
            );
            assert_floored_matches_unfloored(&runtime, &["middle"]);

            // sqrt(variance) is now about 8.7, above the floor of 5.
            apply_book(&mut runtime, "EX.A", 149.5, 150.5);
            assert_floored_matches_unfloored(&runtime, &OUTPUTS);
        }
    }

    #[test]
    fn invalid_min_std_invalidates_width_and_keeps_state() {
        // min_std = 1 / Midpoint:b, so EX.B's book can make it missing,
        // negative, or non-finite. The clock is quiet while EX.B changes.
        let mut runtime = floored_runtime(
            signal_config(
                "TimeClock:clk",
                "TimeClock",
                vec![("interval_seconds", Value::from(1.0))],
            ),
            vec![
                signal_config(
                    "Midpoint:b",
                    "Midpoint",
                    vec![("instrument", Value::String("EX.B".to_owned()))],
                ),
                signal_config(
                    "min_std",
                    "Expression",
                    vec![
                        ("expression", Value::String("1 / s0".to_owned())),
                        (
                            "signals",
                            Value::Array(vec![Value::String("Midpoint:b".to_owned())]),
                        ),
                    ],
                ),
            ],
        );
        let assert_only_middle_valid = |runtime: &SignalGraph| {
            assert_floored_matches_unfloored(runtime, &["middle"]);
            for output in ["upper", "lower", "percent_b"] {
                assert!(
                    !runtime.is_valid(&SignalId::from(floored_id(output))),
                    "{output} should be invalid"
                );
            }
        };

        let interval = 1_000_000_000_u64;
        for (k, mid) in [(1, 100.0), (2, 104.0)] {
            apply_book(&mut runtime, "EX.A", mid - 0.5, mid + 0.5);
            runtime.on_time_clock(k * interval, &[interval]);
            runtime.on_before_end_of_packet();
            runtime.on_after_packet();
            runtime.on_after_packet();
        }
        // No EX.B book yet, then min_std = -1, then 1 / 0.
        assert_only_middle_valid(&runtime);
        for (bid, ask) in [(-2.0, 0.0), (-1.0, 1.0)] {
            // Recover in between, so each bad value is what invalidates.
            apply_book(&mut runtime, "EX.B", 999.0, 1001.0);
            // The mean and variance survived: a tiny floor matches no floor.
            assert_floored_matches_unfloored(&runtime, &OUTPUTS);
            apply_book(&mut runtime, "EX.B", bid, ask);
            assert_only_middle_valid(&runtime);
        }
    }

    #[test]
    fn min_std_is_an_optional_signal_dependency() {
        let registry = SignalRegistry::with_builtins();
        let dependencies = |config: &monte_config::SignalConfig| {
            let mut ids = Vec::new();
            registry
                .build(config, &mut Default::default())
                .unwrap()
                .visit_inputs(&mut |_, id| ids.push(id.clone()));
            ids
        };
        let mut config = band_config("input", "clock");
        let omitted = dependencies(&config);
        assert_eq!(omitted.len(), 4);
        config.params.insert("min_std".into(), Value::Null);
        assert_eq!(dependencies(&config), omitted);
        for name in ["floor", "other"] {
            config.params.insert("min_std".into(), name.into());
            assert_eq!(dependencies(&config).last(), Some(&SignalId::from(name)));
        }
        for bad in [Value::from(1.0), Value::from(true)] {
            config.params.insert("min_std".into(), bad);
            assert!(
                matches!(registry.build(&config, &mut Default::default()), Err(crate::BuildError::InvalidField { field, .. }) if field == "min_std")
            );
        }
    }

    fn apply_trade(runtime: &mut SignalGraph, timestamp_ns: u64, price: f64) {
        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        runtime.on_trade_update(&FeedTradeUpdate::new(
            &feed,
            TradeUpdate::new(timestamp_ns, Side::Buy, price, 1.0),
        ));
    }
}
