#![forbid(unsafe_code)]

use monte_core::SignalId;
use monte_signals::{SignalGraph, prelude::*};
use serde_json::json;

#[derive(Default)]
struct Pulse;

#[derive(Io)]
struct PulseIo<'a> {
    value: Output<'a, f64>,
}

#[signal(name = "Pulse")]
impl Pulse {
    #[on(before_end_of_packet)]
    fn fire(&mut self, io: PulseIo<'_>) {
        io.value.emit(3.0);
    }

    #[on(startup, after_packet)]
    fn reset(&mut self, io: PulseIo<'_>) {
        io.value.set(0.0);
    }
}

#[derive(Default)]
struct Total;

#[derive(Io)]
struct TotalIo<'a> {
    #[cfg(any())]
    optional_feature: Input<'a, DisabledType>,
    extra: Option<Input<'a, f64>>,
    terms: Inputs<'a, f64>,
    sum: Output<'a, f64>,
}

#[signal(name = "Total")]
impl Total {
    #[on(change, cleanup)]
    fn total(&mut self, io: TotalIo<'_>) {
        let extra = io.extra.and_then(Input::get).unwrap_or(0.0);
        let total = io.terms.iter().try_fold(extra, |sum, n| Some(sum + n?));
        io.sum.set_or_invalidate(total);
    }

    #[on(after_packet)]
    fn finish(&mut self, io: TotalIo<'_>) {
        io.sum.set(-1.0);
    }
}

#[test]
fn packet_changes_cross_both_signal_interfaces() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Pulse>();
    registry.register_signal::<Total>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"pulse", "type":"Pulse"},
        {"id":"double", "type":"LinearCombination", "weights":[2.0], "signals":["pulse"]},
        {"id":"sum", "type":"Total", "extra":"double", "terms":["pulse", "pulse"]},
        {"id":"bare", "type":"Total", "terms":["double"]},
        {"id":"previous", "type":"PreviousPacket", "input_signal":"pulse"},
        {"id":"last", "type":"Expression", "expression":"2*s0", "signals":["previous"]}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let value = |graph: &SignalGraph, name: &str| {
        let snapshot = graph.signal_snapshot(&SignalId::from(name)).unwrap();
        assert!(snapshot.is_valid);
        snapshot.value.as_f64().unwrap()
    };
    assert_eq!(value(&graph, "bare"), 0.0);
    let notes = graph.on_before_end_of_packet();
    assert_eq!(notes[0].id, SignalId::from("pulse"));
    assert!(notes[0].update.value_dirty);
    assert_eq!(value(&graph, "sum"), 12.0);
    graph.on_after_packet();
    assert_eq!(value(&graph, "last"), 6.0);
    assert_eq!(value(&graph, "sum"), 0.0);
    assert!(graph.on_after_packet().is_empty());
    assert_eq!(value(&graph, "sum"), 0.0);
}
