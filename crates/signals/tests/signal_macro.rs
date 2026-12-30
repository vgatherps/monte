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
fn packet_end_runs_only_when_requested_and_only_once() {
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
        #[on(after_packet)]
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
    after: AfterPacket<'a>,
    #[cfg(any())]
    optional_feature: Input<'a, DisabledType>,
    extra: Option<Input<'a, f64>>,
    terms: Inputs<'a, f64>,
    sum: Output<'a, f64>,
}

#[signal(name = "Total")]
impl Total {
    #[on(change)]
    fn change(&mut self, io: TotalIo<'_>) {
        io.after.schedule();
        self.total(io);
    }

    #[on(cleanup)]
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
fn the_64th_output_wakes_local_and_later_readers() {
    #[derive(Default)]
    struct Wide;
    macro_rules! outputs {
        ($($port:ident),*) => {
            #[derive(Io)]
            struct WideIo<'a> {
                $($port: Output<'a, f64>,)*
                last: Output<'a, f64>,
            }
            #[signal(name = "Wide")]
            impl Wide {
                #[on(now)]
                fn publish(&mut self, io: WideIo<'_>) {
                    $(io.$port.write(0.);)*
                    io.last.write(42.);
                }
            }
        };
    }
    outputs!(
        a1, a2, a3, a4, a5, a6, a7, a8, a9, b1, b2, b3, b4, b5, b6, b7, b8, b9, c1, c2, c3, c4, c5,
        c6, c7, c8, c9, d1, d2, d3, d4, d5, d6, d7, d8, d9, e1, e2, e3, e4, e5, e6, e7, e8, e9, f1,
        f2, f3, f4, f5, f6, f7, f8, f9, g1, g2, g3, g4, g5, g6, g7, g8, g9
    );
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Wide>();
    let mut configs = vec![json!({"type":"Wide","id":"a"})];
    configs.extend((0..64).map(|i| {
        json!({
            "type":"Expression","id":format!("b{i:02}"),"signals":["a.last"],"expression":"s0+1"
        })
    }));
    let configs: Vec<SignalConfig> = serde_json::from_value(configs.into()).unwrap();
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_now_ns(1);
    for id in ["b00", "b63"] {
        assert_eq!(graph.signal_value(&id.into()), Some(43.0.into()));
    }
}

#[test]
fn both_writers_wake_only_the_readers_of_the_changed_output() {
    #[derive(Default)]
    struct Source;
    #[derive(Io)]
    struct SourceIo<'a> {
        now: Now<'a>,
        a: Output<'a, f64>,
        b: Output<'a, f64>,
        c: Output<'a, f64>,
        d: Output<'a, f64>,
    }
    #[signal(name = "Source")]
    impl Source {
        #[on(now)]
        fn tick(&mut self, io: SourceIo<'_>) {
            Self::publish(io, 1.);
        }
        #[on(before_end_of_packet)]
        fn end(&mut self, io: SourceIo<'_>) {
            Self::publish(io, -1.);
        }
        fn publish(io: SourceIo<'_>, sign: f64) {
            let ns = io.now.ns();
            let output = match ns % 4 {
                0 => io.a,
                1 => io.b,
                2 => io.c,
                _ => io.d,
            };
            output.write(sign * ns as f64);
        }
    }
    #[derive(Default)]
    struct Reader;
    #[derive(Io)]
    struct ReaderIo<'a> {
        input: Input<'a, f64>,
        value: Output<'a, f64>,
    }
    #[signal(name = "Reader")]
    impl Reader {
        #[on(change, cleanup)]
        fn read(&mut self, io: ReaderIo<'_>) {
            io.value.write_noeq(io.input.get().unwrap());
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<Source>();
    registry.register_signal::<Reader>();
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
    // In ID order the writers occupy bits 58/59 or 63/64.
    for pad in [58, 63] {
        for far in 0..16 {
            let mut configs: Vec<_> = (0..pad)
                .map(|i| json!({"id":format!("a{i}"), "type":"Seed"}))
                .collect();
            configs.push(json!({"id":"b", "type":"Source"}));
            configs.extend(
                (0..64).map(|i| json!({"id":format!("pad{i}"), "type":"Seed"})),
            );
            let mut readers = Vec::new();
            for (i, output) in ["a", "b", "c", "d"].into_iter().enumerate() {
                for prefix in ["near", "remote"] {
                    if prefix == "remote" && far & (1 << i) == 0 {
                        continue;
                    }
                    let id = format!("{prefix}_{output}");
                    configs.push(json!({"id":id, "type":"Reader", "input":format!("b.{output}")}));
                    readers.push((SignalId::from(id), i));
                }
            }
            let configs: Vec<SignalConfig> = serde_json::from_value(configs.into()).unwrap();
            let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
            let mut values = [None; 4];
            for ns in 1..=8 {
                let changed = (ns % 4) as usize;
                for end in [false, true] {
                    let notes = if end {
                        graph.on_before_end_of_packet()
                    } else {
                        graph.set_now_ns(ns)
                    };
                    values[changed] = Some(if end { -(ns as f64) } else { ns as f64 });
                    for (id, i) in &readers {
                        assert_eq!(
                            graph.signal_value(id),
                            values[*i].map(SignalValue::Number),
                            "{id}, pad={pad}, far={far}"
                        );
                        assert_eq!(
                            notes.iter().filter(|n| n.id == *id).count(),
                            usize::from(*i == changed),
                            "{id}, pad={pad}, far={far}"
                        );
                    }
                }
            }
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
