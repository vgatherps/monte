//! Exact order statistics over the last N clocked observations.
mod tree;

use crate::prelude::*;
use self::tree::Tree;
use std::collections::VecDeque;

#[derive(Clone, Copy)]
enum Statistic {
    Rank,
    Q25,
    Median,
    Q75,
    Iqr,
    Scaled,
}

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
    quartiles: [Option<f64>; 3],
}

impl Window {
    fn new(size: usize) -> Self {
        let index = if size >= TREE_THRESHOLD {
            Index::Tree(Tree::new())
        } else {
            Index::Sorted(Vec::new())
        };
        Self {
            size,
            samples: VecDeque::new(),
            index,
            quartiles: [None; 3],
        }
    }

    fn sample(&mut self, input: Option<f64>) {
        self.quartiles = [None; 3];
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

    // Sibling outputs can request the same quartile several times per sample.
    fn quartile(&mut self, quarter: usize) -> f64 {
        *self.quartiles[quarter - 1].get_or_insert_with(|| {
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
        })
    }

    fn iqr(&mut self) -> f64 {
        self.quartile(3) - self.quartile(1)
    }

    fn value(&mut self, output: Statistic, min_periods: usize) -> Option<f64> {
        if self.samples.len() < min_periods {
            return None;
        }
        let x = *self.samples.back()?;
        let value = match output {
            Statistic::Rank => {
                let (first, last) = self.index.bounds(x);
                (first + last) as f64 / (2.0 * (self.samples.len() - 1) as f64)
            }
            Statistic::Q25 => self.quartile(1),
            Statistic::Median => self.quartile(2),
            Statistic::Q75 => self.quartile(3),
            Statistic::Iqr => self.iqr(),
            Statistic::Scaled => {
                let width = self.iqr();
                if !width.is_finite() || width <= 0.0 {
                    return None;
                }
                (x - self.quartile(2)) / width
            }
        };
        value.is_finite().then_some(value)
    }
}

#[derive(Params)]
struct RankParams {
    #[param(min = 2)]
    window: usize,
    min_periods: Option<usize>,
}

pub(crate) struct RollingRankSignal { window: Window, min_periods: usize }

#[derive(Io)]
pub(crate) struct RankIo<'a> {
    input: Input<'a, f64>,
    clock: Input<'a, f64>,
    rank: Output<'a, f64>,
    q25: Output<'a, f64>,
    median: Output<'a, f64>,
    q75: Output<'a, f64>,
    iqr: Output<'a, f64>,
    scaled: Output<'a, f64>,
}

/// Exact rank, quartiles, interquartile range and scaled distance on a clock.
#[signal(name = "RollingRankStats")]
impl RollingRankSignal {
    #[init]
    fn init(params: RankParams, config: &SignalConfig) -> Result<Self, BuildError> {
        let min_periods = params.min_periods.unwrap_or(params.window);
        if !(2..=params.window).contains(&min_periods) {
            return Err(BuildError::invalid(config, "min_periods", "must be between 2 and window inclusive"));
        }
        Ok(Self { window: Window::new(params.window), min_periods })
    }

    #[on(change, while_active(clock))]
    fn sample(&mut self, io: RankIo<'_>) {
        if !io.clock.active() { return; }
        self.window.sample(io.input.get());
        io.rank.set_or_invalidate(self.window.value(Statistic::Rank, self.min_periods));
        io.q25.set_or_invalidate(self.window.value(Statistic::Q25, self.min_periods));
        io.median.set_or_invalidate(self.window.value(Statistic::Median, self.min_periods));
        io.q75.set_or_invalidate(self.window.value(Statistic::Q75, self.min_periods));
        io.iqr.set_or_invalidate(self.window.value(Statistic::Iqr, self.min_periods));
        io.scaled.set_or_invalidate(self.window.value(Statistic::Scaled, self.min_periods));
    }
}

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

    #[test]
    fn flat_window_ties_eviction_and_reset() {
        let mut window = Window::new(4);
        for _ in 0..4 {
            window.sample(Some(2.0));
        }
        assert_eq!(window.value(Statistic::Rank, 4), Some(0.5));
        assert_eq!(window.value(Statistic::Iqr, 4), Some(0.0));
        assert_eq!(window.value(Statistic::Scaled, 4), None);
        window.sample(Some(6.0));
        assert_eq!(window.value(Statistic::Q75, 4), Some(3.0));
        assert_eq!(window.value(Statistic::Scaled, 4), Some(4.0));
        window.sample(Some(2.0));
        assert_eq!(window.value(Statistic::Rank, 4), Some(1.0 / 3.0));
        window.sample(None);
        for x in 1..=3 {
            window.sample(Some(x as f64));
            assert_eq!(window.value(Statistic::Rank, 4), None);
        }
        window.sample(Some(4.0));
        assert_eq!(window.value(Statistic::Median, 4), Some(2.5));
    }

    #[test]
    fn partial_windows_use_current_count_and_restart_after_reset() {
        for size in [5, TREE_THRESHOLD] {
            let mut window = Window::new(size);
            for _ in 0..2 {
                window.sample(Some(10.0));
                assert_eq!(window.value(Statistic::Rank, 2), None);
                window.sample(Some(10.0));
                assert_eq!(window.value(Statistic::Rank, 2), Some(0.5));
                assert_eq!(window.value(Statistic::Scaled, 2), None);
                window.sample(Some(14.0));
                assert_eq!(window.value(Statistic::Rank, 3), Some(1.0));
                assert_eq!(window.value(Statistic::Scaled, 3), Some(2.0));
                assert_eq!(window.value(Statistic::Rank, size), None);
                window.sample(None);
            }
        }
    }

    fn config(id: &str, window: usize) -> SignalConfig {
        signal_config(id, "RollingRankStats", vec![
            ("input", json!("Midpoint:a")), ("clock", json!("Constant:clock")), ("window", json!(window)),
        ])
    }

    #[test]
    fn rejects_invalid_parameters_and_separates_windows() {
        let registry = SignalRegistry::with_builtins();
        assert!(registry.build(&config("rank", 1), &mut Default::default()).is_err());
        for invalid in [json!(1), json!(6), json!(2.5), json!(true)] {
            let mut cfg = config("rank", 5);
            cfg.params.insert("min_periods".into(), invalid);
            assert!(registry.build(&cfg, &mut Default::default()).is_err());
        }
        let mut early = config("early", 5);
        early.params.insert("min_periods".into(), json!(2));
        let mut graph = graph([early, config("short", 2), config("long", 5)], 1.0);
        for price in [10., 11., 12.] { apply_book(&mut graph, "EX.A", price - 1., price + 1.); }
        assert_signal_number_close(&graph, "short.median", 11.5);
        assert_signal_number_close(&graph, "early.median", 11.);
        assert!(!graph.is_valid(&"long.median".into()));
    }

    fn graph<const N: usize>(nodes: [SignalConfig; N], clock: f64) -> SignalGraph {
        let mut configs = vec![
            signal_config(
                "Midpoint:a",
                "Midpoint",
                vec![("instrument", json!("EX.A"))],
            ),
            signal_config("Constant:clock", "Constant", vec![("value", json!(clock))]),
        ];
        configs.extend(nodes);
        SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap()
    }

    #[test]
    fn spike_and_eviction_match_with_shared_or_standalone_outputs() {
        let names = ["rank", "q25", "median", "q75", "iqr", "scaled"];
        let mut shared = graph([config("stats", 5)], 1.0);
        let mut alone = names.map(|name| {
            let mut g = graph([config("stats", 5)], 1.0);
            let id = SignalId::from(format!("stats.{name}"));
            let mut filter = Some(g.notification_filter([&id].into_iter()));
            g.swap_notification_filter(&mut filter);
            g
        });
        let mut inactive = graph([config("stats", 5)], 0.0);
        for (i, x) in [10., 11., 12., 13., 1000., 11.].into_iter().enumerate() {
            apply_book(&mut shared, "EX.A", x - 1., x + 1.);
            apply_book(&mut inactive, "EX.A", x - 1., x + 1.);
            for (j, name) in names.iter().enumerate() {
                let id = SignalId::from(format!("stats.{name}"));
                apply_book(&mut alone[j], "EX.A", x - 1., x + 1.);
                assert!(!inactive.is_valid(&id));
                assert_eq!(shared.is_valid(&id), i >= 4);
                assert_eq!(shared.is_valid(&id), alone[j].is_valid(&id));
                assert_eq!(shared.signal_value(&id), alone[j].signal_value(&id));
                if i == 4 {
                    assert_signal_number_close(
                        &shared,
                        &format!("stats.{name}"),
                        [1., 11., 12., 13., 2., 494.][j],
                    );
                }
            }
        }
        assert_signal_number_close(&shared, "stats.rank", 0.125);
        assert_signal_number_close(&shared, "stats.scaled", -0.5);
    }

    #[test]
    fn validity_only_clock_tick_samples_once_and_cleanup_holds() {
        use monte_core::Side;
        use monte_feed::{Feed, FeedTradeUpdate, TradeUpdate};

        let mut configs = crate::test_support::validity_clock_inputs();
        let mut median = config("stats", 2);
        median.params.insert("clock".into(), json!("Cond:clock"));
        configs.push(median);
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let mut feed = Feed::new("EX.A");
        graph.apply_feed_subscriptions(&mut feed);
        for (timestamp, price) in [(1, 11.0), (2, 15.0)] {
            apply_book(&mut graph, "EX.B", price - 1.0, price + 1.0);
            graph.on_after_packet();
            assert!(!graph.is_valid(&SignalId::from("stats.median")));
            graph.on_trade_update(&FeedTradeUpdate::new(
                &feed,
                TradeUpdate::new(timestamp, Side::Buy, 100.0, 1.0),
            ));
            graph.on_after_packet();
        }
        assert_signal_number_close(&graph, "stats.median", 13.0);
    }

    fn compare_backends(size: usize, inputs: impl IntoIterator<Item = Option<f64>>) {
        let mut sorted = Window::new(size);
        sorted.index = Index::Sorted(Vec::new());
        let mut tree = Window::new(size);
        tree.index = Index::Tree(Tree::new());
        for input in inputs {
            sorted.sample(input);
            tree.sample(input);
            for output in [
                Statistic::Scaled,
                Statistic::Iqr,
                Statistic::Rank,
                Statistic::Median,
                Statistic::Q25,
                Statistic::Q75,
            ] {
                assert_eq!(tree.value(output, 2), sorted.value(output, 2));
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
        assert!(matches!(
            Window::new(TREE_THRESHOLD - 1).index,
            Index::Sorted(_)
        ));
        assert!(matches!(Window::new(TREE_THRESHOLD).index, Index::Tree(_)));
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
