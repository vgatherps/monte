//! Run pure formulas once per packet when every reader accepts packet-final values.
use super::{SignalGraph, SignalId, SignalNotification};
use crate::{data::bit, nodes::Route};

pub(super) struct PacketPlan {
    pub batching: bool,
    pub masks: Vec<u64>,
}

impl SignalGraph {
    /// Only for a private strategy graph with no raw notification observers.
    /// Supply all Actor valuations and all signals requiring eager delivery.
    /// Unlisted leaves and their inputs remain eager.
    pub fn configure_packet_valuations<'a>(
        &mut self,
        valuations: impl Iterator<Item = &'a SignalId>,
        eager_ids: impl Iterator<Item = &'a SignalId>,
    ) {
        assert!(
            self.engine
                .packet_plan
                .as_ref()
                .is_none_or(|plan| !plan.batching)
        );
        self.engine.packet_plan = None;
        let mut selected = vec![false; self.producers.len()];
        let mut eager = vec![false; self.engine.order.len()];
        for slot in valuations.filter_map(|id| self.signal_index(id)) {
            selected[slot] = true;
        }
        for slot in eager_ids.filter_map(|id| self.signal_index(id)) {
            eager[self.producers[slot]] = true;
        }
        for &input in self.dependencies.iter().flatten() {
            selected[input] = true;
        }
        for (&node, selected) in self.producers.iter().zip(selected) {
            eager[node] |= !selected;
        }
        // A reader that needs every update keeps all its inputs eager.
        let mut masks = vec![0; self.engine.pending.len()];
        for (node, inputs) in self.dependencies.iter().enumerate().rev() {
            if self.pure[node] && !eager[node] {
                let callback = self.subscriptions[node].bit(Route::Change).unwrap();
                masks[callback / 64] |= bit(callback);
            } else {
                for &input in inputs {
                    eager[self.producers[input]] = true;
                }
            }
        }
        if masks.iter().any(|&word| word != 0) {
            self.engine.packet_plan = Some(PacketPlan {
                batching: false,
                masks,
            });
        }
    }

    pub fn begin_packet_valuations(&mut self) {
        if let Some(plan) = &mut self.engine.packet_plan {
            plan.batching = true;
        }
    }

    pub fn finish_packet_valuations(&mut self, out: &mut Vec<SignalNotification>) {
        let Some(plan) = &mut self.engine.packet_plan else {
            return;
        };
        if !std::mem::take(&mut plan.batching) {
            return;
        }
        self.engine.run(crate::nodes::Event::None, 0, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{apply_book, apply_book_from_levels, signal_config};
    use crate::{SignalRegistry, SignalValue};
    use serde_json::json;

    fn graph(extra: Option<monte_config::SignalConfig>) -> SignalGraph {
        let mut configs = vec![
            signal_config(
                "Midpoint:a",
                "Midpoint",
                vec![("instrument", json!("EX.A"))],
            ),
            signal_config(
                "Midpoint:b",
                "Midpoint",
                vec![("instrument", json!("EX.B"))],
            ),
            signal_config(
                "LinearCombination:sum",
                "LinearCombination",
                vec![
                    ("signals", json!(["Midpoint:a", "Midpoint:b"])),
                    ("weights", json!([1, 1])),
                ],
            ),
            signal_config(
                "Expression:fair",
                "Expression",
                vec![
                    ("signals", json!(["LinearCombination:sum", "Midpoint:b"])),
                    ("expression", json!("s1 / (s0 - 30)")),
                ],
            ),
        ];
        configs.extend(extra);
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        apply_book(&mut graph, "EX.A", 10., 12.);
        apply_book(&mut graph, "EX.B", 20., 22.);
        graph
    }

    fn enable(graph: &mut SignalGraph) {
        graph.configure_packet_valuations(
            [&SignalId::from("Expression:fair")].into_iter(),
            std::iter::empty(),
        );
    }

    #[test]
    fn a_long_formula_chain_runs_once_at_the_packet_end() {
        let mut configs = vec![
            signal_config(
                "count",
                "MarketDataCounter",
                vec![("instrument", json!("EX.A")), ("mode", json!("updates"))],
            ),
            signal_config("mid", "Midpoint", vec![("instrument", json!("EX.A"))]),
        ];
        let mut input = String::from("mid");
        for i in 0..70 {
            let next = format!("increment:{i}");
            configs.push(signal_config(
                &next,
                "Expression",
                vec![("signals", json!([input])), ("expression", json!("s0 + 1"))],
            ));
            input = next;
        }
        configs.push(signal_config(
            "fair",
            "LinearCombination",
            vec![("signals", json!([input])), ("weights", json!([2.]))],
        ));
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let fair = SignalId::from("fair");
        graph.configure_packet_valuations([&fair].into_iter(), std::iter::empty());
        graph.begin_packet_valuations();
        let mut out = apply_book(&mut graph, "EX.A", 10., 12.);
        out.extend(apply_book(&mut graph, "EX.A", 12., 14.));
        assert_eq!(graph.signal_value(&input.as_str().into()), None);
        assert!(!graph.is_valid(&fair));
        graph.finish_packet_valuations(&mut out);
        assert_eq!(
            graph.signal_value(&input.as_str().into()),
            Some(83.0.into())
        );
        assert_eq!(graph.signal_value(&fair), Some(166.0.into()));
        assert_eq!(out.iter().filter(|n| n.id == fair).count(), 1);
    }

    #[test]
    fn batches_a_chain_and_skips_a_round_trip() {
        let mut g = graph(None);
        enable(&mut g);
        g.begin_packet_valuations();
        let mut out = apply_book(&mut g, "EX.A", 12., 14.);
        out.extend(apply_book(&mut g, "EX.B", 21., 23.));
        assert_eq!(out.len(), 2);
        g.finish_packet_valuations(&mut out);
        assert_eq!(out.len(), 4);
        assert_eq!(out[2].id, SignalId::from("LinearCombination:sum"));
        assert_eq!(out[3].id, SignalId::from("Expression:fair"));
        assert_eq!(g.signal_value(&out[3].id), Some(SignalValue::Number(4.4)));

        g.begin_packet_valuations();
        let mut out = apply_book(&mut g, "EX.A", 8., 10.);
        out.extend(apply_book(&mut g, "EX.A", 12., 14.));
        g.finish_packet_valuations(&mut out);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn a_spread_returning_to_zero_skips_the_packet_round_trip() {
        let configs = [
            signal_config("a", "Midpoint", vec![("instrument", json!("EX.A"))]),
            signal_config("b", "Midpoint", vec![("instrument", json!("EX.B"))]),
            signal_config(
                "spread",
                "LinearCombination",
                vec![("signals", json!(["a", "b"])), ("weights", json!([1, -1]))],
            ),
        ];
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        for feed in ["EX.A", "EX.B"] {
            apply_book(&mut graph, feed, 10., 12.);
        }
        let spread = SignalId::from("spread");
        graph.configure_packet_valuations([&spread].into_iter(), std::iter::empty());
        graph.begin_packet_valuations();
        let mut notes = Vec::new();
        for feed in ["EX.A", "EX.B"] {
            notes.extend(apply_book(&mut graph, feed, 11., 13.));
        }
        graph.finish_packet_valuations(&mut notes);
        assert_eq!(graph.signal_value(&spread), Some(0.0.into()));
        assert!(notes.iter().all(|note| note.id != spread));
    }

    #[test]
    fn closing_values_and_notifications_match_on_arithmetic_invalidation() {
        let mut eager = graph(None);
        let mut batched = graph(None);
        enable(&mut batched);
        for mids in [
            [Some(14.), Some(9.)], // division by zero only at the leaf
            [Some(17.), None],     // the sum also turns invalid
            [Some(15.), None],     // recovers and becomes invalid within the packet
            [None, Some(15.)],
            [Some(9.), Some(15.)],
        ] {
            batched.begin_packet_valuations();
            let fair = SignalId::from("Expression:fair");
            let before = eager.signal_value(&fair);
            let mut actual = Vec::new();
            for mid in mids {
                let send = |g: &mut SignalGraph| match mid {
                    Some(x) => apply_book(g, "EX.A", x - 1., x + 1.),
                    None => apply_book_from_levels(g, "EX.A", vec![], vec![]),
                };
                send(&mut eager);
                actual.extend(send(&mut batched));
            }
            batched.finish_packet_valuations(&mut actual);
            for id in eager.topological_order() {
                assert_eq!(eager.signal_value(id), batched.signal_value(id));
            }
            let changed = before != eager.signal_value(&fair);
            assert_eq!(
                actual.iter().filter(|n| n.id == fair).count(),
                usize::from(changed)
            );
        }
    }

    #[test]
    fn alternate_sources_and_invalid_inputs_match_eager_across_packets() {
        let mut eager = graph(None);
        let mut batched = graph(None);
        enable(&mut batched);
        // All three-update combinations, carrying the final state into the
        // next packet. Changing B schedules both the sum and its consumer.
        for mut code in 0..8usize.pow(3) {
            batched.begin_packet_valuations();
            let mut out = Vec::new();
            for _ in 0..3 {
                let source = if code & 1 == 0 { "EX.A" } else { "EX.B" };
                let mid = [None, Some(9.), Some(15.), Some(21.)][(code >> 1) & 3];
                code >>= 3;
                let send = |g: &mut SignalGraph| match mid {
                    Some(x) => apply_book(g, source, x - 1., x + 1.),
                    None => apply_book_from_levels(g, source, vec![], vec![]),
                };
                send(&mut eager);
                out.extend(send(&mut batched));
            }
            batched.finish_packet_valuations(&mut out);
            for id in eager.topological_order() {
                assert_eq!(eager.signal_value(id), batched.signal_value(id));
            }
        }
    }

    #[test]
    fn an_unlisted_output_keeps_its_sibling_and_inputs_eager() {
        use crate::prelude::*;

        #[derive(Default)]
        struct Pair;
        #[derive(Io)]
        struct PairIo<'a> {
            input: Input<'a, f64>,
            bid: Output<'a, f64>,
            ask: Output<'a, f64>,
        }
        #[signal(name = "Pair", pure)]
        impl Pair {
            #[on(change, cleanup)]
            fn update(&mut self, io: PairIo<'_>) {
                io.bid.write_or_invalidate(io.input.get().map(|v| v - 1.));
                io.ask.write_or_invalidate(io.input.get().map(|v| v + 1.));
            }
        }
        let mut registry = SignalRegistry::with_builtins();
        registry.register_signal::<Pair>();
        let configs: Vec<SignalConfig> = serde_json::from_value(json!([
            {"id":"mid","type":"Midpoint","instrument":"EX.A"},
            {"id":"price","type":"Expression","signals":["mid"],"expression":"2*s0"},
            {"id":"pair","type":"Pair","input":"price"}
        ]))
        .unwrap();
        let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
        let bid = SignalId::from("pair.bid");
        let ask = SignalId::from("pair.ask");
        graph.configure_packet_valuations([&bid].into_iter(), std::iter::empty());
        graph.begin_packet_valuations();
        let mut notes = apply_book(&mut graph, "EX.A", 10., 12.);
        assert_eq!(graph.signal_value(&ask), Some(23.0.into()));
        assert_eq!(graph.signal_value(&bid), Some(21.0.into()));
        graph.finish_packet_valuations(&mut notes);

        graph.configure_packet_valuations([&bid, &ask].into_iter(), std::iter::empty());
        graph.begin_packet_valuations();
        let mut notes = apply_book(&mut graph, "EX.A", 12., 14.);
        assert_eq!(graph.signal_value(&bid), Some(21.0.into()));
        graph.finish_packet_valuations(&mut notes);
        assert_eq!(graph.signal_value(&bid), Some(25.0.into()));
    }

    #[test]
    fn stateful_consumers_unobserved_leaves_and_marks_stay_eager() {
        let sum = SignalId::from("LinearCombination:sum");
        let fair = SignalId::from("Expression:fair");
        for extra in [
            signal_config(
                "Accumulator:other",
                "Accumulator",
                vec![
                    ("input_signal", json!("LinearCombination:sum")),
                    ("snap_signal", json!("Midpoint:b")),
                ],
            ),
            signal_config(
                "Expression:other",
                "Expression",
                vec![
                    ("signals", json!(["LinearCombination:sum"])),
                    ("expression", json!("s0 + 1")),
                ],
            ),
        ] {
            let mut g = graph(Some(extra));
            enable(&mut g);
            g.begin_packet_valuations();
            let mut notes = apply_book(&mut g, "EX.A", 12., 14.);
            assert_eq!(g.signal_value(&sum), Some(34.0.into()));
            assert_eq!(g.signal_value(&fair), Some(10.5.into()));
            g.finish_packet_valuations(&mut notes);
            assert_eq!(g.signal_value(&fair), Some(5.25.into()));
        }
        for (mark, expected) in [(&sum, 34.), (&fair, 5.25)] {
            let mut g = graph(None);
            g.configure_packet_valuations([&fair].into_iter(), [mark].into_iter());
            g.begin_packet_valuations();
            let mut notes = apply_book(&mut g, "EX.A", 12., 14.);
            assert_eq!(g.signal_value(mark), Some(expected.into()));
            g.finish_packet_valuations(&mut notes);
        }
    }

    #[test]
    fn a_notification_filter_selects_from_a_batch_too() {
        let fair = SignalId::from("Expression:fair");
        let mut g = graph(None);
        enable(&mut g);
        let mut filter = Some(g.notification_filter([&fair].into_iter()));
        g.swap_notification_filter(&mut filter);
        g.begin_packet_valuations();
        let mut out = apply_book(&mut g, "EX.A", 12., 14.);
        out.extend(apply_book(&mut g, "EX.B", 21., 23.));
        assert!(out.is_empty());
        g.finish_packet_valuations(&mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].id, fair);
        assert_eq!(g.signal_value(&fair), Some(SignalValue::Number(4.4)));
    }
}
