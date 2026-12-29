//! Defer pure formula suffixes only when every reader accepts packet-final values.
//! If the last result is invalid, its retained value may have come from inside
//! this packet. Replay the input changes in that case, without replaying feeds.
use super::{Engine, MutableSignalState, SignalContext, SignalGraph, SignalId, SignalNotification};
use crate::data::{Data, bit};
/// A dependency-only formula whose entire state is its number and validity.
/// Both dependency callbacks must recompute from the context's numeric cache
/// alone. No clocks, direct subscriptions, history, cleanup or side effects.
pub trait PacketFormula: MutableSignalState {
    /// Reductions benefit from batching. Cheap transforms only join a
    /// batch when needed to carry a reduction to an Actor.
    fn starts_batch(&self) -> bool {
        false
    }

    fn evaluate(&self, context: &SignalContext) -> Option<f64>;
}

type Number = (f64, bool);

#[derive(Default)]
pub(super) struct PacketPlan {
    pub masks: Vec<u64>,
    deferred: Vec<u64>,
    nodes: Vec<usize>,
    children: Vec<u64>,
    outputs: Vec<usize>,
    saved: Vec<Number>,
    inputs: Vec<(usize, Number)>,
    changes: Vec<(usize, Number)>,
    steps: Vec<(usize, u64)>,
    pending: u64,
}

impl SignalGraph {
    /// Only for a private strategy graph with no raw notification observers.
    /// Supply all Actor valuations and all signals requiring eager delivery.
    /// Unlisted leaves and their inputs remain eager.
    pub fn configure_packet_valuations<'a>(
        &mut self,
        valuations: impl Iterator<Item = &'a SignalId>,
        eager: impl Iterator<Item = &'a SignalId>,
    ) {
        assert!(!self.engine.batching);
        self.engine.packet_plan = None;
        let targets = self.notification_filter(valuations);
        let excluded = self.notification_filter(eager);
        let mut outgoing = vec![Vec::new(); self.engine.order.len()];
        for (child, inputs) in self.dependencies.iter().enumerate() {
            for &slot in inputs { outgoing[self.producers[slot]].push(child); }
        }
        let mut first = vec![0; self.engine.order.len()];
        for (slot, &node) in self.producers.iter().enumerate().rev() { first[node] = slot; }
        let mut selected = vec![false; self.engine.order.len()];
        for i in (0..self.engine.order.len()).rev() {
            selected[i] = excluded.selected[first[i] / 64] & bit(first[i]) == 0
                && (targets.selected[first[i] / 64] & bit(first[i]) != 0 || !outgoing[i].is_empty())
                && outgoing[i].iter().all(|&child| selected[child])
                && self.formulas[i].is_some();
        }
        let mut reached = vec![false; selected.len()];
        for i in 0..selected.len() {
            if !selected[i] { continue; }
            selected[i] = reached[i] || self.formulas[i] == Some(true);
            if selected[i] {
                for &child in &outgoing[i] { reached[child] = true; }
            }
        }
        let nodes: Vec<_> = (0..selected.len()).filter(|&i| selected[i]).collect();
        if nodes.is_empty() || nodes.len() > u64::BITS as usize {
            return;
        }
        let mut positions = vec![0; selected.len()];
        for (slot, &index) in nodes.iter().enumerate() {
            positions[index] = 1u64 << slot;
        }
        let mut external = vec![false; self.engine.outputs.len()];
        let mut masks = vec![0; self.engine.pending.len()];
        let mut children = Vec::with_capacity(nodes.len());
        for &i in &nodes {
            masks[i / 64] |= bit(i);
            children.push(outgoing[i].iter().fold(0, |mask, &j| mask | positions[j]));
            for &input in &self.dependencies[i] {
                external[input] = !selected[self.producers[input]];
            }
        }
        let inputs = external.iter().enumerate().filter_map(|(i, &used)| used.then_some((i, (0.0, false)))).collect();
        let outputs = nodes.iter().map(|&node| first[node]).collect();
        self.engine.packet_plan = Some(Box::new(PacketPlan {
            deferred: vec![0; masks.len()], saved: Vec::with_capacity(nodes.len()),
            masks, nodes, outputs, inputs, children, ..Default::default()
        }));
    }

    pub fn begin_packet_valuations(&mut self) {
        if let Some(plan) = self.engine.packet_plan.as_mut() {
            for (i, old) in &mut plan.inputs { *old = self.engine.data.number(*i); }
            self.engine.batching = true;
        }
    }

    pub fn finish_packet_valuations(&mut self, out: &mut Vec<SignalNotification>) {
        if !self.engine.batching { return; }
        self.engine.batching = false;
        let mut plan = self.engine.packet_plan.take().unwrap();
        if plan.steps.len() == 1 {
            plan.apply(&mut self.engine, plan.pending);
            self.engine.complete(out);
        } else if !plan.steps.is_empty() {
            if plan.preview(&mut self.engine) {
                self.engine.complete(out);
            } else {
                plan.replay(&mut self.engine, out);
            }
        }
        plan.steps.clear();
        plan.changes.clear();
        plan.pending = 0;
        self.engine.packet_plan = Some(plan);
    }
}

impl PacketPlan {
    pub fn defer(&mut self, block: usize, word: u64) {
        self.deferred[block] |= word;
    }

    pub fn end_step(&mut self, data: &Data) {
        let mut dirty = 0;
        for (pos, &node) in self.nodes.iter().enumerate() {
            let word = &mut self.deferred[node / 64];
            if *word & bit(node) != 0 {
                *word &= !bit(node);
                dirty |= bit(pos);
            }
        }
        if dirty == 0 { return; }
        for &(i, _) in &self.inputs {
            if (data.changed[i / 64] | data.flipped[i / 64]) & bit(i) != 0 {
                self.changes.push((i, data.number(i)));
            }
        }
        self.steps.push((self.changes.len(), dirty));
        self.pending |= dirty;
    }

    fn apply(&self, engine: &mut Engine, mut mask: u64) {
        while mask != 0 {
            let node = self.nodes[mask.trailing_zeros() as usize];
            engine.pending[node / 64] |= bit(node);
            mask &= mask - 1;
        }
        engine.propagate();
    }

    fn preview(&mut self, engine: &mut Engine) -> bool {
        // Include descendants even if a parent moved away and back. Its final
        // write alone would not wake them, but an intermediate write did.
        let mut affected = self.pending;
        self.saved.clear();
        for (pos, &slot) in self.outputs.iter().enumerate() {
            if affected & bit(pos) != 0 { affected |= self.children[pos]; }
            self.saved.push(engine.data.number(slot));
        }
        self.apply(engine, affected);
        let usable = self.outputs.iter().enumerate().all(|(pos, &slot)| {
            if affected & bit(pos) == 0 { return true; }
            let (value, valid) = engine.data.number(slot);
            // Equal signed zeros can have different bits after recovery.
            valid && value != 0.0
        });
        if !usable {
            for (&slot, &old) in self.outputs.iter().zip(&self.saved) { engine.data.restore(slot, old); }
            engine.data.changed.fill(0);
            engine.data.flipped.fill(0);
        }
        usable
    }

    fn replay(&self, engine: &mut Engine, out: &mut Vec<SignalNotification>) {
        for &(i, old) in &self.inputs { engine.data.restore(i, old); }
        let mut start = 0;
        for &(end, mask) in &self.steps {
            for &(i, value) in &self.changes[start..end] { engine.data.restore(i, value); }
            self.apply(engine, mask);
            engine.complete(out);
            start = end;
        }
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
    fn a_plain_block_feeds_a_deferred_packet_valuation() {
        let mut configs = vec![signal_config("mid", "Midpoint", vec![("instrument", json!("EX.A"))])];
        let mut input = String::from("mid");
        for i in 0..70 {
            let next = format!("increment:{i}");
            configs.push(signal_config(&next, "Expression", vec![
                ("signals", json!([input])), ("expression", json!("s0 + 1")),
            ]));
            input = next;
        }
        configs.push(signal_config("fair", "LinearCombination", vec![
            ("signals", json!([input])), ("weights", json!([2.])),
        ]));
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        let fair = SignalId::from("fair");
        graph.configure_packet_valuations([&fair].into_iter(), std::iter::empty());
        graph.begin_packet_valuations();
        let mut out = apply_book(&mut graph, "EX.A", 10., 12.);
        out.extend(apply_book(&mut graph, "EX.A", 12., 14.));
        assert_eq!(graph.signal_value(&input.as_str().into()), Some(83.0.into()));
        assert!(!graph.is_valid(&fair));
        graph.finish_packet_valuations(&mut out);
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
    fn zero_preview_replays_each_move_from_the_opening_inputs() {
        let configs = [
            signal_config("a", "Midpoint", vec![("instrument", json!("EX.A"))]),
            signal_config("b", "Midpoint", vec![("instrument", json!("EX.B"))]),
            signal_config("spread", "LinearCombination", vec![
                ("signals", json!(["a", "b"])), ("weights", json!([1, -1])),
            ]),
        ];
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        for feed in ["EX.A", "EX.B"] { apply_book(&mut graph, feed, 10., 12.); }
        let spread = SignalId::from("spread");
        graph.configure_packet_valuations([&spread].into_iter(), std::iter::empty());
        graph.begin_packet_valuations();
        for feed in ["EX.A", "EX.B"] { apply_book(&mut graph, feed, 11., 13.); }

        // Replaying A against B's closing price would miss both moves, 0 -> 1 -> 0.
        let mut replay = Vec::new();
        graph.finish_packet_valuations(&mut replay);
        assert_eq!(graph.signal_value(&spread), Some(0.0.into()));
        assert_eq!(replay.len(), 2);
        assert!(replay.iter().all(|n| n.id == spread && n.update.value_dirty && !n.update.validity_changed));
    }

    #[test]
    fn preserves_last_valid_price_and_callbacks_even_on_arithmetic_invalidation() {
        let mut eager = graph(None);
        let mut batched = graph(None);
        enable(&mut batched);
        for mids in [
            [Some(14.), Some(9.)], // division by zero only at the leaf
            [Some(17.), None],     // the sum also turns invalid
            [Some(15.), None],     // changes the number while staying invalid
            [None, Some(15.)],
            [Some(9.), Some(15.)],
        ] {
            batched.begin_packet_valuations();
            let mut expected = Vec::new();
            let mut actual = Vec::new();
            for mid in mids {
                let send = |g: &mut SignalGraph| match mid {
                    Some(x) => apply_book(g, "EX.A", x - 1., x + 1.),
                    None => apply_book_from_levels(g, "EX.A", vec![], vec![]),
                };
                expected.extend(send(&mut eager));
                actual.extend(send(&mut batched));
            }
            batched.finish_packet_valuations(&mut actual);
            for id in eager.topological_order() {
                assert_eq!(eager.signal_snapshot(id), batched.signal_snapshot(id));
            }
            // Replay leaves no pending work from intermediate propagations.
            assert!(batched.engine.pending.iter().all(|&word| word == 0));
            assert!(batched.engine.packet_plan.as_ref().unwrap().steps.is_empty());
            let fair = SignalId::from("Expression:fair");
            if !eager.is_valid(&fair) {
                expected.retain(|n| n.id == fair);
                actual.retain(|n| n.id == fair);
                assert_eq!(actual, expected);
            }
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
            for (index, id) in eager.topological_order().iter().enumerate() {
                assert_eq!(eager.signal_snapshot(id), batched.signal_snapshot(id));
                assert_eq!(
                    eager.engine.data.number(index).0.to_bits(),
                    batched.engine.data.number(index).0.to_bits()
                );
            }
        }
    }

    #[test]
    fn stateful_consumers_unobserved_leaves_and_marks_block_batching() {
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
            assert!(g.engine.packet_plan.is_none());
        }
        let mut g = graph(None);
        for mark in [&sum, &fair] {
            g.configure_packet_valuations([&fair].into_iter(), [mark].into_iter());
            assert!(g.engine.packet_plan.is_none());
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
