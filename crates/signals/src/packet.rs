//! Batch pure formulas only when every consumer accepts final packet values.
//! Keep a reversible log of numeric inputs: on invalidation the last valid
//! number may come from *inside* this packet, affecting both Actor callbacks.

use super::{MutableSignalState, SignalContext, SignalGraph, SignalId, SignalNotification};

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

#[derive(Default)]
pub(super) struct PacketPlan {
    // Bit positions follow topological order. Larger plans stay eager.
    bit: Vec<u64>,
    nodes: Vec<usize>,
    children: Vec<u64>,
    pub(super) inputs: Vec<bool>,
    outputs: Vec<usize>,
    changes: Vec<(usize, f64)>,
    steps: Vec<(usize, u64)>,
    dirty: u64,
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
        assert!(!self.batching);
        self.packet_plan = None;
        let targets = self.notification_filter(valuations);
        let excluded = self.notification_filter(eager);
        let mut outgoing = vec![Vec::new(); self.order.len()];
        for (child, inputs) in self.dependencies.iter().enumerate() {
            for &slot in inputs { outgoing[self.producers[slot]].push(child); }
        }
        let mut first = vec![0; self.order.len()];
        for (slot, &node) in self.producers.iter().enumerate().rev() { first[node] = slot; }
        let mut selected = vec![false; self.order.len()];
        for i in (0..self.order.len()).rev() {
            selected[i] = !excluded.selected[first[i]]
                && (targets.selected[first[i]] || !outgoing[i].is_empty())
                && outgoing[i].iter().all(|&child| selected[child])
                && self.nodes[i].packet_formula().is_some();
        }
        let mut reached = vec![false; selected.len()];
        for i in 0..selected.len() {
            if !selected[i] { continue; }
            selected[i] = reached[i] || self.nodes[i].packet_formula().unwrap().starts_batch();
            if selected[i] {
                for &child in &outgoing[i] { reached[child] = true; }
            }
        }
        let nodes: Vec<_> = (0..selected.len()).filter(|&i| selected[i]).collect();
        if nodes.is_empty() || nodes.len() > u64::BITS as usize {
            return;
        }
        let mut bit = vec![0; selected.len()];
        for (slot, &index) in nodes.iter().enumerate() {
            bit[index] = 1u64 << slot;
        }
        let mut inputs = vec![false; self.outputs.len()];
        let mut children = Vec::with_capacity(nodes.len());
        for &i in &nodes {
            children.push(outgoing[i].iter().fold(0, |mask, &j| mask | bit[j]));
            for &input in &self.dependencies[i] {
                inputs[input] = !selected[self.producers[input]];
            }
        }
        let outputs = nodes.iter().map(|&node| first[node]).collect();
        self.packet_plan = Some(Box::new(PacketPlan {
            nodes,
            outputs,
            bit,
            inputs,
            children,
            ..Default::default()
        }));
    }

    pub fn begin_packet_valuations(&mut self) {
        self.batching = self.packet_plan.is_some();
    }

    pub fn finish_packet_valuations(&mut self, out: &mut Vec<SignalNotification>) {
        if !self.batching {
            return;
        }
        self.batching = false;
        let mut plan = self.packet_plan.take().unwrap();
        if plan.steps.len() == 1 {
            plan.apply(self, plan.pending, out);
        } else if plan.steps.len() > 1 {
            if let Some(mask) = plan.preview(self) {
                plan.commit(self, mask, out);
            } else {
                plan.replay(self, out);
            }
        }
        plan.changes.clear();
        plan.steps.clear();
        plan.pending = 0;
        self.packet_plan = Some(plan);
    }
}

fn pop(mask: &mut u64) -> usize {
    let slot = mask.trailing_zeros() as usize;
    *mask &= *mask - 1;
    slot
}

impl PacketPlan {
    pub(super) fn remember(&mut self, index: usize, old: f64) {
        self.changes.push((index, old));
    }

    pub(super) fn defer(&mut self, index: usize) -> bool {
        self.dirty |= self.bit[index];
        self.bit[index] != 0
    }

    pub(super) fn end_step(&mut self) {
        if self.dirty != 0 {
            self.steps.push((self.changes.len(), self.dirty));
            self.pending |= self.dirty;
            self.dirty = 0;
        }
    }

    fn evaluate(&self, graph: &mut SignalGraph, slot: usize) -> Option<f64> {
        let i = self.nodes[slot];
        #[cfg(feature = "profiling")]
        let start = crate::profile_start(graph.profile.enabled());
        let value = graph.nodes[i].packet_formula().unwrap().evaluate(&graph.context);
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            graph.profile.record_signal_update(&graph.order[i], start.elapsed());
        }
        value
    }

    // Only the numeric cache is speculative. Do not publish any result until
    // the entire affected suffix can skip intermediate values.
    fn preview(&self, graph: &mut SignalGraph) -> Option<u64> {
        let mut pending = self.pending;
        let mut evaluated = 0;
        while pending != 0 {
            let slot = pop(&mut pending);
            let Some(value) = self.evaluate(graph, slot).filter(|v| *v != 0.0) else {
                // Equal signed zeros need not have identical bits.
                while evaluated != 0 {
                    let j = self.outputs[pop(&mut evaluated)];
                    graph.context.numeric[j].set(SignalContext::numeric_value(&graph.context.snapshots[j]));
                }
                return None;
            };
            graph.context.numeric[self.outputs[slot]].set(value);
            evaluated |= 1 << slot;
            pending |= self.children[slot];
        }
        Some(evaluated)
    }

    fn publish(graph: &mut SignalGraph, index: usize, value: Option<f64>, out: &mut Vec<SignalNotification>) -> bool {
        let formula = graph.nodes[graph.producers[index]].packet_formula().unwrap();
        let update = formula.set_number_and_validity(value);
        if !update.has_changes() { return false; }
        let snapshot = crate::SignalSnapshot { value: formula.value_mut().clone(), is_valid: *formula.valid_mut() };
        graph.context.update_snapshot(index, snapshot);
        if graph.notification_filter.as_ref().is_none_or(|f| f.selected[index]) {
            out.push(SignalNotification { id: graph.outputs[index].clone(), update });
        }
        true
    }

    fn commit(&self, graph: &mut SignalGraph, mut mask: u64, out: &mut Vec<SignalNotification>) {
        while mask != 0 {
            let index = self.outputs[pop(&mut mask)];
            Self::publish(graph, index, Some(graph.context.numeric[index].get()), out);
        }
    }

    fn apply(&self, graph: &mut SignalGraph, mut pending: u64, out: &mut Vec<SignalNotification>) {
        while pending != 0 {
            let slot = pop(&mut pending);
            let value = self.evaluate(graph, slot);
            if Self::publish(graph, self.outputs[slot], value, out) {
                pending |= self.children[slot];
            }
        }
    }

    // Restore the inputs before this packet, then replay only the pure suffix
    // at each original dependency propagation. No feed or stateful callback
    // runs twice. Swapping in reverse also handles repeated writes to a slot.
    fn replay(&mut self, graph: &mut SignalGraph, out: &mut Vec<SignalNotification>) {
        for (i, old) in self.changes.iter_mut().rev() {
            *old = graph.context.numeric[*i].replace(*old);
        }
        let mut start = 0;
        for &(end, mask) in &self.steps {
            for &(i, value) in &self.changes[start..end] {
                graph.context.numeric[i].set(value);
            }
            self.apply(graph, mask, out);
            start = end;
        }
        debug_assert_eq!(start, self.changes.len());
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
            assert!(batched.pending.is_empty());
            assert!(batched.packet_plan.as_ref().unwrap().steps.is_empty());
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
                    eager.context.numeric[index].get().to_bits(),
                    batched.context.numeric[index].get().to_bits()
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
            assert!(g.packet_plan.is_none());
        }
        let mut g = graph(None);
        for mark in [&sum, &fair] {
            g.configure_packet_valuations([&fair].into_iter(), [mark].into_iter());
            assert!(g.packet_plan.is_none());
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
