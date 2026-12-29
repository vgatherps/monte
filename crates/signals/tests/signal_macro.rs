#![forbid(unsafe_code)]

use monte_core::SignalId;
use monte_signals::{SignalGraph, prelude::*};
use serde_json::json;

#[test]
fn inherent_names_cannot_replace_a_signals_output_schema_or_handlers() {
    use monte_signals::author::{Port, Spec};

    #[derive(Io)]
    struct QuoteIo<'a> {
        bid: Output<'a, f64>,
    }
    #[allow(dead_code)]
    impl QuoteIo<'_> {
        const PORTS: &'static [Spec] =
            &[<Output<'static, f64> as Port<'static>>::SPEC.named("ask")];
        const OUTPUTS: &'static [Spec] = Self::PORTS;
        fn layout() -> usize {
            0
        }
        fn view() -> usize {
            0
        }
    }

    #[derive(Default)]
    struct Quote(f64);
    #[allow(dead_code)]
    impl Quote {
        const NAME: &str = "Other";
        const CALLBACKS: () = ();
        fn default() -> Self {
            Self(42.)
        }
    }
    #[signal(name = "Quote")]
    impl Quote {
        #[on(startup)]
        fn publish(&mut self, io: QuoteIo<'_>) {
            io.bid.write(self.0);
        }
    }

    let schema = serde_json::to_value(<Quote as monte_signals::Calculation>::schema()).unwrap();
    assert_eq!(schema["name"], "Quote");
    assert_eq!(schema["outputs"][0]["name"], "bid");
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Quote>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"type":"Quote", "id":"quote"}
    ]))
    .unwrap();
    let graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert_eq!(
        graph.signal_value(&"quote".into()).unwrap().as_f64(),
        Some(0.)
    );
}

#[test]
fn manual_packet_end_runs_only_when_requested_and_only_once() {
    #[derive(Default)]
    struct Sample(u32);
    #[derive(Io)]
    struct SampleIo<'a> {
        after: AfterPacket<'a>,
        time: Now<'a>,
        count: Output<'a, f64>,
    }
    #[signal(name = "Sample")]
    impl Sample {
        #[on(now)]
        fn sample(&mut self, io: SampleIo<'_>) {
            if io.time.ns() % 2 == 1 {
                io.after.schedule();
            }
        }
        #[on(after_packet(manual))]
        fn end(&mut self, io: SampleIo<'_>) {
            self.0 += 1;
            io.count.write(self.0.into());
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Sample>();
    let configs: Vec<SignalConfig> =
        serde_json::from_value(json!([{"type":"Sample", "id":"sample"}])).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(2);
    assert!(graph.on_after_packet().is_empty());
    graph.set_now_ns(3);
    graph.set_now_ns(5);
    graph.on_after_packet();
    assert_eq!(graph.signal_value(&"sample".into()), Some(1.0.into()));
    assert!(graph.on_after_packet().is_empty());
}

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
        io.sum.write_or_invalidate(total);
    }

    #[on(after_packet)]
    fn finish(&mut self, io: TotalIo<'_>) {
        io.sum.write(-1.0);
    }
}

#[test]
fn constants_wake_list_and_optional_inputs_before_the_first_packet() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Total>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"x", "type":"Constant", "value":2},
        {"id":"sum", "type":"Total", "extra":"x", "terms":["x", "x"]}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert_eq!(graph.signal_value(&"sum".into()), Some(6.0.into()));
    graph.on_after_packet();
    assert_eq!(graph.signal_value(&"sum".into()), Some((-1.0).into()));
}

#[derive(Io)]
struct SampleIo<'a> {
    input: Input<'a, f64>,
    value: Output<'a, f64>,
}

#[test]
fn an_event_declared_first_sees_the_change_from_the_same_pass() {
    #[derive(Default)]
    struct Sample(f64);
    #[signal(name = "Sample")]
    impl Sample {
        #[on(now)]
        fn sample(&mut self, io: SampleIo<'_>) {
            io.value.write(self.0);
        }

        #[on(change, ignore_cleanup)]
        fn update(&mut self, io: SampleIo<'_>) {
            self.0 = io.input.get().unwrap();
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Sample>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"sample", "type":"Sample", "input":"time"},
        {"id":"time", "type":"Expression", "signals":["clock"], "expression":"s0"},
        {"id":"clock", "type":"Now"}
    ]))
    .unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(42);
    assert_eq!(graph.signal_value(&"sample".into()), Some(42.0.into()));
}

#[test]
fn a_shared_startup_and_event_method_cannot_run_on_both_sides_of_change() {
    #[derive(Default)]
    struct Sample;
    #[signal(name = "Sample")]
    impl Sample {
        #[on(startup, now)]
        fn sample(&mut self, io: SampleIo<'_>) {
            io.value.write(0.);
        }

        #[on(change, ignore_cleanup)]
        fn update(&mut self, io: SampleIo<'_>) {
            io.value.write_or_invalidate(io.input.get());
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Sample>();
    let configs: Vec<SignalConfig> = serde_json::from_value(json!([
        {"id":"input", "type":"Constant", "value":1},
        {"id":"reader", "type":"Sample", "input":"input"}
    ]))
    .unwrap();
    let error = SignalGraph::from_configs(&configs, &registry)
        .unwrap_err()
        .to_string();
    for detail in ["Sample", "cycle", "Startup", "Change", "Now"] {
        assert!(error.contains(detail), "{error}");
    }
}

#[test]
fn startup_and_shared_callbacks_see_settled_inputs_across_a_word_boundary() {
    #[derive(Default)]
    struct Sample(u32);
    #[signal(name = "Sample")]
    impl Sample {
        #[on(startup)]
        fn init_value(&mut self, io: SampleIo<'_>) {
            io.value.write_or_invalidate(io.input.get());
        }
        #[on(now, change, ignore_cleanup)]
        fn sample(&mut self, io: SampleIo<'_>) {
            self.0 += 1;
            io.value.write(io.input.get().unwrap() + f64::from(self.0));
        }
    }
    #[derive(Default)]
    struct Initial;
    #[signal(name = "Initial")]
    impl Initial {
        #[on(startup)]
        fn read(&mut self, io: SampleIo<'_>) {
            io.value.write_or_invalidate(io.input.get());
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Sample>();
    registry.register_signal::<Initial>();
    for count in [28, 29, 30] {
        let mut configs: Vec<SignalConfig> = (0..count)
            .map(|i| {
                serde_json::from_value(json!({
                    "id":format!("a{i}"), "type":"Constant", "value":i
                }))
                .unwrap()
            })
            .collect();
        configs.extend(serde_json::from_value::<Vec<SignalConfig>>(json!([
            {"id":"clock", "type":"Now"},
            {"id":"numeric", "type":"Expression", "signals":["clock"], "expression":"s0"},
            {"id":"observed", "type":"Sample", "input":"numeric"},
            {"id":"result", "type":"Expression", "signals":["observed"], "expression":"s0 * 2"},
            {"id":"zconstant", "type":"Constant", "value":5},
            {"id":"zcomputed", "type":"Expression", "signals":["zconstant"], "expression":"s0 * 2"},
            {"id":"zinitial", "type":"Initial", "input":"zcomputed"}
        ])).unwrap());
        let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
        assert_eq!(graph.signal_value(&"zinitial".into()), Some(10.0.into()));
        graph.set_now_ns(10);
        assert_eq!(graph.signal_value(&"result".into()), Some(22.0.into()));
        graph.set_now_ns(20);
        assert_eq!(graph.signal_value(&"result".into()), Some(44.0.into()));
    }
}

#[test]
fn writers_on_both_sides_of_a_word_boundary_wake_near_and_far_readers() {
    #[derive(Default)]
    struct Source(u32);
    #[signal(name = "Source")]
    impl Source {
        #[on(now)]
        fn tick(&mut self, io: PulseIo<'_>) {
            self.0 += 1;
            io.value.write(self.0.into());
        }
        #[on(before_end_of_packet)]
        fn end(&mut self, io: PulseIo<'_>) {
            self.0 += 1;
            io.value.write(self.0.into());
        }
    }
    #[derive(Default)]
    struct Gated;
    #[derive(Io)]
    struct GatedIo<'a> {
        input: Input<'a, f64>,
        clock: Input<'a, f64>,
        out: Output<'a, f64>,
    }
    #[signal(name = "Gated")]
    impl Gated {
        #[on(change, while_active(clock))]
        fn read(&mut self, io: GatedIo<'_>) {
            assert!(io.clock.active());
            io.out.write_or_invalidate(io.input.get());
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Source>();
    registry.register_signal::<Gated>();
    #[derive(Default)]
    struct Seed;
    #[signal(name = "Seed")]
    impl Seed {
        #[on(startup)]
        fn start(&mut self, io: PulseIo<'_>) {
            io.value.write(1.);
        }
    }
    registry.register_signal::<Seed>();
    // The two writers occupy bits 63 and 64. Both sets of readers span two words.
    let mut configs: Vec<_> = (0..63)
        .map(|i| json!({"id":format!("a{i}"), "type":"Seed"}))
        .collect();
    configs.push(json!({"id":"b", "type":"Source"}));
    for i in 0..66 {
        let id = format!("reader{i:02}");
        configs.push(if i % 2 == 0 {
            json!({"id":id, "type":"Gated", "input":"b", "clock":"a0"})
        } else {
            json!({"id":id, "type":"Expression", "signals":["b"], "expression":"s0"})
        });
    }
    let configs: Vec<SignalConfig> = serde_json::from_value(configs.into()).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(1);
    for expected in [1., 2.] {
        if expected == 2. {
            graph.on_before_end_of_packet();
        }
        for i in 0..66 {
            let id = SignalId::from(format!("reader{i:02}"));
            assert_eq!(graph.signal_value(&id), Some(expected.into()), "{id}");
        }
    }
}
#[test]
#[should_panic(expected = "scale: default must be greater than 0")]
fn a_default_must_satisfy_its_own_limits() {
    #[derive(Params)]
    struct Scale {
        #[param(default = 0.0, gt = 0)]
        scale: f64,
    }
    #[signal(name = "Scale", params = Self)]
    impl Scale {
        #[on(startup)]
        fn start(&mut self, io: PulseIo<'_>) {
            io.value.write(self.scale);
        }
    }
    SignalRegistry::new().register_signal::<Scale>();
}

#[test]
fn macro_expansions_do_not_depend_on_local_prelude_names() {
    #[allow(dead_code)]
    enum Names {
        Option,
        Some,
        None,
        Ok,
        Result,
        Vec,
    }
    #[allow(unused_imports)]
    use Names::*;
    #[derive(Choice, Clone, Copy)]
    enum Mode {
        Price,
    }
    #[derive(Params)]
    struct Source {
        mode: Mode,
        #[param(default = 4., gt = 0.)]
        price: f64,
    }
    #[signal(name = "Source", params = Self)]
    impl Source {
        #[on(startup)]
        fn init_value(&mut self, io: PulseIo<'_>) {
            match self.mode {
                Mode::Price => io.value.write(self.price),
            }
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Source>();
    let configs: std::vec::Vec<SignalConfig> = serde_json::from_value(json!([
        {"type":"Source", "id":"x", "mode":"price"}
    ]))
    .unwrap();
    let graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    assert_eq!(
        graph.signal(&"x".into()).unwrap(),
        monte_signals::ValueRef::Number(4.)
    );
}
