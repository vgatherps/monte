use crate::{ActorSlot, MarketDataEngine, price_collar::valid_reference};
use monte_actors::usable_edge_bps;
use monte_core::SignalId;
use monte_signals::{SignalNotification, SignalValue};
use std::borrow::Cow;
use std::sync::Arc;

/// One starting value per distinct Actor valuation, shared by all cases
/// using the same graph. Capture immediately before a batch of callbacks,
/// including after any packet cleanup that may have reset impulses.
#[derive(Clone, Default)]
pub struct ValuationBatch {
    // Graph index -> position in values, or usize::MAX for non-valuations.
    // Deferred batches retain their own values but share this fixed mapping.
    slots: Arc<[usize]>,
    values: Vec<Valuation>,
    // Positions in values, once per distinct order reference in this graph.
    order_references: Vec<usize>,
    // Once per distinct edge Signal. Unlike `values`, captured after the
    // end-of-packet decision, which has already acted on earlier changes.
    edges: Vec<Valuation>,
}

#[derive(Clone)]
struct Valuation {
    index: usize,
    before: Option<SignalValue>,
}

impl ValuationBatch {
    pub fn new<'a>(data: &MarketDataEngine, ids: impl Iterator<Item = &'a SignalId>) -> Self {
        let mut slots = vec![usize::MAX; data.signal_graph.topological_order().len()];
        let mut values = Vec::new();
        for index in ids.filter_map(|id| data.signal_index(id)) {
            if slots[index] == usize::MAX {
                slots[index] = values.len();
                values.push(Valuation {
                    index,
                    before: data.signal_by_index(index).map(SignalValue::from),
                });
            }
        }
        Self {
            slots: slots.into(),
            values,
            order_references: Vec::new(),
            edges: Vec::new(),
        }
    }

    pub fn for_actors<'a>(
        data: &MarketDataEngine,
        actors: impl Iterator<Item = &'a ActorSlot> + Clone,
    ) -> Self {
        let mut batch = Self::new(data, actors.clone().flat_map(ActorSlot::valuations));
        batch.edges = Self::new(
            data,
            actors.clone().filter_map(|actor| actor.edge_signal.as_ref()),
        )
        .values;
        for id in actors.filter_map(|actor| actor.order_reference_price.as_ref()) {
            if let Some(index) = data.signal_index(id) {
                batch.order_references.push(batch.slots[index]);
            }
        }
        batch.order_references.sort_unstable();
        batch.order_references.dedup();
        batch
    }

    /// Compare the last normal decision's snapshot (captured before the
    /// packet tail) with the final state after all cleanup callbacks.
    /// Report whether usability changed so only instruments with collars
    /// need to reevaluate moves between two usable prices.
    pub fn changed_order_references<'a>(
        &'a self,
        data: &'a MarketDataEngine,
    ) -> impl Iterator<Item = (&'a SignalId, bool)> {
        self.order_references.iter().filter_map(move |&slot| {
            let value = &self.values[slot];
            let before = valid_reference(value.before.as_ref().map(SignalValue::as_ref));
            let after = valid_reference(data.signal_by_index(value.index));
            (before != after).then(|| {
                (
                    &data.signal_graph.topological_order()[value.index],
                    before.is_some() != after.is_some(),
                )
            })
        })
    }

    pub fn capture(&mut self, data: &MarketDataEngine) {
        Self::capture_values(&mut self.values, data);
    }

    /// Call after the end-of-packet decision and before any cleanup,
    /// including `on_time_clock_cleanup`.
    pub fn capture_edges(&mut self, data: &MarketDataEngine) {
        Self::capture_values(&mut self.edges, data);
    }

    /// Edge Signals whose usable value cleanup changed. The next packet starts
    /// from the new value, so it would not notice the change itself.
    pub fn changed_edges<'a>(
        &'a self,
        data: &'a MarketDataEngine,
    ) -> impl Iterator<Item = &'a SignalId> {
        self.edges
            .iter()
            .filter(|edge| {
                let after = data.signal_by_index(edge.index);
                edge.before.as_ref().and_then(|v| usable_edge_bps(v.as_ref()))
                    != after.and_then(usable_edge_bps)
            })
            .map(|edge| &data.signal_graph.topological_order()[edge.index])
    }

    fn capture_values(values: &mut [Valuation], data: &MarketDataEngine) {
        for value in values {
            value.before = data.signal_by_index(value.index).map(SignalValue::from);
        }
    }

    /// Keep the original notifications for PnL marks and cycle reporting.
    /// Even a single impulse can be dirty without changing the valuation.
    pub fn actor_notifications<'a>(
        &self,
        data: &MarketDataEngine,
        notifications: impl Into<Cow<'a, [SignalNotification]>>,
    ) -> Cow<'a, [SignalNotification]> {
        let mut result = notifications.into();
        if self.values.is_empty() {
            return result;
        }
        let keep = |n: &SignalNotification| {
            let Some(index) = data.signal_index(&n.id) else { return true; };
            let Some(value) = self.values.get(self.slots[index]) else { return true; };
            value.before.as_ref().map(SignalValue::as_ref) != data.signal_by_index(index)
        };
        if let Cow::Borrowed(raw) = result {
            let Some(first) = raw.iter().position(|n| !keep(n)) else { return result; };
            let mut filtered = raw[..first].to_vec();
            filtered.extend(raw[first + 1..].iter().filter(|n| keep(n)).cloned());
            return Cow::Owned(filtered);
        }
        result.to_mut().retain(keep);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use monte_config::SignalConfig;
    use monte_signals::SignalRegistry;

    #[test]
    fn unchanged_valuations_leave_interleaved_mark_notifications_intact() {
        let ids = ["Constant:mark", "Constant:ask", "Constant:bid"].map(SignalId::from);
        let configs = ids.each_ref().map(|id| SignalConfig {
            id: Some(id.clone()),
            signal_type: Some("Constant".into()),
            params: [("value".into(), 100.0.into())].into_iter().collect(),
        });
        let data =
            MarketDataEngine::from_signal_configs(&configs, [], &SignalRegistry::with_builtins())
                .unwrap();
        let mut batch = ValuationBatch::new(&data, [&ids[1], &ids[2], &ids[1]].into_iter());
        let event = |index: usize| SignalNotification { id: ids[index].clone() };
        let raw = [event(1), event(0), event(2), event(1)];
        batch.capture(&data);
        let filtered = batch.actor_notifications(&data, raw.as_slice());
        assert_eq!(filtered.as_ref(), [event(0)]);
        assert_eq!(batch.actor_notifications(&data, raw.to_vec()).as_ref(), [event(0)]);
    }
}
