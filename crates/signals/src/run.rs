//! Wake masks address nodes. Snapshots and notifications address outputs.

use super::*;
use author::{Array, Binding, Slots, Storage};

impl SignalGraph {
    pub(super) fn dispatch(&mut self, phase: Phase<'_>, notes: &mut Vec<SignalNotification>) {
        use Phase::*;
        self.context.fired.fill(0);
        self.reasons.fill(Reasons::default());
        if phase.feed_kind().is_some() { self.context.advance_feed_event_id(); }
        let nodes = &mut self.nodes;
        let mut run = Run {
            phase,
            scopes: self.event_scopes.as_ref(),
            batch: if self.batching { self.packet_plan.as_deref_mut() } else { None },
            context: &mut self.context,
            storage: &mut self.storage,
            reasons: &mut self.reasons,
            update: SignalUpdate::none(),
            propagating: false,
            pending: &mut self.pending,
            outputs: &self.outputs,
            dirty: &mut self.dirty_after_packet,
            clock_resets: &mut self.clock_resets,
            #[cfg(feature = "profiling")]
            order: &self.order,
            filter: self.notification_filter.as_ref(),
            notes,
            #[cfg(feature = "profiling")]
            event: phase.feed_kind(),
            #[cfg(feature = "profiling")]
            profile: &mut self.profile,
        };
        let indices: &[usize] = match phase {
            Startup => {
                for index in 0..nodes.len() { run.run_node(nodes, index); }
                &[]
            }
            BeforeEndOfPacket => &self.before_end_of_packet_subscribers,
            AfterPacket | AfterCandle => {
                // A timer tick has a falling edge after sampling. On a candle
                // close the pulse belongs to the bar and resets with it instead.
                if matches!(phase, AfterPacket) && !run.clock_resets.is_empty() {
                    run.reset_clocks(nodes);
                    if !run.pending.is_empty() { run.drain(nodes, usize::MAX); }
                }
                for &index in &self.always_after { run.dirty.insert(index); }
                run.phase = AfterPacket;
                while let Some(index) = run.dirty.first() {
                    run.dirty.remove(index);
                    run.run_node(nodes, index);
                }
                if matches!(phase, AfterCandle) {
                    run.reset_clocks(nodes);
                    run.phase = AfterPacket;
                }
                &[]
            }
            Candle(..) => &self.candle_subscribers,
            Now => &self.now_subscribers,
            OwnOrders(instrument, delivery) => self.own_resting_order_subscribers.get(instrument)
                .map_or(&[], |s| s.targets(delivery)),
            Clock(intervals) => {
                for &(index, ns) in &self.time_clock_subscribers {
                    if intervals.contains(&ns) { run.event_node(nodes, index); }
                }
                &[]
            }
            Book(_) | MultiBook(_) | Trade(_) | Scalar(_) | MarketData { .. } => {
                let (indices, ids) = match phase {
                    Book(event) => book_targets(event.feed.subscriptions(), self.id),
                    MultiBook(event) => book_targets(event.feed.subscriptions(), self.id),
                    Trade(event) => {
                        let subs = event.feed.subscriptions();
                        (
                            subs.trade_update_subscriber_indices_for_graph(self.id),
                            subs.trade_update_subscribers(),
                        )
                    }
                    Scalar(event) => (None, event.feed.subscriptions().scalar_update_subscribers()),
                    MarketData { subscribers, .. } => (Some(subscribers), &[][..]),
                    _ => unreachable!(),
                };
                if indices.map_or(ids.is_empty(), <[usize]>::is_empty) {
                    return;
                }
                if let Some(indices) = indices {
                    indices
                } else {
                    for id in ids {
                        if let Some(&index) = self.node_indices.get(id) {
                            run.event_node(nodes, index);
                        }
                    }
                    &[]
                }
            }
            Change | Cleanup | ClockReset => unreachable!(),
        };
        for &index in indices {
            run.event_node(nodes, index);
        }
        if !run.pending.is_empty() {
            #[cfg(feature = "profiling")]
            let start = profile_start(run.profile.enabled());
            run.drain(nodes, usize::MAX);
            #[cfg(feature = "profiling")]
            if let (Some(kind), Some(start)) = (run.event, start) {
                run.profile.event_profile_mut(kind).dependency_total.record(start.elapsed());
            }
        }
        if let Some(plan) = run.batch { plan.end_step(); }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Phase<'a> {
    /// Wake dependents of signals that start valid, before the first event.
    Startup,
    Book(&'a FeedBookUpdate<'a>),
    MultiBook(&'a FeedMultiLevelBookUpdate<'a>),
    Trade(&'a FeedTradeUpdate<'a>),
    Scalar(&'a FeedScalarUpdate<'a>),
    MarketData { event: &'a MarketDataUpdate, subscribers: &'a [usize] },
    Candle(&'a InstrumentId, &'a Candle),
    OwnOrders(&'a InstrumentId, own_orders::Delivery),
    Now,
    Clock(&'a [u64]),
    /// Settle inputs through each subscriber before its end-of-packet callback.
    BeforeEndOfPacket,
    ClockReset,
    AfterPacket,
    AfterCandle,
    Change,
    /// An input changed during packet cleanup.
    Cleanup,
}

impl Phase<'_> {
    fn is_cleanup(self) -> bool {
        matches!(self, Self::AfterPacket | Self::Cleanup)
    }

    fn feed_kind(self) -> Option<SignalEventKind> {
        match self {
            Self::Book(_) | Self::MultiBook(_) => Some(SignalEventKind::Book),
            Self::Trade(_) => Some(SignalEventKind::Trade),
            Self::Scalar(_) => Some(SignalEventKind::Scalar),
            Self::MarketData { .. } => Some(SignalEventKind::MarketDataUpdate),
            _ => None,
        }
    }
}

pub(super) trait Node: nodes::Place {
    /// Return only the wakes in this node's word. Later words go into `run`.
    fn call(&mut self, run: &mut Run<'_>) -> u64;
    fn packet_formula(&mut self) -> Option<&mut dyn packet::PacketFormula> { None }
    fn subscriptions(&self) -> author::Subscriptions<'_> { Default::default() }
    fn output_name(&self, _slot: usize) -> Option<&'static str> { None }
    fn sees_every_event(&self) -> bool {
        let subs = self.subscriptions();
        subs.before || subs.now
    }
}

pub(super) struct Run<'a> {
    phase: Phase<'a>,
    scopes: Option<&'a event_scope::EventScopes>,
    batch: Option<&'a mut packet::PacketPlan>,
    context: &'a mut SignalContext,
    storage: &'a mut Storage,
    reasons: &'a mut [Reasons],
    update: SignalUpdate,
    propagating: bool,
    pending: &'a mut PendingSignals,
    outputs: &'a [SignalId],
    dirty: &'a mut PendingSignals,
    clock_resets: &'a mut PendingSignals,
    #[cfg(feature = "profiling")]
    order: &'a [SignalId],
    filter: Option<&'a NotificationFilter>,
    notes: &'a mut Vec<SignalNotification>,
    #[cfg(feature = "profiling")]
    event: Option<SignalEventKind>,
    #[cfg(feature = "profiling")]
    profile: &'a mut SignalGraphProfile,
}

impl Run<'_> {
    #[inline(always)]
    fn refresh(&mut self, index: usize, spec: &author::Spec, bits: u8) -> SignalUpdate {
        #[cfg(feature = "profiling")]
        let start = profile_start(self.profile.enabled());
        let remember = self.batch.as_ref().is_some_and(|p| p.inputs[index]);
        let old = remember.then(|| SignalContext::numeric_value(&self.context.snapshots[index]));
        let update = self.storage.finish_output(self.context, index, spec, bits);
        if update.has_changes() && let Some(old) = old {
            self.batch.as_mut().unwrap().remember(index, old);
        }
        #[cfg(feature = "profiling")]
        if update.has_changes() {
            self.record_refresh(start);
        }
        update
    }

    #[inline(always)]
    fn publish(
        &mut self,
        index: usize,
        update: SignalUpdate,
        wake: &impl Wake,
        ordinal: usize,
    ) -> u64 {
        #[cfg(feature = "profiling")]
        let start = profile_start(self.profile.enabled());
        self.update = update;
        self.context.fired[index / 64] |= 1 << (index % 64);
        if matches!(self.phase, Phase::Startup) { return wake.wake(self, ordinal); }
        if self.filter.is_none_or(|filter| filter.selected[index]) {
            self.notes.push(SignalNotification {
                id: self.outputs[index].clone(),
                update,
            });
        }
        let local = wake.wake(self, ordinal);
        #[cfg(feature = "profiling")]
        self.record_publication(start);
        local
    }

    fn reset_clocks(&mut self, nodes: &mut nodes::Nodes) {
        self.phase = Phase::ClockReset;
        while let Some(index) = self.clock_resets.first() {
            self.clock_resets.remove(index);
            self.run_node(nodes, index);
        }
    }

    #[inline]
    fn event_node(&mut self, nodes: &mut nodes::Nodes, index: usize) {
        if !self.pending.is_empty() { self.drain(nodes, index); }
        self.run_node(nodes, index);
    }

    #[inline]
    fn run_node(&mut self, nodes: &mut nodes::Nodes, index: usize) {
        if self.scopes.is_some_and(|s| !s.reaches(index, matches!(self.phase, Phase::Now))) { return; }
        let local = nodes[index].call(self);
        if local != 0 {
            self.pending.insert_mask(index / 64, local);
        }
    }

    fn drain(&mut self, nodes: &mut nodes::Nodes, through: usize) {
        let phase = self.phase;
        if !phase.is_cleanup() && !self.propagating {
            self.context.advance_propagation_id();
            self.propagating = true;
        }
        self.phase = if phase.is_cleanup() { Phase::Cleanup } else { Phase::Change };
        while let Some((word, mut pending)) = self.pending.take_word(through) {
            let allowed = if word == through / 64 {
                u64::MAX >> (63 - through % 64)
            } else {
                u64::MAX
            };
            while pending & allowed != 0 {
                #[cfg(feature = "profiling")]
                let start = profile_start(self.profile.enabled());
                let index = word * 64 + pending.trailing_zeros() as usize;
                #[cfg(feature = "profiling")]
                if let (Some(kind), Some(start)) = (self.event, start) {
                    self.profile
                        .event_profile_mut(kind)
                        .dependency_dirty_check
                        .record(start.elapsed());
                }
                pending &= pending - 1;
                if self.scopes.is_some_and(|s| !s.reaches(index, false)) { continue; }
                if self.batch.as_mut().is_some_and(|plan| plan.defer(index)) { continue; }
                pending |= nodes[index].call(self);
            }
            if pending != 0 {
                self.pending.insert_mask(word, pending);
                break;
            }
        }
        self.phase = phase;
    }
}

#[derive(Default)]
pub(super) struct Wakes {
    pub(super) always: Vec<Edge>,
    pub(super) gated: BTreeMap<usize, Vec<Edge>>,
}

pub(super) struct Edge {
    pub(super) word: usize,
    pub(super) mask: u64,
}

trait Wake: 'static {
    fn wake(&self, run: &mut Run<'_>, ordinal: usize) -> u64;
}

impl Wake for Box<[Many]> {
    fn wake(&self, run: &mut Run<'_>, ordinal: usize) -> u64 {
        self[ordinal].wake(run, 0)
    }
}

struct Local(u64, usize);
struct One {
    local: u64,
    source: usize,
    word: usize,
    mask: u64,
}
struct Many {
    always: Masks,
    gated: Box<[(usize, Masks)]>,
}

struct Masks {
    local: u64,
    word: usize,
    remote: Box<[Edge]>,
}

impl Masks {
    fn new(index: usize, edges: Vec<Edge>) -> Self {
        let mut edges = edges.into_iter().peekable();
        let local = edges.next_if(|edge| edge.word == index / 64).map_or(0, |edge| edge.mask);
        Self { local, word: index / 64, remote: edges.collect() }
    }
}

impl Wake for Local {
    fn wake(&self, run: &mut Run<'_>, _: usize) -> u64 {
        run.mark(self.1, self.0);
        self.0
    }
}

impl Wake for One {
    fn wake(&self, run: &mut Run<'_>, _: usize) -> u64 {
        run.mark(self.source, self.local);
        run.mark(self.word, self.mask);
        run.pending.insert_mask(self.word, self.mask);
        self.local
    }
}

impl Wake for Many {
    fn wake(&self, run: &mut Run<'_>, ordinal: usize) -> u64 {
        let mut local = self.always.wake(run, ordinal);
        // If the clock turns on later in this propagation it will wake the group itself.
        for (clock, masks) in &self.gated {
            let value = run.context.numeric[*clock].get();
            if value.is_finite() && value != 0.0 { local |= masks.wake(run, ordinal); }
        }
        local
    }
}

impl Wake for Masks {
    fn wake(&self, run: &mut Run<'_>, _: usize) -> u64 {
        run.mark(self.word, self.local);
        for edge in &self.remote {
            run.mark(edge.word, edge.mask);
            run.pending.insert_mask(edge.word, edge.mask);
        }
        self.local
    }
}

// Old signals distinguish a new value from a change in validity. Keep the
// two reasons alongside the shared pending mask until every reader is typed.
#[derive(Clone, Copy, Default)]
pub(super) struct Reasons {
    values: u64,
    validities: u64,
}

impl Run<'_> {
    fn mark(&mut self, word: usize, mask: u64) {
        let reasons = &mut self.reasons[word];
        if self.update.value_dirty { reasons.values |= mask; }
        if self.update.validity_changed { reasons.validities |= mask; }
    }
}

pub(super) struct Legacy(pub(super) Box<dyn Signal>);

impl Legacy {
    fn subscriptions(&self) -> author::Subscriptions<'_> {
        let s = &self.0;
        author::Subscriptions {
            book: s.book_update_subscriptions(),
            book_reach: s.book_reach(),
            trade: s.trade_update_subscriptions(),
            scalar: s.scalar_update_subscriptions(),
            market_data: Some((s.market_data_update_subscriptions(), s.market_data_update_filter())),
            own_orders: Some((s.own_resting_order_subscriptions(), s.adjusted_depth())),
            single_book: true,
            candle: s.candle_instrument().map_or(&[], std::slice::from_ref),
            clock: s.time_clock_interval_ns(),
            now: s.now_subscribed(),
            change: true,
            gate: s.gating_clock().map(|_| "clock"),
            before: s.before_end_of_packet_subscribed(),
        }
    }
}

struct CalculationNode<C: Calculation, W> {
    signal: C,
    slots: Slots<C>,
    index: usize,
    wake: W,
}

pub(super) trait Bind {
    fn outputs(&self) -> Option<&'static [author::Spec]>;
    fn always_after(&self) -> bool { false }
    fn prepare(&mut self, ctx: &mut SignalContext, slot: usize, types: &mut Vec<PortType>);
    fn visit_inputs(&self, visit: &mut author::InputVisitor<'_>);
    fn subscriptions(&self) -> author::Subscriptions<'_>;
    fn bind(self: Box<Self>, index: usize, slot: usize, ctx: &SignalContext, storage: &mut Storage, edges: &mut [Wakes]) -> Box<dyn Node>;
}

impl<C: Calculation> Bind for Binding<C> {
    fn prepare(&mut self, ctx: &mut SignalContext, _slot: usize, types: &mut Vec<PortType>) {
        for output in Ports::<C>::OUTPUTS {
            let value = match output.value {
                PortType::Integer => SignalValue::Integer(0),
                PortType::Text => SignalValue::Text(String::new()),
                _ => SignalValue::default(),
            };
            ctx.snapshots[types.len()].value = value;
            types.push(output.value);
            ctx.push_value_type(match output.value {
                PortType::Integer => ValueType::Integer,
                PortType::Text => ValueType::Text,
                _ => ValueType::Number,
            });
        }
    }
    fn outputs(&self) -> Option<&'static [author::Spec]> {
        Some(Ports::<C>::OUTPUTS)
    }
    fn visit_inputs(&self, visit: &mut author::InputVisitor<'_>) {
        self.visit(visit);
    }
    fn subscriptions(&self) -> author::Subscriptions<'_> {
        self.signal.subscriptions()
    }
    fn bind(
        self: Box<Self>,
        index: usize,
        slot: usize,
        ctx: &SignalContext,
        storage: &mut Storage,
        edges: &mut [Wakes],
    ) -> Box<dyn Node> {
        let slots = self.resolve(slot, ctx, storage);
        let signal = self.signal;
        let mut wakes = edges.iter_mut().map(|e| Many {
            always: Masks::new(index, std::mem::take(&mut e.always)),
            gated: std::mem::take(&mut e.gated).into_iter()
                .map(|(clock, masks)| (clock, Masks::new(index, masks))).collect(),
        });
        if Ports::<C>::OUTPUTS.len() > 1 {
            return calculation_node::<C, _>(signal, slots, index, wakes.collect::<Box<[_]>>());
        }
        let wake = wakes.next().unwrap();
        if !wake.gated.is_empty() { return calculation_node::<C, _>(signal, slots, index, wake); }
        let wake = wake.always;
        let local = wake.local;
        match &*wake.remote {
            [] => calculation_node::<C, _>(signal, slots, index, Local(local, index / 64)),
            [edge] => calculation_node::<C, _>(signal, slots, index, One {
                local, source: index / 64, word: edge.word, mask: edge.mask,
            }),
            _ => calculation_node::<C, _>(signal, slots, index, wake),
        }
    }
}

fn calculation_node<C: Calculation, W: Wake + 'static>(
    signal: C,
    slots: Slots<C>,
    index: usize,
    wake: W,
) -> Box<dyn Node> {
    Box::new(CalculationNode::<C, _> { signal, slots, index, wake })
}

impl<C: Calculation, W: Wake> packet::PacketFormula for CalculationNode<C, W> {
    fn starts_batch(&self) -> bool {
        std::any::TypeId::of::<C>() == std::any::TypeId::of::<LinearCombinationSignal>()
    }

    fn evaluate(&mut self, context: &SignalContext, storage: &mut Storage) -> Option<f64> {
        let slots = self.slots.offsets();
        let flags = [std::cell::Cell::new(0)];
        let slot = &context.numeric[slots[0] as usize];
        // Only the numeric cache is speculative. No publication or wake here.
        let old = slot.replace(f64::NAN);
        self.signal.on_change(&storage.call(context, slots, &flags));
        let value = slot.replace(old);
        value.is_finite().then_some(value)
    }
}

impl<C: Calculation, W: Wake> Node for CalculationNode<C, W> {
    fn packet_formula(&mut self) -> Option<&mut dyn packet::PacketFormula> {
        use std::any::TypeId;
        let ty = TypeId::of::<C>();
        (ty == TypeId::of::<LinearCombinationSignal>() || ty == TypeId::of::<ExpressionSignal>()).then_some(self)
    }

    fn subscriptions(&self) -> author::Subscriptions<'_> { self.signal.subscriptions() }

    fn output_name(&self, slot: usize) -> Option<&'static str> {
        let outputs = Ports::<C>::OUTPUTS;
        (outputs.len() > 1).then(|| outputs[slot - self.slots.offsets()[0] as usize].key)
    }

    fn call(&mut self, run: &mut Run<'_>) -> u64 {
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        let slots = self.slots.offsets();
        let flags = Slots::<C>::flags();
        let flags = flags.as_ref();
        let call = run.storage.call(run.context, slots, flags);
        let signal = &mut self.signal;
        let ran = match run.phase {
            Phase::Change => signal.on_change(&call),
            Phase::Cleanup => signal.on_cleanup(&call),
            Phase::BeforeEndOfPacket => signal.on_before_end_of_packet(&call),
            Phase::AfterPacket => signal.on_after_packet(&call),
            Phase::Book(event) => signal.on_book(&call, event),
            Phase::MultiBook(event) => signal.on_multi_book(&call, event),
            Phase::Trade(event) => signal.on_trade(&call, event),
            Phase::Scalar(event) => signal.on_scalar(&call, event),
            Phase::Candle(instrument, candle) => {
                if !signal.subscriptions().candle.contains(instrument) { return 0; }
                signal.on_candle(&call, candle)
            }
            Phase::Clock(_) => {
                if C::CLOCK_RESET { run.clock_resets.insert(self.index); }
                signal.on_clock(&call)
            }
            Phase::ClockReset => signal.on_clock_reset(&call),
            Phase::AfterCandle => unreachable!(),
            Phase::MarketData { event, .. } => signal.on_market_data(&call, event),
            Phase::Now => signal.on_now(&call),
            Phase::Startup => {
                signal.on_startup(&call);
                false
            }
            Phase::OwnOrders(instrument, _) => signal.on_own_orders(&call, instrument),
        };
        #[cfg(feature = "profiling")]
        run.record_callback(self.index, start);
        let mut local = 0;
        #[cfg(feature = "profiling")]
        let mut changed = false;
        Ports::<C>::for_each_output(|i| {
            let bits = flags[i].get();
            if bits == 0 { return; }
            let slot = slots[i] as usize;
            let update = run.refresh(slot, &Ports::<C>::OUTPUTS[i], bits);
            if !update.has_changes() { return; }
            local |= run.publish(slot, update, &self.wake, i);
            #[cfg(feature = "profiling")]
            { changed = true; }
        });
        if C::AFTER && ran && !run.phase.is_cleanup() {
            run.dirty.insert(self.index);
        }
        #[cfg(feature = "profiling")]
        if !changed && run.profile.enabled() && matches!(run.phase, Phase::Change | Phase::Cleanup) {
            run.profile.context_refresh_skipped += 1;
        }
        local
    }
}


impl Bind for Legacy {
    fn outputs(&self) -> Option<&'static [author::Spec]> { None }
    fn visit_inputs(&self, visit: &mut author::InputVisitor<'_>) {
        let gate = self.0.gating_clock();
        if let Some(clock) = gate {
            assert!(self.0.dependencies().contains(clock),
                "{}: gating clock {clock} is not one of its dependencies", self.0.id());
        }
        for id in self.0.dependencies() {
            visit(if Some(id) == gate { "clock" } else { "" }, id, PortType::Number);
        }
    }
    fn subscriptions(&self) -> author::Subscriptions<'_> { self.subscriptions() }
    fn always_after(&self) -> bool {
        self.0.after_packet_subscribed() && !self.0.after_packet_only_when_updated()
    }
    fn prepare(&mut self, ctx: &mut SignalContext, slot: usize, types: &mut Vec<PortType>) {
        self.0.resolve_dependencies(ctx);
        let ty = self.0.value_type(ctx);
        types.push(match ty {
            ValueType::Integer => PortType::Integer,
            ValueType::Text => PortType::Text,
            ValueType::Number => PortType::Number,
        });
        ctx.push_value_type(ty);
        let snapshot = self.0.snapshot();
        ctx.numeric[slot].set(SignalContext::numeric_value(&snapshot));
        ctx.snapshots[slot] = snapshot;
    }
    fn bind(self: Box<Self>, index: usize, slot: usize, _: &SignalContext, _: &mut Storage, edges: &mut [Wakes]) -> Box<dyn Node> {
        let e = std::mem::take(&mut edges[0]);
        Box::new(SignalNode {
            after_update: self.0.after_packet_subscribed() && self.0.after_packet_only_when_updated(),
            legacy: *self, index, slot,
            wake: Many {
                always: Masks::new(index, e.always),
                gated: e.gated.into_iter().map(|(clock, masks)| (clock, Masks::new(index, masks))).collect(),
            },
        })
    }
}

struct SignalNode {
    legacy: Legacy,
    index: usize,
    slot: usize,
    after_update: bool,
    wake: Many,
}

impl SignalNode {
    fn publish(&self, run: &mut Run<'_>, update: SignalUpdate) -> u64 {
        if !update.has_changes() {
            if self.after_update && run.phase.feed_kind().is_some() && self.legacy.0.needs_after_packet_cleanup() {
                run.dirty.insert(self.index);
            }
            #[cfg(feature = "profiling")]
            if run.profile.enabled() && matches!(run.phase, Phase::Change | Phase::Cleanup) {
                run.profile.context_refresh_skipped += 1;
            }
            return 0;
        }
        if self.after_update && !run.phase.is_cleanup() { run.dirty.insert(self.index); }
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        if let Some(plan) = &mut run.batch && plan.inputs[self.slot] {
            plan.remember(self.slot, run.context.numeric[self.slot].get());
        }
        run.context.update_snapshot(self.slot, self.legacy.0.snapshot());
        #[cfg(feature = "profiling")]
        run.record_refresh(start);
        run.publish(self.slot, update, &self.wake, 0)
    }
}

impl Node for SignalNode {
    fn subscriptions(&self) -> author::Subscriptions<'_> { self.legacy.subscriptions() }
    fn sees_every_event(&self) -> bool { self.legacy.0.sees_every_event() }

    fn call(&mut self, run: &mut Run<'_>) -> u64 {
        use Phase::*;
        if matches!(run.phase, Change) {
            let mut local = 0;
            let reasons = run.reasons[self.index / 64];
            let bit = 1 << (self.index % 64);
            if reasons.values & bit != 0 {
                #[cfg(feature = "profiling")]
                let start = profile_start(run.profile.enabled());
                let update = self.legacy.0.on_signal_update(run.context);
                #[cfg(feature = "profiling")]
                run.record_callback(self.index, start);
                local |= self.publish(run, update);
            }
            if reasons.validities & bit != 0 {
                #[cfg(feature = "profiling")]
                let start = profile_start(run.profile.enabled());
                let update = self.legacy.0.on_signal_valid_update(run.context);
                #[cfg(feature = "profiling")]
                run.record_validity(self.index, start);
                local |= self.publish(run, update);
            }
            return local;
        }
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        let ctx = &*run.context;
        let signal = self.legacy.0.as_mut();
        let update = match run.phase {
            Startup => {
                if !signal.is_valid() { return 0; }
                SignalUpdate { value_dirty: true, validity_changed: true }
            }
            Book(event) => signal.on_book_update(ctx, event),
            MultiBook(event) => signal.on_multi_level_book_update(ctx, event),
            Trade(event) => signal.on_trade_update(ctx, event),
            Scalar(event) => signal.on_scalar_update(ctx, event),
            MarketData { event, .. } => signal.on_market_data_update(ctx, event),
            Candle(instrument, candle) => {
                if signal.candle_instrument() != Some(instrument) { return 0; }
                signal.on_candle(ctx, candle)
            }
            OwnOrders(instrument, _) => signal.on_own_resting_orders_update(ctx, instrument),
            Now => signal.on_now_changed(ctx),
            Clock(_) => { run.clock_resets.insert(self.index); signal.on_time_clock(ctx) }
            ClockReset => signal.on_time_clock_cleanup(ctx),
            BeforeEndOfPacket => signal.on_before_end_of_packet(ctx),
            AfterPacket => signal.on_after_packet(ctx),
            Cleanup => signal.on_after_packet_signal_changed(ctx),
            Change | AfterCandle => unreachable!(),
        };
        #[cfg(feature = "profiling")]
        run.record_callback(self.index, start);
        if matches!(run.phase, Startup) { return run.publish(self.slot, update, &self.wake, 0); }
        self.publish(run, update)
    }
}

fn book_targets(subs: &FeedSubscriptions, graph: u64) -> (Option<&[usize]>, &[SignalId]) {
    (
        subs.book_update_subscriber_indices_for_graph(graph),
        subs.book_update_subscribers(),
    )
}

#[cfg(feature = "profiling")]
impl Run<'_> {
    fn record_validity(&mut self, index: usize, start: Option<Instant>) {
        let Some(start) = start else { return };
        let elapsed = start.elapsed();
        self.profile.record_signal_valid_update(&self.order[index], elapsed);
        if let Some(kind) = self.event {
            self.profile.event_profile_mut(kind).dependency_valid_callback.record(elapsed);
        }
    }

    fn record_callback(&mut self, index: usize, start: Option<Instant>) {
        let Some(start) = start else { return };
        let elapsed = start.elapsed();
        let id = &self.order[index];
        match self.phase {
            Phase::Change | Phase::BeforeEndOfPacket => self.profile.record_signal_update(id, elapsed),
            Phase::Clock(_) => self.profile.record_time_clock_callback(id, elapsed),
            Phase::ClockReset | Phase::AfterPacket => self.profile.record_after_packet_callback(id, elapsed),
            Phase::Cleanup => self.profile.record_after_packet_signal_change(id, elapsed),
            _ if self.event.is_some() => self.profile.record_feed_callback(id, elapsed),
            _ => return,
        }
        if let Some(kind) = self.event {
            let event = self.profile.event_profile_mut(kind);
            if matches!(self.phase, Phase::Change) {
                event.dependency_value_callback.record(elapsed);
            } else {
                event.feed_callback.record(elapsed);
            }
        }
    }

    fn record_refresh(&mut self, start: Option<Instant>) {
        let Some(start) = start else { return };
        let elapsed = start.elapsed();
        self.profile.context_refresh.record(elapsed);
        if let Some(kind) = self.event {
            let event = self.profile.event_profile_mut(kind);
            if matches!(self.phase, Phase::Change) {
                event.dependency_value_context_refresh.record(elapsed);
            } else {
                event.feed_context_refresh.record(elapsed);
            }
        }
    }

    fn record_publication(&mut self, start: Option<Instant>) {
        if let (Some(kind), Some(start)) = (self.event, start) {
            let event = self.profile.event_profile_mut(kind);
            if matches!(self.phase, Phase::Change) {
                event.dependency_value_record_update.record(start.elapsed());
            } else {
                event.feed_record_update.record(start.elapsed());
            }
        }
    }
}
