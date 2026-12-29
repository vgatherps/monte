//! Which events reach which signals, when strategies share one graph.
//!
//! Most signals change only with their inputs, so strategies can share them
//! whatever else the graph is fed. A signal that sees every
//! event cannot be shared that way: a
//! `TimeLag` samples its input whenever `now_ns` advances, so an event only
//! one strategy takes would change what the others read. Each strategy, or
//! group taking the same events, gets its own copy of such a signal, in an
//! event scope that is active only for the events that group takes.

use super::{SignalGraph, SignalId};

pub(super) struct EventScopes {
    /// Each signal's scope, by index. `None` for a shared signal.
    of_signal: Vec<Option<usize>>,
    active: Vec<bool>,
    /// The time each scope last saw. A scope the graph's latest event did not
    /// reach is behind the graph's own `now_ns`.
    now_ns: Vec<u64>,
    /// The scopes the current event moves to a new time.
    advanced: Vec<bool>,
}

impl EventScopes {
    /// Move every active scope to `now_ns`; whether that is new to any.
    pub(super) fn advance(&mut self, now_ns: u64) -> bool {
        for (scope, seen_ns) in self.now_ns.iter_mut().enumerate() {
            self.advanced[scope] = self.active[scope] && *seen_ns != now_ns;
            if self.advanced[scope] {
                *seen_ns = now_ns;
            }
        }
        self.advanced.contains(&true)
    }
}

impl SignalGraph {
    /// Divide the graph into `count` event scopes, all active. `scope_of`
    /// gives a signal's scope, or `None` for one that every event reaches.
    pub fn set_event_scopes(
        &mut self,
        count: usize,
        scope_of: impl Fn(&SignalId) -> Option<usize>,
    ) {
        self.event_scopes = Some(EventScopes {
            of_signal: self.engine.order.iter().map(scope_of).collect(),
            active: vec![true; count],
            now_ns: vec![self.engine.context.now_ns(); count],
            advanced: vec![false; count],
        });
    }

    /// Choose the scopes the next callbacks reach. Does nothing in a graph
    /// without scopes.
    pub fn activate_event_scopes(&mut self, is_active: impl Fn(usize) -> bool) {
        if let Some(scopes) = &mut self.event_scopes {
            for (scope, active) in scopes.active.iter_mut().enumerate() {
                *active = is_active(scope);
            }
        }
    }

    /// Return each event-sensitive node and its inputs. Only time and packet-end
    /// observers see every event: after-packet cleanup runs only for dirty nodes.
    pub fn event_sensitive_nodes(&self) -> impl Iterator<Item = (&SignalId, impl Iterator<Item = &SignalId>)> {
        let mut local = vec![false; self.engine.order.len()];
        self.engine.order.iter().enumerate().filter_map(move |(index, id)| {
            let subs = &self.subscriptions[index];
            let inputs = &self.dependencies[index];
            local[index] = subs.now || subs.before || inputs.iter().any(|&slot| local[self.producers[slot]]);
            local[index].then(|| (id, inputs.iter().map(|&slot| &self.engine.outputs[slot])))
        })
    }
}

impl EventScopes {
    #[inline]
    pub(super) fn reaches(&self, index: usize, now: bool) -> bool {
        self.of_signal[index].is_none_or(|scope| if now { self.advanced[scope] } else { self.active[scope] })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::SignalRegistry;
    use monte_config::SignalConfig;
    use serde_json::json;

    fn graph() -> SignalGraph {
        let configs: Vec<SignalConfig> = serde_json::from_value(json!([
            {"id": "Now:a", "type": "Now"},
            {"id": "Now:b", "type": "Now"},
        ]))
        .unwrap();
        let mut graph =
            SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        graph.set_event_scopes(2, |id| Some(usize::from(id.as_str() == "Now:b")));
        graph
    }

    fn value(graph: &SignalGraph, id: &str) -> Option<f64> {
        graph
            .signal_value(&id.into())
            .and_then(|value| value.as_f64())
    }

    #[test]
    fn startup_captures_wait_for_their_scopes_first_packet() {
        let configs: Vec<SignalConfig> = serde_json::from_value(json!([
            {"id": "Constant:price", "type": "Constant", "value": 100.0},
            {"id": "PreviousPacket:a", "type": "PreviousPacket", "input_signal": "Constant:price"},
            {"id": "PreviousPacket:b", "type": "PreviousPacket", "input_signal": "Constant:price"},
        ])).unwrap();
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        graph.set_event_scopes(2, |id| match id.as_str() {
            "PreviousPacket:a" => Some(0),
            "PreviousPacket:b" => Some(1),
            _ => None,
        });

        graph.activate_event_scopes(|scope| scope == 0);
        graph.on_after_packet();
        assert_eq!(value(&graph, "PreviousPacket:a"), Some(100.));
        assert!(!graph.is_valid(&"PreviousPacket:b".into()));

        graph.activate_event_scopes(|scope| scope == 1);
        graph.on_after_packet();
        assert_eq!(value(&graph, "PreviousPacket:b"), Some(100.));
    }

    #[test]
    fn orders_packet_samples_and_clock_resets_only_reach_active_scopes() {
        use crate::{OwnRestingOrders, test_support::apply_book_from_levels};
        use monte_core::Side;

        let configs: Vec<SignalConfig> = serde_json::from_value(json!([
            {"id":"bid", "type":"BookLevelPrice", "instrument":"EX.A", "side":"bid", "exclude_own_orders":true},
            {"id":"clock", "type":"TimeClock", "interval_seconds":1},
            {"id":"samples", "type":"RunningStats", "input_signal":"bid"}
        ])).unwrap();
        let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
        graph.set_event_scopes(2, |_| Some(1));
        let id = "EX.A".into();
        let ours = || OwnRestingOrders::from_orders([(Side::Buy, 9., 1.)]);
        apply_book_from_levels(&mut graph, "EX.A", vec![(9., 1.), (8., 1.)], vec![(10., 1.)]);
        graph.on_time_clock(1_000_000_000, &[1_000_000_000]);
        graph.activate_event_scopes(|scope| scope == 0);
        graph.set_own_resting_orders(&id, ours(), None);
        graph.on_before_end_of_packet();
        graph.on_after_packet();
        assert_eq!(value(&graph, "bid"), Some(9.));
        assert_eq!(value(&graph, "samples.count"), Some(0.));
        assert_eq!(value(&graph, "clock"), Some(1.));

        graph.activate_event_scopes(|scope| scope == 1);
        graph.set_own_resting_orders(&id, Default::default(), None);
        graph.set_own_resting_orders(&id, ours(), None);
        graph.on_time_clock(2_000_000_000, &[1_000_000_000]);
        graph.on_before_end_of_packet();
        graph.on_after_packet();
        assert_eq!(value(&graph, "bid"), Some(8.));
        assert_eq!(value(&graph, "samples.count"), Some(1.));
        assert_eq!(value(&graph, "clock"), Some(0.));
    }

    #[test]
    fn an_event_moves_only_its_own_scopes() {
        let mut graph = graph();
        graph.activate_event_scopes(|scope| scope == 0);
        assert_eq!(graph.set_now_ns(5).len(), 1);
        assert_eq!(value(&graph, "Now:a"), Some(5.0));
        assert!(!graph.is_valid(&"Now:b".into()));
    }

    #[test]
    fn a_scope_still_advances_to_a_time_another_scope_already_reached() {
        let mut graph = graph();
        graph.activate_event_scopes(|scope| scope == 0);
        graph.set_now_ns(5);
        graph.activate_event_scopes(|_| true);
        let updates = graph.set_now_ns(5);
        assert_eq!(updates.len(), 1, "scope 0 is already there");
        assert_eq!(value(&graph, "Now:b"), Some(5.0));
    }
}
