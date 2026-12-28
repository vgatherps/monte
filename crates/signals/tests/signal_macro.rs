#![forbid(unsafe_code)]

use monte_signals::{SignalGraph, prelude::*};
use serde_json::json;

#[derive(Io)]
struct PulseIo<'a> {
    value: Output<'a, f64>,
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
fn constants_wake_list_and_optional_inputs_before_the_first_packet() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Total>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"x", "type":"Constant", "value":2},
        {"id":"sum", "type":"Total", "extra":"x", "terms":["x", "x"]}
    ])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert_eq!(graph.signal_value(&"sum".into()), Some(6.0.into()));
    graph.on_after_packet();
    assert_eq!(graph.signal_value(&"sum".into()), Some((-1.0).into()));
}

#[test]
#[should_panic(expected = "scale: default must be greater than 0")]
fn a_default_must_satisfy_its_own_limits() {
    #[derive(Params)]
    struct Scale { #[param(default = 0.0, gt = 0)] scale: f64 }
    #[signal(name = "Scale", params = Self)]
    impl Scale {
        #[on(startup)]
        fn start(&mut self, io: PulseIo<'_>) { io.value.set(self.scale); }
    }
    SignalRegistry::new().register_signal::<Scale>();
}
