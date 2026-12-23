use super::*;
use monte_feed::ScalarUpdate;
use proptest::prelude::*;
use serde_json::json;
use std::cell::RefCell;
use test_support::{apply_book, signal_config};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Callback {
    Now,
    Book,
    Scalar,
    Before,
    After,
    AfterCandle,
    Clock,
    Cleanup,
    ValueChange,
    Validity,
    AfterChange,
}
use Callback::*;

const BOOK: u16 = 1;
const SCALAR: u16 = 2;
const NOW: u16 = 4;
const BEFORE: u16 = 8;
const ALWAYS: u16 = 16;
const ON_UPDATE: u16 = 32;
const REQUEST_CLEANUP: u16 = 64;
const CLOCK: u16 = 128;
const INIT_VALID: u16 = 256;

#[derive(Clone, Debug)]
struct Script {
    flags: u16,
    responses: u64,
    number: f64,
    valid: bool,
}

impl Script {
    fn new(flags: u16, responses: u64) -> Self {
        Self {
            flags,
            responses,
            number: -0.0,
            valid: flags & INIT_VALID != 0,
        }
    }

    fn respond(&mut self) -> SignalUpdate {
        let update = SignalUpdate {
            value_dirty: self.responses & 1 != 0,
            validity_changed: self.responses & 2 != 0,
        };
        self.responses = self.responses.rotate_right(2);
        if update.value_dirty {
            self.number += 1.0;
        }
        self.valid ^= update.validity_changed;
        update
    }

    fn bits(&self) -> (u64, bool) {
        (self.number.to_bits(), self.valid)
    }
}

#[derive(Debug, PartialEq)]
struct Call {
    index: usize,
    callback: Callback,
    now: u64,
    feed: u64,
    propagation: u64,
    own: (u64, bool),
    inputs: Vec<((u64, bool), Option<u64>)>,
}

thread_local! {
    static CALLS: RefCell<Vec<Call>> = const { RefCell::new(Vec::new()) };
}

fn bits(snapshot: &SignalSnapshot) -> (u64, bool) {
    (
        snapshot.value.as_f64().unwrap().to_bits(),
        snapshot.is_valid,
    )
}

struct Probe {
    id: SignalId,
    parents: Vec<SignalId>,
    inputs: Vec<Dependency>,
    instrument: InstrumentId,
    script: Script,
}

impl Probe {
    fn build(config: &SignalConfig) -> Result<Box<dyn Signal>, BuildError> {
        let parents = required_signal_id_array_param(config, "parents")?;
        Ok(Box::new(Self {
            id: required_id(config)?,
            inputs: parents.iter().cloned().map(Dependency::new).collect(),
            parents,
            instrument: "EX.A".into(),
            script: Script::new(
                config.params["flags"].as_u64().unwrap() as u16,
                config.params["responses"].as_u64().unwrap(),
            ),
        }))
    }

    fn call(&mut self, callback: Callback, ctx: &SignalContext) -> SignalUpdate {
        CALLS.with_borrow_mut(|calls| {
            calls.push(Call {
                index: ctx.signal_index(&self.id).unwrap(),
                callback,
                now: ctx.now_ns(),
                feed: ctx.feed_event_id(),
                propagation: ctx.propagation_id(),
                own: bits(ctx.snapshot(&self.id).unwrap()),
                inputs: self
                    .inputs
                    .iter()
                    .map(|input| {
                        (
                            bits(ctx.dependency_snapshot(input)),
                            ctx.valid_finite_number(input).map(f64::to_bits),
                        )
                    })
                    .collect(),
            })
        });
        self.script.respond()
    }
}

impl Signal for Probe {
    fn id(&self) -> &SignalId {
        &self.id
    }
    fn dependencies(&self) -> &[SignalId] {
        &self.parents
    }
    fn resolve_dependencies(&mut self, ctx: &SignalContext) {
        for input in &mut self.inputs {
            input.resolve(ctx);
        }
    }
    fn value(&self) -> SignalValue {
        SignalValue::Number(self.script.number)
    }
    fn is_valid(&self) -> bool {
        self.script.valid
    }
    fn book_update_subscriptions(&self) -> &[InstrumentId] {
        if self.script.flags & BOOK != 0 {
            std::slice::from_ref(&self.instrument)
        } else {
            &[]
        }
    }
    fn scalar_update_subscriptions(&self) -> &[InstrumentId] {
        if self.script.flags & SCALAR != 0 {
            std::slice::from_ref(&self.instrument)
        } else {
            &[]
        }
    }
    fn now_subscribed(&self) -> bool {
        self.script.flags & NOW != 0
    }
    fn before_end_of_packet_subscribed(&self) -> bool {
        self.script.flags & BEFORE != 0
    }
    fn after_packet_subscribed(&self) -> bool {
        self.script.flags & (ALWAYS | ON_UPDATE) != 0
    }
    fn after_packet_only_when_updated(&self) -> bool {
        self.script.flags & ON_UPDATE != 0
    }
    fn needs_after_packet_cleanup(&self) -> bool {
        self.script.flags & REQUEST_CLEANUP != 0
    }
    fn time_clock_interval_ns(&self) -> Option<u64> {
        (self.script.flags & CLOCK != 0).then_some(10)
    }
    fn on_book_update(&mut self, ctx: &SignalContext, _: &FeedBookUpdate) -> SignalUpdate {
        self.call(Book, ctx)
    }
    fn on_scalar_update(&mut self, ctx: &SignalContext, _: &FeedScalarUpdate) -> SignalUpdate {
        self.call(Scalar, ctx)
    }
    fn on_now_changed(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.call(Now, ctx)
    }
    fn on_before_end_of_packet(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.call(Before, ctx)
    }
    fn on_after_packet(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.call(After, ctx)
    }
    fn on_time_clock(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.call(Clock, ctx)
    }
    fn on_time_clock_cleanup(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.call(Cleanup, ctx)
    }
    fn on_signal_update(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.call(ValueChange, ctx)
    }
    fn on_signal_valid_update(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.call(Validity, ctx)
    }
    fn on_after_packet_signal_changed(&mut self, ctx: &SignalContext) -> SignalUpdate {
        self.call(AfterChange, ctx)
    }
}

#[derive(Default)]
struct Reference {
    scripts: Vec<Script>,
    parents: Vec<Vec<usize>>,
    children: Vec<Vec<usize>>,
    values: BTreeSet<usize>,
    validities: BTreeSet<usize>,
    dirty: BTreeSet<usize>,
    now: u64,
    feed: u64,
    propagation: u64,
    calls: Vec<Call>,
    notes: Vec<SignalNotification>,
}

// Zero-padded IDs put the generated DAG in index order even for unrelated nodes.
fn id(i: usize) -> String {
    format!("probe:{i:03}")
}

impl Reference {
    fn record(&mut self, i: usize, callback: Callback) -> SignalUpdate {
        self.calls.push(Call {
            index: i,
            callback,
            now: self.now,
            feed: self.feed,
            propagation: self.propagation,
            own: self.scripts[i].bits(),
            inputs: self.parents[i]
                .iter()
                .map(|&p| {
                    let input = self.scripts[p].bits();
                    (input, input.1.then_some(input.0))
                })
                .collect(),
        });
        let update = self.scripts[i].respond();
        if update.has_changes() {
            self.notes.push(SignalNotification {
                id: id(i).as_str().into(),
                update,
            });
        }
        update
    }

    fn call(&mut self, i: usize, callback: Callback) {
        let update = self.record(i, callback);
        let flags = self.scripts[i].flags;
        let cleanup = matches!(callback, Book | Scalar) && flags & REQUEST_CLEANUP != 0;
        if flags & ON_UPDATE != 0 && (cleanup || update.has_changes()) {
            self.dirty.insert(i);
        }
        if update.value_dirty {
            self.values.extend(&self.children[i]);
        }
        if update.validity_changed {
            self.validities.extend(&self.children[i]);
        }
    }

    fn call_after_packet(&mut self, i: usize, callback: Callback) {
        if self.record(i, callback).has_changes() {
            self.values.extend(&self.children[i]);
        }
    }

    // Scan every node once. Before EOP, settle each subscriber just before calling it.
    fn propagate(&mut self, before: bool) {
        let mut started = false;
        for i in 0..self.scripts.len() {
            let value = self.values.remove(&i);
            let validity = self.validities.remove(&i);
            if (value || validity) && !started {
                self.propagation += 1;
                started = true;
            }
            if value {
                self.call(i, ValueChange);
            }
            if validity {
                self.call(i, Validity);
            }
            if before && self.scripts[i].flags & BEFORE != 0 {
                self.call(i, Before);
            }
        }
    }

    fn run(&mut self, callback: Callback, now: u64) {
        let subscribers = match callback {
            Now if self.now == now => return,
            Now => {
                self.now = now;
                NOW
            }
            Book => BOOK,
            Scalar => SCALAR,
            Clock | Cleanup => CLOCK,
            Before => return self.propagate(true),
            After | AfterCandle => {
                for i in 0..self.scripts.len() {
                    if self.scripts[i].flags & (ALWAYS | ON_UPDATE) == ALWAYS
                        || self.dirty.remove(&i)
                    {
                        self.call_after_packet(i, After);
                    }
                }
                if callback == AfterCandle {
                    for i in 0..self.scripts.len() {
                        if self.scripts[i].flags & CLOCK != 0 {
                            self.call_after_packet(i, Cleanup);
                        }
                    }
                }
                while let Some(i) = self.values.pop_first() {
                    self.call_after_packet(i, AfterChange);
                }
                return;
            }
            _ => unreachable!(),
        };
        if matches!(callback, Book | Scalar)
            && self.scripts.iter().any(|s| s.flags & subscribers != 0)
        {
            self.feed += 1;
        }
        for i in 0..self.scripts.len() {
            if self.scripts[i].flags & subscribers != 0 {
                self.call(i, callback);
            }
        }
        self.propagate(false);
    }

    fn check(&mut self, graph: &SignalGraph, notes: Vec<SignalNotification>) {
        CALLS.with_borrow_mut(|calls| {
            assert_eq!(*calls, self.calls);
            calls.clear();
        });
        self.calls.clear();
        assert_eq!(notes, self.notes);
        self.notes.clear();
        for (i, script) in self.scripts.iter().enumerate() {
            assert_eq!(
                bits(graph.signal_snapshot_by_index(i).unwrap()),
                script.bits(),
                "node {i}"
            );
        }
        assert_eq!(graph.context.propagation_id(), self.propagation);
        assert_eq!(graph.context.feed_event_id(), self.feed);
        assert_eq!(graph.now_ns(), self.now);
    }
}

fn build_graph(
    nodes: impl IntoIterator<Item = (u16, u64, Vec<usize>)>,
) -> (SignalGraph, Reference) {
    CALLS.with_borrow_mut(Vec::clear);
    let mut model = Reference::default();
    let mut configs = Vec::new();
    for (i, (flags, responses, parents)) in nodes.into_iter().enumerate() {
        configs.push(signal_config(
            &id(i),
            "Probe",
            vec![
                ("parents", json!(parents.iter().copied().map(id).collect::<Vec<_>>())),
                ("flags", json!(flags)),
                ("responses", json!(responses)),
            ],
        ));
        model.children.push(Vec::new());
        for &p in &parents {
            model.children[p].push(i);
        }
        model.parents.push(parents);
        model.scripts.push(Script::new(flags, responses));
    }
    let mut registry = SignalRegistry::new();
    registry.register("Probe", Probe::build);
    let graph = SignalGraph::from_configs(&configs, &registry).unwrap();
    for (i, script) in model.scripts.iter().enumerate() {
        if script.valid {
            model.values.extend(&model.children[i]);
            model.validities.extend(&model.children[i]);
        }
    }
    model.propagate(false);
    model.notes.clear(); // Construction does not return notifications.
    model.check(&graph, vec![]);
    (graph, model)
}

#[test]
fn candle_cleanup_merges_packet_and_clock_changes_after_a_silent_clock() {
    // The packet changes a value. The second clock changes only validity
    // during cleanup. Their shared dependent must see both in one callback.
    let (mut graph, mut model) = build_graph([
        (ALWAYS, 1, vec![]),
        (CLOCK, 0, vec![]),
        (CLOCK | ON_UPDATE, 0b10_00, vec![]),
        (0, 1, vec![0, 1, 2]),
    ]);
    model.run(Now, 10);
    model.run(Clock, 10);
    let notes = graph.on_time_clock(10, &[10]);
    model.check(&graph, notes);

    #[cfg(feature = "profiling")]
    graph.set_profiling_enabled(true);
    model.run(AfterCandle, 10);
    let notes = graph.on_after_candle();
    model.check(&graph, notes);
    #[cfg(feature = "profiling")]
    assert_eq!(graph.profile().context_refresh_skipped, 1);

    model.run(After, 10);
    let notes = graph.on_after_packet();
    model.check(&graph, notes);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn matches_ordered_set_propagation(
        nodes in prop::collection::vec((0u16..512, any::<u64>(), prop::collection::vec(any::<u8>(), 0..5)), 1..193),
        wide in any::<bool>(),
    ) {
        let nodes = nodes.into_iter().enumerate().map(|(i, (flags, responses, edges))| {
            let mut parents = Vec::new();
            if i > 0 {
                if wide { parents.push(0); }
                parents.extend(edges.into_iter().map(|p| usize::from(p) % i));
            }
            (flags, responses, parents)
        });
        let (mut graph, mut model) = build_graph(nodes);

        let mut feed = Feed::new("EX.A");
        graph.apply_feed_subscriptions(&mut feed);
        for now in [10, 20] {
            for callback in [
                Now, Book, Scalar, Now, Before, After, Clock, Cleanup, After,
                Clock, Before, AfterCandle,
            ] {
                let notes = match callback {
                    Now => graph.set_now_ns(now),
                    Book => apply_book(&mut graph, "EX.A", 1.0, 2.0),
                    Scalar => {
                        let update = ScalarUpdate {
                            timestamp: now, instrument: feed.instrument().clone(),
                            key: "x".to_owned(), value: Some(1.0),
                        };
                        feed.apply_scalar_update(&update);
                        graph.on_scalar_update(&FeedScalarUpdate::new(&feed, update))
                    }
                    Before => graph.on_before_end_of_packet(),
                    After => graph.on_after_packet(),
                    AfterCandle => graph.on_after_candle(),
                    Clock => graph.on_time_clock(now, &[10]),
                    Cleanup => graph.on_time_clock_cleanup(),
                    _ => unreachable!(),
                };
                model.run(callback, now);
                model.check(&graph, notes);
            }
        }
    }
}
