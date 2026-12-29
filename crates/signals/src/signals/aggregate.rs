use crate::prelude::*;

#[derive(Params)]
struct StatsParams {
    start_ns: Option<u64>,
}

pub(crate) struct RunningStatsSignal {
    start_ns: u64,
    sample_at_packet_end: bool,
    sample_active: bool,
    previous: f64,
    sum: f64,
    delta: f64,
    min: f64,
    max: f64,
    count: u64,
}

#[derive(Io)]
pub(crate) struct StatsIo<'a> {
    input_signal: Input<'a, f64>,
    sample_signal: Option<Input<'a, f64>>,
    now: Now<'a>,
    sum: Output<'a, f64>,
    delta: Output<'a, f64>,
    min: Output<'a, f64>,
    max: Output<'a, f64>,
    mean: Output<'a, f64>,
    first: Output<'a, f64>,
    last: Output<'a, f64>,
    count: Output<'a, f64>,
}

/// Track statistics at packet end or when the sample signal turns valid and nonzero.
#[signal(name = "RunningStats")]
impl RunningStatsSignal {
    #[init]
    fn init(params: StatsParams, config: &SignalConfig) -> Result<Self, BuildError> {
        Ok(Self {
            start_ns: params.start_ns.unwrap_or(0),
            sample_at_packet_end: config
                .params
                .get("sample_signal")
                .is_none_or(|v| v.is_null()),
            sample_active: false,
            previous: 0.0,
            sum: 0.0,
            delta: 0.0,
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            count: 0,
        })
    }

    #[on(startup)]
    fn start(&mut self, io: StatsIo<'_>) {
        io.sum.write(0.0);
        io.delta.write(0.0);
        io.count.write(0.0);
    }

    #[on(change)]
    fn edge(&mut self, io: StatsIo<'_>) {
        let Some(trigger) = io.sample_signal else {
            return;
        };
        let active = trigger.active();
        let rising = active && !self.sample_active;
        self.sample_active = active;
        if rising {
            self.sample(io);
        }
    }

    #[on(cleanup)]
    fn rearm(&mut self, io: StatsIo<'_>) {
        self.sample_active = io.sample_signal.is_some_and(Input::active);
    }

    #[on(before_end_of_packet(self.sample_at_packet_end))]
    fn sample(&mut self, io: StatsIo<'_>) {
        let Some(input) = io.input_signal.get() else {
            return;
        };
        // Warmup moves the delta baseline without contributing to the window.
        let previous = std::mem::replace(&mut self.previous, input);
        if io.now.ns() < self.start_ns {
            return;
        }
        self.count += 1;
        self.sum += input;
        self.delta += input - previous;
        self.min = self.min.min(input);
        self.max = self.max.max(input);
        if self.count == 1 {
            io.first.write(input);
        }
        io.last.write(input);
        io.count.write(self.count as f64);
        io.sum.write(self.sum);
        io.delta.write(self.delta);
        io.min.write(self.min);
        io.max.write(self.max);
        io.mean.write(self.sum / self.count as f64);
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_signal_number_close, signal_config},
    };
    use monte_core::{Side, SignalId};
    use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};
    use serde_json::Value;

    const PRICE: &str = "packet.min_price";
    const COUNTER: &str = "packets";
    const SECOND: u64 = 1_000_000_000;

    fn stats(id: &str, input: &str, extra: Vec<(&str, Value)>) -> monte_config::SignalConfig {
        let mut params = vec![("input_signal", input.into())];
        params.extend(extra);
        signal_config(id, "RunningStats", params)
    }

    fn graph(windows: Vec<monte_config::SignalConfig>) -> SignalGraph {
        let mut configs = vec![
            signal_config("packet", "TradePacket", vec![("instrument", "EX.A".into())]),
            signal_config(
                "counts",
                "MarketDataCounts",
                vec![("instrument", "EX.A".into())],
            ),
            signal_config(
                COUNTER,
                "ToNumber",
                vec![("input", "counts.packets".into())],
            ),
            signal_config("clock", "TimeClock", vec![("interval_seconds", 1.into())]),
        ];
        configs.extend(windows);
        SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap()
    }

    fn packet(runtime: &mut SignalGraph, now_ns: u64, prices: &[f64]) {
        runtime.set_now_ns(now_ns);
        let mut feed = Feed::new("EX.A");
        runtime.apply_feed_subscriptions(&mut feed);
        for &price in prices {
            runtime.on_trade_update(&FeedTradeUpdate::new(
                &feed,
                TradeUpdate::new(now_ns, Side::Buy, price, 1.0),
            ));
        }
        runtime.on_before_end_of_packet();
        runtime.on_after_packet();
    }

    fn tick(runtime: &mut SignalGraph, now_ns: u64) {
        runtime.on_time_clock(now_ns, &[SECOND]);
        runtime.on_before_end_of_packet();
        runtime.on_after_packet();
    }

    fn assert_empty(runtime: &SignalGraph) {
        for id in ["stats.sum", "stats.delta", "stats.count"] {
            assert!(
                runtime.is_valid(&SignalId::from(id)),
                "{id} should be valid"
            );
            assert_signal_number_close(runtime, id, 0.0);
        }
        for id in [
            "stats.min",
            "stats.max",
            "stats.mean",
            "stats.first",
            "stats.last",
        ] {
            assert!(
                !runtime.is_valid(&SignalId::from(id)),
                "{id} should be invalid"
            );
        }
    }

    #[test]
    fn packet_samples_skip_warmup_and_packets_without_a_trade() {
        let mut runtime = graph(vec![stats(
            "stats",
            PRICE,
            vec![("start_ns", SECOND.into())],
        )]);
        assert_empty(&runtime);
        packet(&mut runtime, SECOND - 1, &[100.0]);
        assert_empty(&runtime);
        packet(&mut runtime, SECOND, &[10.0, 8.0]);
        packet(&mut runtime, SECOND + 1, &[]);
        tick(&mut runtime, 2 * SECOND);
        packet(&mut runtime, 2 * SECOND + 1, &[12.0]);
        for (id, expected) in [
            ("stats.min", 8.0),
            ("stats.max", 12.0),
            ("stats.mean", 10.0),
            ("stats.count", 2.0),
            ("stats.first", 8.0),
            ("stats.last", 12.0),
            ("stats.sum", 20.0),
            ("stats.delta", -88.0),
        ] {
            assert!(
                runtime.is_valid(&SignalId::from(id)),
                "{id} should be valid"
            );
            assert_signal_number_close(&runtime, id, expected);
        }
    }

    #[test]
    fn delta_counts_a_running_total_from_the_window_start() {
        let start = 5 * SECOND;
        let mut runtime = graph(vec![
            stats("all", COUNTER, vec![("sample_signal", Value::Null)]),
            stats("window", COUNTER, vec![("start_ns", start.into())]),
        ]);
        packet(&mut runtime, start - 2, &[1.0]);
        packet(&mut runtime, start - 1, &[1.0]);
        assert_signal_number_close(&runtime, "all.delta", 2.0);
        assert_signal_number_close(&runtime, "window.delta", 0.0);
        packet(&mut runtime, start, &[1.0]);
        tick(&mut runtime, 6 * SECOND);
        packet(&mut runtime, 6 * SECOND + 1, &[1.0]);
        assert_signal_number_close(&runtime, "all.delta", 4.0);
        assert_signal_number_close(&runtime, "window.delta", 2.0);
    }

    #[test]
    fn sample_signal_samples_once_per_tick_and_never_on_packets() {
        let mut runtime = graph(vec![
            stats("stats", COUNTER, vec![("sample_signal", "clock".into())]),
            stats(
                "window",
                COUNTER,
                vec![
                    ("sample_signal", "clock".into()),
                    ("start_ns", (2 * SECOND).into()),
                ],
            ),
        ]);
        packet(&mut runtime, SECOND / 2, &[1.0]);
        assert_empty(&runtime);
        tick(&mut runtime, SECOND); // counter 1
        packet(&mut runtime, SECOND + 1, &[1.0]);
        packet(&mut runtime, SECOND + 2, &[1.0]);
        tick(&mut runtime, 2 * SECOND); // counter 3
        tick(&mut runtime, 3 * SECOND); // counter 3
        assert_signal_number_close(&runtime, "stats.count", 3.0);
        assert_signal_number_close(&runtime, "stats.mean", 7.0 / 3.0);
        assert_signal_number_close(&runtime, "window.first", 3.0);
    }

    #[test]
    fn a_sustained_trigger_samples_only_its_rising_edge_and_cleanup_rearms_it() {
        let mut runtime = graph(vec![stats(
            "stats",
            PRICE,
            vec![("sample_signal", "packet.count".into())],
        )]);
        packet(&mut runtime, 1, &[10.0, 8.0]);
        packet(&mut runtime, 2, &[4.0, 3.0]);
        assert_signal_number_close(&runtime, "stats.count", 2.0);
        assert_signal_number_close(&runtime, "stats.sum", 14.0);
    }

    #[test]
    fn overflow_invalidates_only_the_affected_statistics() {
        let mut runtime = graph(vec![stats("stats", PRICE, vec![])]);
        packet(&mut runtime, 1, &[f64::MAX]);
        packet(&mut runtime, 2, &[f64::MAX]);
        for id in ["stats.sum", "stats.mean"] {
            assert!(!runtime.is_valid(&SignalId::from(id)));
        }
        for id in [
            "stats.count",
            "stats.delta",
            "stats.first",
            "stats.last",
            "stats.min",
            "stats.max",
        ] {
            assert!(
                runtime.is_valid(&SignalId::from(id)),
                "{id} should stay valid"
            );
        }
        assert_signal_number_close(&runtime, "stats.count", 2.0);
        assert_signal_number_close(&runtime, "stats.delta", f64::MAX);
    }
}
