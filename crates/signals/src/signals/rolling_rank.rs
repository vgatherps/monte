//! Exact order statistics over the last N clocked observations.
mod tree;

use self::tree::Tree;
use crate::prelude::*;
use std::collections::VecDeque;

// In release SignalGraph replays, shifting the vector cost more than tree
// traversal by 8,192 samples, even with mostly distinct inputs and all six
// outputs. Choose once per shared history, independent of output order.
const TREE_THRESHOLD: usize = 8_192;

enum Index {
    Sorted(Vec<f64>),
    Tree(Tree),
}

impl Index {
    fn select(&self, position: usize) -> f64 {
        match self {
            Self::Sorted(values) => values[position],
            Self::Tree(tree) => tree.select(position),
        }
    }

    fn bounds(&self, x: f64) -> (usize, usize) {
        match self {
            Self::Sorted(values) => (
                values.partition_point(|&v| v < x),
                values.partition_point(|&v| v <= x) - 1,
            ),
            Self::Tree(tree) => tree.bounds(x),
        }
    }
}

struct Window {
    size: usize,
    samples: VecDeque<f64>,
    index: Index,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            size: 0,
            samples: VecDeque::new(),
            index: Index::Sorted(Vec::new()),
        }
    }
}

impl Value for Window {
    const NAME: &'static str = "WindowSamples";
    fn validate(&self) -> bool {
        self.samples.len() >= 2
    }
}

impl Window {
    fn sample(&mut self, input: Option<f64>, size: usize) {
        if self.size == 0 {
            self.size = size;
            if size >= TREE_THRESHOLD {
                self.index = Index::Tree(Tree::new());
            }
        }
        self.update(input);
    }

    fn update(&mut self, input: Option<f64>) {
        let Some(x) = input else {
            self.samples.clear();
            match &mut self.index {
                Index::Sorted(values) => values.clear(),
                Index::Tree(tree) => tree.clear(),
            }
            return;
        };
        // Evict before insertion so a full window never needs an extra slot.
        let oldest = if self.samples.len() == self.size {
            self.samples.pop_front()
        } else {
            None
        };
        self.samples.push_back(x);
        match &mut self.index {
            Index::Sorted(values) => {
                if let Some(old) = oldest {
                    values.remove(values.partition_point(|&v| v < old));
                }
                values.insert(values.partition_point(|&v| v < x), x);
            }
            Index::Tree(tree) => {
                if let Some(old) = oldest {
                    tree.remove(old);
                }
                tree.insert(x);
            }
        }
    }

    fn latest(&self) -> f64 {
        *self.samples.back().unwrap()
    }

    fn rank(&self) -> f64 {
        let (first, last) = self.index.bounds(self.latest());
        (first + last) as f64 / (2.0 * (self.samples.len() - 1) as f64)
    }

    fn quartile(&self, quarter: usize) -> f64 {
        let position = (self.samples.len() - 1) as f64 * (quarter as f64 * 0.25);
        let a = self.index.select(position.floor() as usize);
        if position.fract() == 0.0 {
            return a;
        }
        let b = self.index.select(position.ceil() as usize);
        let t = position.fract();
        if a.is_sign_negative() == b.is_sign_negative() {
            a + t * (b - a)
        } else {
            (1.0 - t) * a + t * b
        }
    }
}

#[derive(Params)]
pub(crate) struct RollingWindowSignal {
    #[param(min = 2)]
    window: usize,
}

#[derive(Io)]
pub(crate) struct WindowIo<'a> {
    input: Input<'a, f64>,
    clock: Input<'a, f64>,
    samples: Output<'a, Window>,
}

/// Last N clocked observations, valid from the second sample.
#[signal(name = "RollingWindow", params = Self)]
impl RollingWindowSignal {
    #[on(change, while_active(clock))]
    fn sample(&mut self, io: WindowIo<'_>) {
        if !io.clock.active() {
            return;
        }
        io.samples.update(|window| {
            window.sample(io.input.get(), self.window);
            true
        });
    }
}

#[derive(Io)]
pub(crate) struct StatisticIo<'a> {
    window: Input<'a, Window>,
    value: Output<'a, f64>,
}

macro_rules! statistic {
    ($node:ident, $name:literal, $value:expr) => {
        #[derive(Params)]
        pub(crate) struct $node {
            #[param(min = 2)]
            min_periods: Option<usize>,
        }

        /// Wait for min_periods samples, or a full window if min_periods is omitted or exceeds its size.
        #[signal(name = $name, params = Self)]
        impl $node {
            #[on(change, ignore_cleanup)]
            fn read(&mut self, io: StatisticIo<'_>) {
                let ready = io
                    .window
                    .get()
                    .filter(|w| w.samples.len() >= self.min_periods.unwrap_or(w.size).min(w.size));
                io.value.write_or_invalidate(ready.map($value));
            }
        }
    };
}

statistic!(WindowRankSignal, "WindowRank", Window::rank);
statistic!(WindowQ25Signal, "WindowQ25", |w| w.quartile(1));
statistic!(WindowMedianSignal, "WindowMedian", |w| w.quartile(2));
statistic!(WindowQ75Signal, "WindowQ75", |w| w.quartile(3));
statistic!(WindowLatestSignal, "WindowLatest", Window::latest);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{apply_book, assert_signal_number_close, signal_config},
    };
    use monte_core::SignalId;
    use proptest::strategy::Strategy;
    use serde_json::json;

    fn readers(window: &str, outputs: &[&str], min_periods: Option<usize>) -> Vec<SignalConfig> {
        let id = |output| format!("{window}_{output}");
        let mut configs = Vec::new();
        let scaled = outputs.contains(&"scaled");
        let width = scaled || outputs.contains(&"iqr");
        for (name, kind) in [
            ("rank", "WindowRank"),
            ("q25", "WindowQ25"),
            ("median", "WindowMedian"),
            ("q75", "WindowQ75"),
            ("latest", "WindowLatest"),
        ] {
            if outputs.contains(&name)
                || width && matches!(name, "q25" | "q75")
                || scaled && matches!(name, "median" | "latest")
            {
                let mut params = vec![("window", json!(window))];
                if let Some(min) = min_periods {
                    params.push(("min_periods", json!(min)));
                }
                configs.push(signal_config(&id(name), kind, params));
            }
        }
        if width {
            configs.push(signal_config(
                &id("iqr"),
                "Expression",
                vec![
                    ("signals", json!([id("q75"), id("q25")])),
                    ("expression", json!("s0 - s1")),
                ],
            ));
        }
        if scaled {
            configs.push(signal_config(
                &id("scaled"),
                "Expression",
                vec![
                    ("signals", json!([id("latest"), id("median"), id("iqr")])),
                    ("expression", json!("(s0 - s1) / s2")),
                ],
            ));
        }
        configs
    }

    fn clocked(size: usize, min_periods: usize) -> SignalGraph {
        let mut window = config("w", size);
        window.params.insert("clock".into(), json!("tick"));
        window.params.insert("input".into(), json!("x"));
        let mut configs = vec![
            signal_config("tick", "TimeClock", vec![("interval_seconds", json!(1))]),
            signal_config(
                "x",
                "ExternalScalar",
                vec![("instrument", json!("EXT.MODEL")), ("key", json!("x"))],
            ),
            window,
        ];
        configs.extend(readers("w", &["rank", "scaled"], Some(min_periods)));
        configs.push(signal_config(
            "full",
            "WindowRank",
            vec![("window", json!("w"))],
        ));
        SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap()
    }

    fn tick(graph: &mut SignalGraph, x: Option<f64>) {
        use monte_feed::{Feed, FeedScalarUpdate, ScalarUpdate};
        let mut feed = Feed::new("EXT.MODEL");
        graph.apply_feed_subscriptions(&mut feed);
        let timestamp = graph.now_ns() + 1_000_000_000;
        let update = ScalarUpdate {
            timestamp,
            instrument: feed.instrument().clone(),
            key: "x".into(),
            value: x,
        };
        feed.apply_scalar_update(&update);
        graph.on_scalar_update(&FeedScalarUpdate::new(&feed, update));
        graph.on_time_clock(timestamp, &[1_000_000_000]);
        graph.on_after_packet();
    }

    #[test]
    fn flat_window_ties_eviction_and_reset() {
        let mut graph = clocked(4, 4);
        for _ in 0..4 {
            tick(&mut graph, Some(2.));
        }
        assert_signal_number_close(&graph, "w_rank", 0.5);
        assert_signal_number_close(&graph, "w_iqr", 0.);
        assert!(!graph.is_valid(&"w_scaled".into()));
        tick(&mut graph, Some(6.));
        assert_signal_number_close(&graph, "w_q75", 3.);
        assert_signal_number_close(&graph, "w_scaled", 4.);
        tick(&mut graph, Some(2.));
        assert_signal_number_close(&graph, "w_rank", 1. / 3.);
        tick(&mut graph, None);
        for x in 1..=3 {
            tick(&mut graph, Some(x as f64));
            assert!(!graph.is_valid(&"w_rank".into()));
        }
        tick(&mut graph, Some(4.));
        assert_signal_number_close(&graph, "w_median", 2.5);
    }

    #[test]
    fn minimum_above_capacity_waits_for_a_full_window() {
        let mut graph = clocked(3, 4);
        tick(&mut graph, Some(1.));
        tick(&mut graph, Some(3.));
        assert!(!graph.is_valid(&"w_rank".into()));
        tick(&mut graph, Some(2.));
        assert_signal_number_close(&graph, "w_rank", 0.5);
        assert_signal_number_close(&graph, "w_median", 2.);
    }

    #[test]
    fn partial_windows_use_current_count_and_restart_after_reset() {
        for size in [5, TREE_THRESHOLD] {
            let mut graph = clocked(size, 2);
            for _ in 0..2 {
                tick(&mut graph, Some(10.));
                assert!(!graph.is_valid(&"w_rank".into()));
                tick(&mut graph, Some(10.));
                assert_signal_number_close(&graph, "w_rank", 0.5);
                assert!(!graph.is_valid(&"full".into()));
                assert!(!graph.is_valid(&"w_scaled".into()));
                tick(&mut graph, Some(14.));
                assert_signal_number_close(&graph, "w_rank", 1.);
                assert_signal_number_close(&graph, "w_scaled", 2.);
                tick(&mut graph, None);
            }
        }
    }

    #[test]
    fn overflowing_width_invalidates_only_width_and_scaled() {
        let mut graph = clocked(4, 4);
        for x in [-f64::MAX, -f64::MAX, f64::MAX, f64::MAX] {
            tick(&mut graph, Some(x));
        }
        assert_signal_number_close(&graph, "w_median", 0.);
        assert_signal_number_close(&graph, "w_rank", 5. / 6.);
        assert!(!graph.is_valid(&"w_iqr".into()));
        assert!(!graph.is_valid(&"w_scaled".into()));
    }

    fn config(id: &str, window: usize) -> SignalConfig {
        signal_config(
            id,
            "RollingWindow",
            vec![
                ("input", json!("Midpoint:a")),
                ("clock", json!("Constant:clock")),
                ("window", json!(window)),
            ],
        )
    }

    #[test]
    fn rejects_invalid_parameters_and_separates_windows() {
        let registry = SignalRegistry::with_builtins();
        assert!(
            registry
                .build(&config("rank", 1), &mut Default::default())
                .is_err()
        );
        for invalid in [json!(1), json!(2.5), json!(true)] {
            let cfg = signal_config(
                "rank",
                "WindowRank",
                vec![("window", json!("w")), ("min_periods", invalid)],
            );
            assert!(registry.build(&cfg, &mut Default::default()).is_err());
        }
        let mut graph = graph([config("short", 2), config("long", 5)], 1.0, &["median"]);
        for price in [10., 11., 12.] {
            apply_book(&mut graph, "EX.A", price - 1., price + 1.);
        }
        assert_signal_number_close(&graph, "short_median", 11.5);
        assert!(graph.is_valid(&"long".into()));
        assert!(!graph.is_valid(&"long_median".into()));
    }

    fn graph<const N: usize>(
        nodes: [SignalConfig; N],
        clock: f64,
        outputs: &[&str],
    ) -> SignalGraph {
        let mut configs = vec![
            signal_config(
                "Midpoint:a",
                "Midpoint",
                vec![("instrument", json!("EX.A"))],
            ),
            signal_config("Constant:clock", "Constant", vec![("value", json!(clock))]),
        ];
        for node in nodes {
            configs.extend(readers(node.id.as_ref().unwrap().as_str(), outputs, None));
            configs.push(node);
        }
        SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap()
    }

    #[test]
    fn spike_and_eviction_match_with_shared_or_standalone_outputs() {
        let names = ["rank", "q25", "median", "q75", "iqr", "scaled"];
        let mut shared = graph([config("stats", 5)], 1.0, &names);
        let mut alone = names.map(|name| graph([config("stats", 5)], 1.0, &[name]));
        let mut inactive = graph([config("stats", 5)], 0.0, &names);
        for (i, x) in [10., 11., 12., 13., 1000., 11.].into_iter().enumerate() {
            apply_book(&mut shared, "EX.A", x - 1., x + 1.);
            apply_book(&mut inactive, "EX.A", x - 1., x + 1.);
            for (j, name) in names.iter().enumerate() {
                let id = SignalId::from(format!("stats_{name}"));
                apply_book(&mut alone[j], "EX.A", x - 1., x + 1.);
                assert!(!inactive.is_valid(&id));
                assert_eq!(shared.is_valid(&id), i >= 4);
                assert_eq!(shared.is_valid(&id), alone[j].is_valid(&id));
                assert_eq!(shared.signal_value(&id), alone[j].signal_value(&id));
                if i == 4 {
                    assert_signal_number_close(
                        &shared,
                        &format!("stats_{name}"),
                        [1., 11., 12., 13., 2., 494.][j],
                    );
                }
            }
        }
        assert_signal_number_close(&shared, "stats_rank", 0.125);
        assert_signal_number_close(&shared, "stats_scaled", -0.5);
    }

    #[test]
    fn validity_only_clock_tick_samples_once_and_cleanup_holds() {
        use monte_core::Side;
        use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};

        let mut configs = crate::test_support::validity_clock_inputs();
        let mut median = config("stats", 2);
        median.params.insert("clock".into(), json!("Cond:clock"));
        configs.push(median);
        configs.extend(readers("stats", &["median"], None));
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let mut feed = Feed::new("EX.A");
        graph.apply_feed_subscriptions(&mut feed);
        for (timestamp, price) in [(1, 11.0), (2, 15.0)] {
            apply_book(&mut graph, "EX.B", price - 1.0, price + 1.0);
            graph.on_after_packet();
            assert!(!graph.is_valid(&SignalId::from("stats_median")));
            graph.on_trade_update(&FeedTradeUpdate::new(
                &feed,
                TradeUpdate::new(timestamp, Side::Buy, 100.0, 1.0),
            ));
            graph.on_after_packet();
        }
        assert_signal_number_close(&graph, "stats_median", 13.0);
    }

    fn compare_backends(size: usize, inputs: impl IntoIterator<Item = Option<f64>>) {
        let mut sorted = Window {
            size,
            ..Window::default()
        };
        let mut tree = Window {
            size,
            index: Index::Tree(Tree::new()),
            ..Window::default()
        };
        for input in inputs {
            sorted.update(input);
            tree.update(input);
            assert_eq!(sorted.samples.len(), tree.samples.len());
            if sorted.samples.len() >= 2 {
                assert_eq!(tree.rank(), sorted.rank());
                assert_eq!(tree.latest(), sorted.latest());
                for q in 1..=3 {
                    assert_eq!(tree.quartile(q), sorted.quartile(q));
                }
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(64))]
        #[test]
        fn indexes_agree_across_ties_evictions_and_recovery(
            size in 2usize..100,
            values in proptest::collection::vec(proptest::prop_oneof![
                4 => (-10i32..=10).prop_map(f64::from),
                2 => proptest::num::f64::NORMAL,
            ], 250..600),
        ) {
            let inputs = values.iter().copied().map(Some);
            compare_backends(size, inputs.clone().chain([None]).chain(inputs.rev()));
        }
    }

    #[test]
    fn large_window_switches_backend_and_handles_ordered_streams() {
        let mut small = Window::default();
        small.sample(Some(1.), TREE_THRESHOLD - 1);
        assert!(matches!(small.index, Index::Sorted(_)));
        let mut large = Window::default();
        large.sample(Some(1.), TREE_THRESHOLD);
        assert!(matches!(large.index, Index::Tree(_)));
        let n = TREE_THRESHOLD;
        let increasing = (0..n + 100).map(|i| Some(i as f64));
        compare_backends(
            n,
            increasing
                .clone()
                .chain(increasing.rev())
                .chain(std::iter::repeat_n(Some(0.0), n)),
        );
    }
}
