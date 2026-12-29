use super::test_support::{apply_book, apply_book_from_levels, assert_notification, signal_config};
use super::*;
use crate::prelude::{Input, Output, signal};
use monte_core::Side;
use monte_feed::{BookUpdate, Feed, FeedBookLevel, FeedBookUpdate};
use monte_signals_macros::Io;
use std::collections::BTreeSet;

#[test]
fn a_caught_panic_does_not_retry_the_handler_on_an_unrelated_event() {
    #[derive(Default)]
    struct FailOnce(bool);
    #[derive(Io)]
    struct PassIo<'a> {
        input: Input<'a, f64>,
        value: Output<'a, f64>,
    }
    #[signal(name = "FailOnce")]
    impl FailOnce {
        #[on(change, ignore_cleanup)]
        fn update(&mut self, io: PassIo<'_>) {
            if !std::mem::replace(&mut self.0, true) {
                panic!("first call");
            }
            io.value.write_or_invalidate(io.input.get());
        }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<FailOnce>();
    let mut configs = vec![
        signal_config("a", "Midpoint", vec![("instrument", "EX.A".into())]),
        signal_config("b", "Midpoint", vec![("instrument", "EX.B".into())]),
        signal_config(
            "fair",
            "LinearCombination",
            vec![
                ("signals", serde_json::json!(["a"])),
                ("weights", serde_json::json!([2.])),
            ],
        ),
        signal_config("reader", "FailOnce", vec![("input", "a".into())]),
        signal_config("z", "Midpoint", vec![("instrument", "EX.A".into())]),
    ];
    for i in 0..64 {
        configs.push(signal_config(
            &format!("s{i}"),
            "Constant",
            vec![("value", i.into())],
        ));
    }
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let fair = SignalId::from("fair");
    graph.configure_packet_valuations([&fair].into_iter(), std::iter::empty());
    graph.begin_packet_valuations();
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply_book(&mut graph, "EX.A", 10., 12.);
    }));
    assert!(caught.is_err());
    assert!(graph.set_now_ns(1).is_empty());
    let notes = apply_book(&mut graph, "EX.B", 20., 22.);
    assert_eq!(
        notes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
        ["b"]
    );
    assert!(!graph.is_valid(&"z".into()));
    assert!(!graph.is_valid(&"reader".into()));
    apply_book(&mut graph, "EX.A", 11., 13.);
    assert_eq!(graph.signal_value(&"reader".into()), Some(12.0.into()));
    assert_eq!(graph.signal_value(&fair), Some(24.0.into()));
}

#[test]
fn filtered_diamond_propagates_once_across_multiple_pending_words() {
    use serde_json::json;

    let mut configs = vec![signal_config(
        "mid",
        "Midpoint",
        vec![("instrument", json!("EX.A"))],
    )];
    // Each layer fills another mask word. The last signal also reads the root.
    for i in 0..=130 {
        let inputs = match i {
            0..64 => vec!["mid".to_owned()],
            64 => vec!["node:000".to_owned(), "node:063".to_owned()],
            65..130 => vec!["node:064".to_owned()],
            _ => vec!["mid".to_owned(), "node:129".to_owned()],
        };
        let expression = if inputs.len() == 2 { "s0+s1" } else { "s0" };
        configs.push(signal_config(
            &format!("node:{i:03}"),
            "Expression",
            vec![
                ("signals", json!(inputs)),
                ("expression", json!(expression)),
            ],
        ));
    }
    let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
    let last = SignalId::from("node:130");
    let mut filter = Some(graph.notification_filter(std::iter::once(&last)));
    graph.swap_notification_filter(&mut filter);
    let updates = apply_book(&mut graph, "EX.A", 10., 12.);
    assert_eq!(notification_summary(&updates), ["node:130"]);
    assert_eq!(graph.signal_value(&last), Some(33.0.into()));
    let updates = apply_book_from_levels(&mut graph, "EX.A", vec![], vec![]);
    assert_eq!(notification_summary(&updates), ["node:130"]);
}

#[test]
fn equal_zero_changes_sign_only_when_it_becomes_valid_again() {
    use serde_json::json;

    let configs = [
        signal_config("mid", "Midpoint", vec![("instrument", json!("EX.A"))]),
        signal_config(
            "zero",
            "Expression",
            vec![
                ("signals", json!(["mid"])),
                ("expression", json!("(2 - s0) * 0")),
            ],
        ),
    ];
    let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
    let zero = SignalId::from("zero");
    apply_book(&mut graph, "EX.A", 0.5, 1.5);
    let changes = apply_book(&mut graph, "EX.A", 2.5, 3.5);
    assert!(changes.iter().all(|note| note.id != zero));
    let published = graph.signal(&zero).unwrap();
    assert_eq!(published.as_f64().unwrap().to_bits(), 0.0f64.to_bits());
    apply_book_from_levels(&mut graph, "EX.A", vec![], vec![]);
    assert_eq!(graph.signal(&zero), None);
    assert_eq!(graph.signal_value(&zero), None);
    assert!(apply_book_from_levels(&mut graph, "EX.A", vec![], vec![]).is_empty());
    let changes = apply_book(&mut graph, "EX.A", 2.5, 3.5);
    assert_notification(&changes, "zero");
    let restored = graph.signal(&zero).unwrap();
    assert_eq!(restored.as_f64().unwrap().to_bits(), (-0.0f64).to_bits());
}

#[test]
fn builds_runtime_in_topological_order() {
    let runtime = sample_runtime();

    assert_eq!(
        runtime.topological_order(),
        &[
            SignalId::from("Midpoint:a"),
            SignalId::from("Midpoint:b"),
            SignalId::from("LinearCombination:fair"),
        ]
    );
}

#[test]
fn reports_subscribed_and_transitive_required_instruments() {
    let runtime = sample_runtime();
    assert_eq!(
        runtime.subscribed_instruments(),
        vec![InstrumentId::from("EX.A"), InstrumentId::from("EX.B")]
    );
    assert_eq!(
        runtime.required_instruments_for(&SignalId::from("Midpoint:a")),
        BTreeSet::from([InstrumentId::from("EX.A")])
    );
    assert_eq!(
        runtime.required_instruments_for(&SignalId::from("LinearCombination:fair")),
        BTreeSet::from([InstrumentId::from("EX.A"), InstrumentId::from("EX.B")])
    );
    assert!(
        runtime
            .required_instruments_for(&SignalId::from("Missing:x"))
            .is_empty()
    );
}

#[test]
fn builds_feed_local_book_subscriptions() {
    let mut runtime = sample_runtime();

    assert_eq!(
        runtime
            .feed_subscriptions(&InstrumentId::from("EX.A"))
            .book_update_subscribers(),
        &[SignalId::from("Midpoint:a")]
    );
    assert_eq!(
        runtime
            .feed_subscriptions(&InstrumentId::from("EX.B"))
            .book_update_subscribers(),
        &[SignalId::from("Midpoint:b")]
    );

    let unsubscribed_feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(10.0, 1.0)],
        vec![FeedBookLevel::aggregate(12.0, 1.0)],
    );
    let updates = runtime.on_book_update(&FeedBookUpdate::new(
        &unsubscribed_feed,
        BookUpdate::new(1, Side::Buy, 0.0, 0.0, 0.0),
    ));

    assert!(updates.is_empty());
    assert!(!runtime.is_valid(&SignalId::from("Midpoint:a")));
}

#[test]
fn propagates_value_and_validity_updates_to_dependent_signals() {
    let mut runtime = sample_runtime();

    let first = apply_book(&mut runtime, "EX.A", 10.0, 12.0);
    assert_notification(&first, "Midpoint:a");
    assert!(!runtime.is_valid(&SignalId::from("LinearCombination:fair")));

    let second = apply_book(&mut runtime, "EX.B", 100.0, 104.0);
    assert_notification(&second, "Midpoint:b");
    assert_notification(&second, "LinearCombination:fair");
    assert_eq!(
        runtime.signal_value(&SignalId::from("LinearCombination:fair")),
        Some(SignalValue::Number(56.5))
    );
    assert!(runtime.is_valid(&SignalId::from("LinearCombination:fair")));
}

#[test]
fn propagates_invalidation_and_clears_the_public_price() {
    let mut runtime = sample_runtime();
    apply_book(&mut runtime, "EX.A", 10.0, 12.0);
    apply_book(&mut runtime, "EX.B", 100.0, 104.0);

    let updates = apply_book_from_levels(&mut runtime, "EX.A", vec![(10.0, 1.0)], vec![]);

    assert_notification(&updates, "Midpoint:a");
    assert_notification(&updates, "LinearCombination:fair");
    assert_eq!(
        runtime.signal_value(&SignalId::from("LinearCombination:fair")),
        None
    );
}
#[test]
fn propagates_value_changes_when_validity_is_unchanged() {
    let mut runtime = sample_runtime();
    apply_book(&mut runtime, "EX.A", 10.0, 12.0);
    apply_book(&mut runtime, "EX.B", 100.0, 104.0);

    let updates = apply_book(&mut runtime, "EX.A", 12.0, 14.0);

    assert_notification(&updates, "Midpoint:a");
    assert_notification(&updates, "LinearCombination:fair");
    assert_eq!(
        runtime.signal_value(&SignalId::from("LinearCombination:fair")),
        Some(SignalValue::Number(57.5))
    );
}
#[test]
fn a_publication_wakes_readers_further_down_the_graph() {
    let configs = [
        signal_config(
            "Midpoint:a",
            "Midpoint",
            vec![("instrument", Value::String("EX.A".to_owned()))],
        ),
        signal_config(
            "LinearCombination:intermediate",
            "LinearCombination",
            vec![
                ("weights", Value::Array(vec![Value::from(1.0)])),
                (
                    "signals",
                    Value::Array(vec![Value::String("Midpoint:a".to_owned())]),
                ),
            ],
        ),
        signal_config(
            "LinearCombination:downstream",
            "LinearCombination",
            vec![
                ("weights", Value::Array(vec![Value::from(1.0)])),
                (
                    "signals",
                    Value::Array(vec![Value::String(
                        "LinearCombination:intermediate".to_owned(),
                    )]),
                ),
            ],
        ),
    ];
    let mut runtime =
        SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();

    let updates = apply_book(&mut runtime, "EX.A", 10.0, 12.0);

    assert_notification(&updates, "Midpoint:a");
    assert_notification(&updates, "LinearCombination:intermediate");
    assert_notification(&updates, "LinearCombination:downstream");
    assert_eq!(
        runtime.signal_value(&SignalId::from("LinearCombination:downstream")),
        Some(SignalValue::Number(11.0))
    );
}

#[test]
fn signal_value_callbacks_run_before_signal_validity_callbacks() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register("PhaseProbe", build_phase_probe_signal);
    let configs = [
        signal_config(
            "Midpoint:a",
            "Midpoint",
            vec![("instrument", Value::String("EX.A".to_owned()))],
        ),
        signal_config(
            "PhaseProbe:probe",
            "PhaseProbe",
            vec![(
                "signals",
                Value::Array(vec![Value::String("Midpoint:a".to_owned())]),
            )],
        ),
        signal_config(
            "LinearCombination:downstream",
            "LinearCombination",
            vec![
                ("weights", Value::Array(vec![Value::from(1.0)])),
                (
                    "signals",
                    Value::Array(vec![Value::String("PhaseProbe:probe".to_owned())]),
                ),
            ],
        ),
    ];
    let mut runtime = SignalGraph::from_configs(&configs, &registry).unwrap();

    let updates = apply_book(&mut runtime, "EX.A", 10.0, 12.0);

    assert_eq!(
        notification_summary(&updates),
        vec![
            "Midpoint:a",
            "PhaseProbe:probe",
            "LinearCombination:downstream",
        ]
    );
    assert_eq!(
        runtime.signal_value(&SignalId::from("LinearCombination:downstream")),
        Some(SignalValue::Number(11.0))
    );
}

#[test]
fn after_packet_subscribers_run_in_topological_order() {
    let mut registry = SignalRegistry::with_builtins();
    registry.register("AfterPacketProbe", build_after_packet_probe_signal);
    let configs = [
        signal_config(
            "AfterPacketProbe:root",
            "AfterPacketProbe",
            vec![("signals", Value::Array(Vec::new()))],
        ),
        signal_config(
            "AfterPacketProbe:child",
            "AfterPacketProbe",
            vec![(
                "signals",
                Value::Array(vec![Value::String("AfterPacketProbe:root".to_owned())]),
            )],
        ),
    ];
    let mut runtime = SignalGraph::from_configs(&configs, &registry).unwrap();

    let updates = runtime.on_after_packet();

    assert_eq!(
        notification_summary(&updates),
        vec!["AfterPacketProbe:root", "AfterPacketProbe:child",]
    );
    assert_eq!(
        runtime.signal_value(&SignalId::from("AfterPacketProbe:root")),
        Some(SignalValue::Number(1.0))
    );
    assert_eq!(
        runtime.signal_value(&SignalId::from("AfterPacketProbe:child")),
        Some(SignalValue::Number(2.0))
    );
}

#[test]
fn before_end_of_packet_propagates_non_eop_dependents_before_downstream_eop_subscribers() {
    let configs = [
        signal_config(
            "Constant:step",
            "Constant",
            vec![("value", Value::from(7.0))],
        ),
        signal_config(
            "Constant:snap",
            "Constant",
            vec![("value", Value::from(1.0))],
        ),
        signal_config(
            "Accumulator:acc",
            "Accumulator",
            vec![
                ("input_signal", Value::String("Constant:step".to_owned())),
                ("snap_signal", Value::String("Constant:snap".to_owned())),
            ],
        ),
        signal_config(
            "Expression:doubled",
            "Expression",
            vec![
                ("expression", Value::String("s0 * 2".to_owned())),
                (
                    "signals",
                    Value::Array(vec![Value::String("Accumulator:acc".to_owned())]),
                ),
            ],
        ),
        signal_config(
            "Aggregate:last",
            "Aggregate",
            vec![
                (
                    "input_signal",
                    Value::String("Expression:doubled".to_owned()),
                ),
                ("mode", Value::String("last".to_owned())),
            ],
        ),
    ];
    let mut runtime =
        SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();

    let first = runtime.on_before_end_of_packet();
    assert_eq!(
        notification_summary(&first),
        vec!["Accumulator:acc", "Expression:doubled", "Aggregate:last",]
    );
    assert_eq!(
        runtime.signal_value(&SignalId::from("Aggregate:last")),
        Some(SignalValue::Number(14.0))
    );

    let second = runtime.on_before_end_of_packet();
    assert_eq!(
        notification_summary(&second),
        vec!["Accumulator:acc", "Expression:doubled", "Aggregate:last",]
    );
    assert_eq!(
        runtime.signal_value(&SignalId::from("Aggregate:last")),
        Some(SignalValue::Number(28.0))
    );
}

#[test]
fn before_end_of_packet_diamond_updates_shared_non_eop_dependent_once() {
    let configs = [
        signal_config("Constant:a", "Constant", vec![("value", Value::from(10.0))]),
        signal_config("Constant:b", "Constant", vec![("value", Value::from(5.0))]),
        signal_config(
            "Constant:snap",
            "Constant",
            vec![("value", Value::from(1.0))],
        ),
        signal_config(
            "Accumulator:a",
            "Accumulator",
            vec![
                ("input_signal", Value::String("Constant:a".to_owned())),
                ("snap_signal", Value::String("Constant:snap".to_owned())),
            ],
        ),
        signal_config(
            "Accumulator:b",
            "Accumulator",
            vec![
                ("input_signal", Value::String("Constant:b".to_owned())),
                ("snap_signal", Value::String("Constant:snap".to_owned())),
            ],
        ),
        signal_config(
            "Expression:sum",
            "Expression",
            vec![
                ("expression", Value::String("s0 + s1".to_owned())),
                (
                    "signals",
                    Value::Array(vec![
                        Value::String("Accumulator:a".to_owned()),
                        Value::String("Accumulator:b".to_owned()),
                    ]),
                ),
            ],
        ),
        signal_config(
            "Aggregate:sum",
            "Aggregate",
            vec![
                ("input_signal", Value::String("Expression:sum".to_owned())),
                ("mode", Value::String("sum".to_owned())),
            ],
        ),
    ];
    let mut runtime =
        SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();

    let first = runtime.on_before_end_of_packet();
    assert_eq!(
        notification_summary(&first),
        vec![
            "Accumulator:a",
            "Accumulator:b",
            "Expression:sum",
            "Aggregate:sum",
        ]
    );
    assert_eq!(
        runtime.signal_value(&SignalId::from("Expression:sum")),
        Some(SignalValue::Number(15.0))
    );
    assert_eq!(
        runtime.signal_value(&SignalId::from("Aggregate:sum")),
        Some(SignalValue::Number(15.0))
    );

    let second = runtime.on_before_end_of_packet();
    assert_eq!(
        notification_summary(&second),
        vec![
            "Accumulator:a",
            "Accumulator:b",
            "Expression:sum",
            "Aggregate:sum",
        ]
    );
    assert_eq!(
        runtime.signal_value(&SignalId::from("Expression:sum")),
        Some(SignalValue::Number(30.0))
    );
    assert_eq!(
        runtime.signal_value(&SignalId::from("Aggregate:sum")),
        Some(SignalValue::Number(45.0))
    );
}

#[test]
fn rejects_unknown_signal_type() {
    let error = SignalGraph::from_configs(
        &[signal_config("Custom:x", "Custom", vec![])],
        &SignalRegistry::with_builtins(),
    )
    .unwrap_err();

    assert_eq!(error, BuildError::UnknownSignalType("Custom".to_owned()));
}

#[test]
fn rejects_unknown_signal_dependency() {
    let error = SignalGraph::from_configs(
        &[signal_config(
            "LinearCombination:fair",
            "LinearCombination",
            vec![
                ("weights", Value::Array(vec![Value::from(1.0)])),
                (
                    "signals",
                    Value::Array(vec![Value::String("Midpoint:missing".to_owned())]),
                ),
            ],
        )],
        &SignalRegistry::with_builtins(),
    )
    .unwrap_err();

    assert_eq!(
        error.to_string(),
        "signal LinearCombination:fair invalid field signals: unknown signal Midpoint:missing"
    );
}

#[test]
fn rejects_signal_dependency_cycle() {
    let configs = [
        signal_config(
            "LinearCombination:a",
            "LinearCombination",
            vec![
                ("weights", Value::Array(vec![Value::from(1.0)])),
                (
                    "signals",
                    Value::Array(vec![Value::String("LinearCombination:b".to_owned())]),
                ),
            ],
        ),
        signal_config(
            "LinearCombination:b",
            "LinearCombination",
            vec![
                ("weights", Value::Array(vec![Value::from(1.0)])),
                (
                    "signals",
                    Value::Array(vec![Value::String("LinearCombination:a".to_owned())]),
                ),
            ],
        ),
    ];

    let error = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap_err();

    let a = configs[0].id.clone().unwrap();
    let b = configs[1].id.clone().unwrap();
    assert_eq!(error, BuildError::DependencyCycle(vec![a.clone(), b, a]));
}

fn sample_runtime() -> SignalGraph {
    let configs = [
        signal_config(
            "Midpoint:a",
            "Midpoint",
            vec![("instrument", Value::String("EX.A".to_owned()))],
        ),
        signal_config(
            "Midpoint:b",
            "Midpoint",
            vec![("instrument", Value::String("EX.B".to_owned()))],
        ),
        signal_config(
            "LinearCombination:fair",
            "LinearCombination",
            vec![
                (
                    "weights",
                    Value::Array(vec![Value::from(0.5), Value::from(0.5)]),
                ),
                (
                    "signals",
                    Value::Array(vec![
                        Value::String("Midpoint:a".to_owned()),
                        Value::String("Midpoint:b".to_owned()),
                    ]),
                ),
            ],
        ),
    ];

    SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap()
}

#[derive(Clone, Debug)]
struct PhaseProbeSignal {
    id: SignalId,
    dependencies: Vec<SignalId>,
    value: SignalValue,
    is_valid: bool,
}

impl Signal for PhaseProbeSignal {
    fn id(&self) -> &SignalId {
        &self.id
    }

    fn dependencies(&self) -> &[SignalId] {
        &self.dependencies
    }

    fn on_signal_update(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        self.set_value(1.0)
    }

    fn on_signal_valid_update(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        self.set_value(self.value.as_f64().unwrap_or(0.0) + 10.0)
    }

    fn value(&self) -> SignalValue {
        self.value.clone()
    }

    fn is_valid(&self) -> bool {
        self.is_valid
    }
}

#[derive(Clone, Debug)]
struct AfterPacketProbeSignal {
    id: SignalId,
    dependencies: Vec<SignalId>,
    value: SignalValue,
    is_valid: bool,
}

impl Signal for AfterPacketProbeSignal {
    fn id(&self) -> &SignalId {
        &self.id
    }

    fn dependencies(&self) -> &[SignalId] {
        &self.dependencies
    }

    fn after_packet_subscribed(&self) -> bool {
        true
    }

    fn on_after_packet(&mut self, ctx: &SignalContext) -> SignalUpdate {
        let dependency_value = self
            .dependencies
            .first()
            .and_then(|dependency| ctx.number(dependency))
            .unwrap_or(0.0);
        self.set_value(dependency_value + 1.0)
    }

    fn value(&self) -> SignalValue {
        self.value.clone()
    }

    fn is_valid(&self) -> bool {
        self.is_valid
    }
}

impl AfterPacketProbeSignal {
    fn set_value(&mut self, value: f64) -> SignalUpdate {
        let old_value = self.value.clone();
        let old_validity = self.is_valid;
        self.value = SignalValue::Number(value);
        self.is_valid = true;
        SignalUpdate {
            value_dirty: old_value != self.value,
            validity_changed: old_validity != self.is_valid,
        }
    }
}

impl PhaseProbeSignal {
    fn set_value(&mut self, value: f64) -> SignalUpdate {
        let old_value = self.value.clone();
        let old_validity = self.is_valid;
        self.value = SignalValue::Number(value);
        self.is_valid = true;
        SignalUpdate {
            value_dirty: old_value != self.value,
            validity_changed: old_validity != self.is_valid,
        }
    }
}

fn build_phase_probe_signal(config: &SignalConfig) -> Result<Box<dyn Signal>, BuildError> {
    Ok(Box::new(PhaseProbeSignal {
        id: required_id(config)?,
        dependencies: required_signal_id_array_param(config, "signals")?,
        value: SignalValue::default(),
        is_valid: false,
    }))
}

fn build_after_packet_probe_signal(config: &SignalConfig) -> Result<Box<dyn Signal>, BuildError> {
    Ok(Box::new(AfterPacketProbeSignal {
        id: required_id(config)?,
        dependencies: required_signal_id_array_param(config, "signals")?,
        value: SignalValue::default(),
        is_valid: false,
    }))
}

fn notification_summary(notifications: &[SignalNotification]) -> Vec<&str> {
    notifications.iter().map(|n| n.id.as_str()).collect()
}

#[test]
fn custom_signal_types_build_from_config() {
    #[derive(Default)]
    struct CustomSignal;
    #[derive(Io)]
    struct CustomIo<'a> { value: Output<'a, f64> }
    #[signal(name = "PrivateAlpha")]
    impl CustomSignal {
        #[on(startup)]
        fn start(&mut self, io: CustomIo<'_>) { io.value.write(42.0); }
    }
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<CustomSignal>();

    let json = r#"{
        "samplers": [],
        "signals": [{"id": "PrivateAlpha:0123456789abcdef", "type": "PrivateAlpha"}],
        "output_signals": ["PrivateAlpha:0123456789abcdef"]
    }"#;
    let parsed = monte_config::SignalSamplingConfig::from_json(json).unwrap();
    let graph = SignalGraph::from_configs(&parsed.signals, &registry).unwrap();
    assert_eq!(
        graph.signal_value(&SignalId::from("PrivateAlpha:0123456789abcdef")),
        Some(SignalValue::Number(42.0))
    );
}

#[test]
fn trade_handlers_price_the_book_after_trade_impact() {
    use crate::prelude::{BookPricing, Params};
    use monte_feed::TradeUpdate;

    #[derive(Params)]
    struct TradeAsk {
        instrument: InstrumentId,
        #[param(default = false)]
        exclude: bool,
    }
    #[derive(Io)]
    struct TradeAskIo<'a> { pricing: BookPricing<'a>, ask: Output<'a, f64> }
    #[signal(name = "TradeAsk", params = Self)]
    impl TradeAsk {
        #[on(trade(instrument))]
        fn trade(&mut self, io: TradeAskIo<'_>, event: &FeedTradeUpdate<'_>) {
            io.ask.write_or_invalidate(io.pricing.excluding_own_orders(self.exclude)
                .price_for_size(event.feed, Side::Sell, 1., true, None));
        }
    }

    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<TradeAsk>();
    let configs = [
        signal_config("prices", "SidePriceForSize", vec![("side", "ask".into()), ("instrument", "EX.A".into()), ("target_qty", 1.into())]),
        signal_config("trade", "TradeAsk", vec![("instrument", "EX.A".into())]),
        signal_config("others", "SidePriceForSize", vec![("side", "ask".into()), ("instrument", "EX.A".into()), ("target_qty", 1.into()), ("exclude_own_orders", true.into())]),
        signal_config("trade_others", "TradeAsk", vec![("instrument", "EX.A".into()), ("exclude", true.into())]),
    ];
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(9., 2.)],
        vec![FeedBookLevel::aggregate(10., 1.), FeedBookLevel::aggregate(11., 2.)],
    );
    graph.apply_feed_subscriptions(&mut feed);
    graph.set_own_resting_orders(&"EX.A".into(), crate::OwnRestingOrders::from_orders([(Side::Buy, 9., 1.)]), Some(&feed));
    graph.on_multi_level_book_update(&FeedMultiLevelBookUpdate::snapshot(&feed, 1));
    for id in ["prices", "others"] { assert_eq!(graph.signal_value(&id.into()), Some(10.0.into())); }
    let trade = TradeUpdate::new(2, Side::Buy, 10., 1.);
    assert!(feed.apply_trade_impact(&trade));
    graph.on_trade_update(&FeedTradeUpdate::new(&feed, trade));
    for id in ["trade", "trade_others"] { assert_eq!(graph.signal_value(&id.into()), Some(11.0.into())); }
}

#[test]
fn silent_feed_updates_can_request_one_cleanup_per_packet() {
    struct Probe {
        id: SignalId,
        instrument: InstrumentId,
        pending: bool,
        calls: usize,
    }

    impl Signal for Probe {
        fn id(&self) -> &SignalId {
            &self.id
        }
        fn dependencies(&self) -> &[SignalId] {
            &[]
        }
        fn book_update_subscriptions(&self) -> &[InstrumentId] {
            std::slice::from_ref(&self.instrument)
        }
        fn after_packet_subscribed(&self) -> bool {
            true
        }
        fn after_packet_only_when_updated(&self) -> bool {
            true
        }
        fn needs_after_packet_cleanup(&self) -> bool {
            self.pending
        }
        fn on_book_update(&mut self, _: &SignalContext, event: &FeedBookUpdate) -> SignalUpdate {
            self.pending = event.is_synthetic;
            SignalUpdate::none()
        }
        fn on_after_packet(&mut self, _: &SignalContext) -> SignalUpdate {
            self.pending = false;
            self.calls += 1;
            SignalUpdate {
                value_dirty: true,
                validity_changed: false,
            }
        }
        fn value(&self) -> SignalValue {
            SignalValue::Number(self.calls as f64)
        }
        fn is_valid(&self) -> bool {
            true
        }
    }

    let mut registry = SignalRegistry::with_builtins();
    registry.register("Probe", |config| {
        Ok(Box::new(Probe {
            id: required_id(config)?,
            instrument: InstrumentId::from("EX.A"),
            pending: false,
            calls: 0,
        }))
    });
    let configs = [signal_config("Probe:a", "Probe", vec![])];
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    let mut feed = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut feed);
    // A second graph must resolve the same subscriptions by ID.
    let mut other = SignalGraph::from_configs(&configs, &registry).unwrap();
    for graph in [&mut graph, &mut other] {
        let ordinary = FeedBookUpdate::new(&feed, BookUpdate::new(1, Side::Buy, 99.0, 0.0, 1.0));
        assert!(graph.on_book_update(&ordinary).is_empty());
        assert!(graph.on_after_packet().is_empty());
        for ts in [2, 3] {
            assert!(
                graph
                    .on_book_update(&FeedBookUpdate::synthetic(&feed, ts))
                    .is_empty()
            );
        }
        assert_eq!(graph.on_after_packet().len(), 1);
        assert!(graph.on_after_packet().is_empty());
        assert_eq!(
            graph.signal_value(&SignalId::from("Probe:a")),
            Some(SignalValue::Number(1.0))
        );
    }
}

#[test]
fn after_packet_only_when_updated_runs_when_dirtied_by_dependency_propagation() {
    struct DepResetImpulse {
        id: SignalId,
        deps: Vec<SignalId>,
        value: f64,
        after_packet_calls: usize,
    }

    impl Signal for DepResetImpulse {
        fn id(&self) -> &SignalId {
            &self.id
        }
        fn dependencies(&self) -> &[SignalId] {
            &self.deps
        }
        fn after_packet_subscribed(&self) -> bool {
            true
        }
        fn after_packet_only_when_updated(&self) -> bool {
            true
        }
        fn on_signal_update(&mut self, ctx: &SignalContext) -> SignalUpdate {
            if let Some(SignalValue::Number(v)) = ctx.snapshot(&self.deps[0]).map(|s| &s.value) {
                self.value = *v;
                return SignalUpdate {
                    value_dirty: true,
                    validity_changed: false,
                };
            }
            SignalUpdate::none()
        }
        fn on_after_packet(&mut self, _ctx: &SignalContext) -> SignalUpdate {
            self.after_packet_calls += 1;
            self.value = 0.0;
            SignalUpdate {
                value_dirty: true,
                validity_changed: false,
            }
        }
        fn value(&self) -> SignalValue {
            SignalValue::Number(self.value)
        }
        fn is_valid(&self) -> bool {
            true
        }
    }

    let mut registry = SignalRegistry::with_builtins();
    registry.register("DepResetImpulse", |config| {
        Ok(Box::new(DepResetImpulse {
            id: required_id(config)?,
            deps: required_signal_id_array_param(config, "signals")?,
            value: 0.0,
            after_packet_calls: 0,
        }))
    });

    let mut mid_params = serde_json::Map::new();
    mid_params.insert("instrument".to_owned(), serde_json::json!("EX.A"));
    let mut dep_params = serde_json::Map::new();
    dep_params.insert("signals".to_owned(), serde_json::json!(["mid"]));
    let configs = vec![
        SignalConfig {
            id: Some(SignalId::from("mid")),
            signal_type: Some("Midpoint".to_owned()),
            params: mid_params,
        },
        SignalConfig {
            id: Some(SignalId::from("dep_imp")),
            signal_type: Some("DepResetImpulse".to_owned()),
            params: dep_params,
        },
    ];
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    test_support::apply_book(&mut graph, "EX.A", 99.0, 101.0);
    assert_eq!(
        graph.signal_value(&SignalId::from("dep_imp")),
        Some(SignalValue::Number(100.0))
    );
    let after = graph.on_after_packet();
    assert!(
        after.iter().any(|n| n.id == SignalId::from("dep_imp")),
        "expected dep_imp to reset in on_after_packet after dependency update"
    );
    assert_eq!(
        graph.signal_value(&SignalId::from("dep_imp")),
        Some(SignalValue::Number(0.0))
    );
}

#[test]
fn feed_subscriptions_from_another_graph_fall_back_safely_by_signal_id() {
    let mut params_a = serde_json::Map::new();
    params_a.insert("instrument".to_owned(), serde_json::json!("EX.A"));
    let configs_a = vec![
        SignalConfig {
            id: Some(SignalId::from("c1")),
            signal_type: Some("Constant".to_owned()),
            params: serde_json::Map::from_iter([("value".to_owned(), serde_json::json!(1.0))]),
        },
        SignalConfig {
            id: Some(SignalId::from("c2")),
            signal_type: Some("Constant".to_owned()),
            params: serde_json::Map::from_iter([("value".to_owned(), serde_json::json!(2.0))]),
        },
        SignalConfig {
            id: Some(SignalId::from("mid")),
            signal_type: Some("Midpoint".to_owned()),
            params: params_a.clone(),
        },
    ];
    // Graph B has fewer signals so Graph A's index (2) would be out of bounds if reused blindly.
    let configs_b = vec![SignalConfig {
        id: Some(SignalId::from("mid")),
        signal_type: Some("Midpoint".to_owned()),
        params: params_a,
    }];
    let registry = SignalRegistry::with_builtins();
    let graph_a = SignalGraph::from_configs(&configs_a, &registry).unwrap();
    let mut graph_b = SignalGraph::from_configs(&configs_b, &registry).unwrap();

    let mut feed = Feed::from_levels(
        "EX.A",
        vec![FeedBookLevel::aggregate(99.0, 1.0)],
        vec![FeedBookLevel::aggregate(101.0, 1.0)],
    );
    graph_a.apply_feed_subscriptions(&mut feed);
    let notifications = graph_b.on_book_update(&FeedBookUpdate::new(
        &feed,
        BookUpdate::new(1, Side::Buy, 99.0, 0.0, 1.0),
    ));
    assert!(notifications.iter().any(|n| n.id == SignalId::from("mid")));
    assert_eq!(
        graph_b.signal_value(&SignalId::from("mid")),
        Some(SignalValue::Number(100.0))
    );
}

#[test]
fn notification_filter_keeps_dependency_updates_and_restores_full_output() {
    let mut graph = sample_runtime();
    let fair = SignalId::from("LinearCombination:fair");
    let mut filter = Some(graph.notification_filter(std::iter::once(&fair)));
    graph.swap_notification_filter(&mut filter);
    let first = apply_book(&mut graph, "EX.A", 10.0, 12.0);
    assert!(first.iter().all(|note| note.id == fair));
    let second = apply_book(&mut graph, "EX.B", 100.0, 104.0);
    assert!(second.iter().all(|note| note.id == fair));
    assert_notification(&second, "LinearCombination:fair");
    assert_eq!(graph.signal_value(&fair), Some(SignalValue::Number(56.5)));

    let invalid = apply_book_from_levels(&mut graph, "EX.A", vec![(10.0, 1.0)], vec![]);
    assert_notification(&invalid, "LinearCombination:fair");
    assert!(invalid.iter().all(|note| note.id == fair));

    graph.swap_notification_filter(&mut filter);
    let restored = apply_book(&mut graph, "EX.A", 12.0, 14.0);
    assert_notification(&restored, "Midpoint:a");
    assert_notification(&restored, "LinearCombination:fair");
}

#[cfg(feature = "profiling")]
#[test]
fn profiling_counts_distinct_called_packets_across_multiple_callbacks_in_one_packet() {
    struct DepResetProbe {
        id: SignalId,
        deps: Vec<SignalId>,
        value: f64,
    }

    impl Signal for DepResetProbe {
        fn id(&self) -> &SignalId {
            &self.id
        }
        fn dependencies(&self) -> &[SignalId] {
            &self.deps
        }
        fn after_packet_subscribed(&self) -> bool {
            true
        }
        fn after_packet_only_when_updated(&self) -> bool {
            true
        }
        fn on_signal_update(&mut self, ctx: &SignalContext) -> SignalUpdate {
            if let Some(SignalValue::Number(v)) = ctx.snapshot(&self.deps[0]).map(|s| &s.value) {
                self.value = *v;
                return SignalUpdate {
                    value_dirty: true,
                    validity_changed: false,
                };
            }
            SignalUpdate::none()
        }
        fn on_after_packet(&mut self, _ctx: &SignalContext) -> SignalUpdate {
            self.value = 0.0;
            SignalUpdate {
                value_dirty: true,
                validity_changed: false,
            }
        }
        fn value(&self) -> SignalValue {
            SignalValue::Number(self.value)
        }
        fn is_valid(&self) -> bool {
            true
        }
    }

    let mut registry = SignalRegistry::with_builtins();
    registry.register("DepResetProbe", |config| {
        Ok(Box::new(DepResetProbe {
            id: required_id(config)?,
            deps: required_signal_id_array_param(config, "signals")?,
            value: 0.0,
        }))
    });

    let configs = vec![
        signal_config(
            "mid",
            "Midpoint",
            vec![("instrument", Value::String("EX.A".to_owned()))],
        ),
        signal_config(
            "dep_probe",
            "DepResetProbe",
            vec![("signals", serde_json::json!(["mid"]))],
        ),
    ];
    let mut graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    graph.set_profiling_enabled(true);

    // Packet 1: two book updates + on_after_packet should count as 1 distinct packet.
    apply_book(&mut graph, "EX.A", 99.0, 101.0);
    apply_book(&mut graph, "EX.A", 100.0, 102.0);
    let _ = graph.on_after_packet();

    let mid_id = SignalId::from("mid");
    let dep_id = SignalId::from("dep_probe");
    let mid_prof = &graph.profile().signals[&mid_id];
    let dep_prof = &graph.profile().signals[&dep_id];
    assert_eq!(mid_prof.feed_callbacks.count, 2);
    assert_eq!(mid_prof.called_packets, 1);
    assert_eq!(dep_prof.signal_updates.count, 2);
    assert_eq!(dep_prof.after_packet_callbacks.count, 1);
    assert_eq!(dep_prof.called_packets, 1);

    // Empty packet (early-return on_after_packet) advances packet boundary without calling signals.
    let _ = graph.on_after_packet();
    assert_eq!(graph.profile().signals[&mid_id].called_packets, 1);
    assert_eq!(graph.profile().signals[&dep_id].called_packets, 1);

    // Packet 3: new book update + on_after_packet increments called_packets to 2.
    apply_book(&mut graph, "EX.A", 101.0, 103.0);
    let _ = graph.on_after_packet();
    assert_eq!(graph.profile().signals[&mid_id].feed_callbacks.count, 3);
    assert_eq!(graph.profile().signals[&mid_id].called_packets, 2);
    assert_eq!(graph.profile().signals[&dep_id].called_packets, 2);
}

#[cfg(feature = "profiling")]
struct TimeClockProbe {
    id: SignalId,
    interval_ns: u64,
    ticks: f64,
}

#[cfg(feature = "profiling")]
impl Signal for TimeClockProbe {
    fn id(&self) -> &SignalId {
        &self.id
    }
    fn dependencies(&self) -> &[SignalId] {
        &[]
    }
    fn time_clock_interval_ns(&self) -> Option<u64> {
        Some(self.interval_ns)
    }
    fn on_time_clock(&mut self, _ctx: &SignalContext) -> SignalUpdate {
        self.ticks += 1.0;
        SignalUpdate {
            value_dirty: true,
            validity_changed: false,
        }
    }
    fn value(&self) -> SignalValue {
        SignalValue::Number(self.ticks)
    }
    fn is_valid(&self) -> bool {
        true
    }
}

#[cfg(feature = "profiling")]
fn time_clock_probe_registry() -> SignalRegistry {
    let mut registry = SignalRegistry::with_builtins();
    registry.register("TimeClockProbe", |config| {
        Ok(Box::new(TimeClockProbe {
            id: required_id(config)?,
            interval_ns: 1_000_000_000,
            ticks: 0.0,
        }))
    });
    registry
}

#[cfg(feature = "profiling")]
#[test]
fn profiling_records_time_clock_callbacks_without_inflating_called_packets() {
    let configs = vec![signal_config("clock_probe", "TimeClockProbe", vec![])];
    let mut graph = SignalGraph::from_configs(&configs, &time_clock_probe_registry()).unwrap();
    graph.set_profiling_enabled(true);

    // Non-matching interval must not record a callback.
    let _ = graph.on_time_clock(1_000_000_000, &[500_000_000]);
    assert_eq!(graph.profile().time_clock_callbacks.count, 0);
    assert!(
        !graph
            .profile()
            .signals
            .contains_key(&SignalId::from("clock_probe"))
    );

    // Matching interval records time_clock_callbacks without incrementing called_packets.
    let _ = graph.on_time_clock(2_000_000_000, &[1_000_000_000]);
    let _ = graph.on_time_clock(3_000_000_000, &[1_000_000_000]);
    let prof = &graph.profile().signals[&SignalId::from("clock_probe")];
    assert_eq!(graph.profile().time_clock_callbacks.count, 2);
    assert_eq!(prof.time_clock_callbacks.count, 2);
    assert_eq!(prof.called_packets, 0);
}

#[cfg(feature = "profiling")]
#[test]
fn profiling_counts_candles_but_not_clock_ticks_for_a_clock_dependent() {
    const INTERVAL_NS: u64 = 1_000_000_000;
    let configs = vec![
        signal_config("clock_probe", "TimeClockProbe", vec![]),
        signal_config(
            "mid",
            "Midpoint",
            vec![("instrument", Value::String("EX.A".to_owned()))],
        ),
        signal_config(
            "sum",
            "LinearCombination",
            vec![
                ("signals", serde_json::json!(["clock_probe", "mid"])),
                ("weights", serde_json::json!([1, 1])),
            ],
        ),
    ];
    let new_graph = || {
        let mut graph = SignalGraph::from_configs(&configs, &time_clock_probe_registry()).unwrap();
        graph.set_profiling_enabled(true);
        graph
    };
    let sum = SignalId::from("sum");

    // Clock ticks update the dependent without counting as packets.
    let mut graph = new_graph();
    for tick in 1..=3 {
        let _ = graph.on_time_clock(tick * INTERVAL_NS, &[INTERVAL_NS]);
        let _ = graph.on_after_packet();
    }
    assert_eq!(graph.profile().signals[&sum].signal_updates.count, 3);
    assert_eq!(graph.profile().signals[&sum].called_packets, 0);

    // A packet after a tick counts again.
    apply_book(&mut graph, "EX.A", 99.0, 101.0);
    let _ = graph.on_after_packet();
    assert_eq!(graph.profile().signals[&sum].called_packets, 1);

    // A candle and its clock pulse are one packet.
    let mut graph = new_graph();
    let instrument = monte_core::InstrumentId::from("EX.A");
    for bar in 0..3 {
        let candle = monte_core::Candle {
            start_ns: bar * INTERVAL_NS,
            open: 100.0,
            high: 100.0,
            low: 100.0,
            close: 100.0,
            volume: 1.0,
        };
        let _ = graph.on_candle(&instrument, &candle);
        let _ = graph.on_time_clock((bar + 1) * INTERVAL_NS, &[INTERVAL_NS]);
        let _ = graph.on_after_candle();
    }
    assert_eq!(graph.profile().signals[&sum].signal_updates.count, 3);
    assert_eq!(graph.profile().signals[&sum].called_packets, 3);
}

#[test]
fn signals_declare_the_type_they_publish_and_pass_through_inputs_types() {
    let string = |value: &str| Value::String(value.to_owned());
    let copy = |id: &str, kind: &str, input: &str| {
        signal_config(id, kind, vec![("input_signal", string(input))])
    };
    let mut graph = SignalGraph::from_configs(
        &[
            signal_config(
                "Constant:one",
                "Constant",
                vec![("value", Value::from(1.0))],
            ),
            signal_config("Now:n", "Now", vec![]),
            signal_config("chain", "Blockchain", vec![("instrument", string("EX.A"))]),
            signal_config(
                "trades",
                "AggressorTrade",
                vec![("instrument", string("EX.A"))],
            ),
            copy("PreviousPacket:number", "PreviousPacket", "Constant:one"),
            copy("PreviousPacket:a", "PreviousPacketText", "Hold:hash"),
            signal_config(
                "Hold:hash",
                "HoldText",
                vec![
                    ("input_signal", string("chain.transaction_hash")),
                    ("update_signal", string("Constant:one")),
                ],
            ),
            copy("PreviousPacket:now", "PreviousPacketInteger", "Now:n"),
        ],
        &SignalRegistry::with_builtins(),
    )
    .unwrap();
    for (id, expected) in [
        ("Constant:one", ValueType::Number),
        ("Now:n", ValueType::Integer),
        ("chain.block_number", ValueType::Integer),
        ("chain.transaction_hash", ValueType::Text),
        ("trades.count", ValueType::Number),
        ("trades.aggressor_key", ValueType::Text),
        ("PreviousPacket:number", ValueType::Number),
        ("PreviousPacket:a", ValueType::Text),
        ("Hold:hash", ValueType::Text),
        ("PreviousPacket:now", ValueType::Integer),
    ] {
        let index = graph.signal_index(&SignalId::from(id)).unwrap();
        assert_eq!(
            graph.signal_value_type_by_index(index),
            Some(expected),
            "{id}"
        );
    }

    let mut feed = Feed::new("EX.A");
    graph.apply_feed_subscriptions(&mut feed);
    let held = SignalId::from("Hold:hash");
    let previous = SignalId::from("PreviousPacket:a");
    for (i, hash) in ["0xabc", "0xdef"].into_iter().enumerate() {
        let update = BookUpdate::new(i as u64 + 1, Side::Buy, 9.0, i as f64, i as f64 + 1.0)
            .with_blockchain_attrs(
                monte_feed::BlockchainAttrs::new(10, 1, 1).with_transaction_hash(hash),
            );
        feed.apply_book_update(&update);
        graph.on_book_update(&FeedBookUpdate::new(&feed, update));
        assert_eq!(
            graph.signal_value(&held),
            Some(SignalValue::Text(hash.into()))
        );
        graph.on_before_end_of_packet();
        if i == 0 {
            assert!(!graph.is_valid(&previous));
        } else {
            assert_eq!(
                graph.signal_value(&previous),
                Some(SignalValue::Text("0xabc".into()))
            );
        }
        graph.on_after_packet();
        assert_eq!(
            graph.signal_value(&previous),
            Some(SignalValue::Text(hash.into()))
        );
    }
}

#[test]
fn blank_ids_are_rejected_before_initialization() {
    for id in ["", "  ", "\t"] {
        let config = signal_config(id, "Constant", vec![]);
        let err =
            SignalGraph::from_configs(&[config], &SignalRegistry::with_builtins()).unwrap_err();
        assert!(matches!(err, BuildError::InvalidField { field, .. } if field == "id"));
    }
}

#[test]
fn matching_names_do_not_make_distinct_rust_values_compatible() {
    struct A;
    struct B;
    impl author::Value for A {
        const NAME: &'static str = "Token";
    }
    impl author::Value for B {
        const NAME: &'static str = "Token";
    }
    #[derive(Default)]
    struct Source;
    #[derive(Io)]
    struct SourceIo<'a> {
        out: Output<'a, A>,
    }
    #[signal(name = "Source")]
    impl Source {
        #[on(now)]
        fn publish(&mut self, io: SourceIo<'_>) {
            io.out.write_noeq(A);
        }
    }
    #[derive(Default)]
    struct Reader;
    #[derive(Io)]
    struct ReaderIo<'a> {
        input: Input<'a, B>,
        out: Output<'a, f64>,
    }
    #[signal(name = "Reader")]
    impl Reader {
        #[on(change, cleanup)]
        fn read(&mut self, io: ReaderIo<'_>) {
            io.out.write(if io.input.is_valid() { 1. } else { 0. });
        }
    }
    let mut registry = SignalRegistry::new();
    registry.register_signal::<Source>();
    // Exercise the wiring check independently of the Python name collision check.
    registry.custom_types.clear();
    registry.register_signal::<Reader>();
    let configs = [
        signal_config("a", "Source", vec![]),
        signal_config("b", "Reader", vec![("input", "a".into())]),
    ];
    let err = SignalGraph::from_configs(&configs, &registry).unwrap_err();
    assert!(matches!(err, BuildError::InvalidField { field, .. } if field == "input"));
}

#[test]
fn numeric_readers_reject_held_text() {
    let mut configs: Vec<SignalConfig> = serde_json::from_value(serde_json::json!([
        {"id":"chain", "type":"Blockchain", "instrument":"EX.A"},
        {"id":"one", "type":"Constant", "value":1},
        {"id":"held", "type":"Hold", "input_signal":"chain.transaction_hash", "update_signal":"one"},
        {"id":"value", "type":"Expression", "expression":"s0", "signals":["held"]}
    ])).unwrap();
    let error = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "signal held invalid field input_signal: needs number, but chain.transaction_hash outputs text"
    );
    configs[2].signal_type = Some("HoldText".into());
    let error = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "signal value invalid field signals: needs number, but held outputs text"
    );
}
