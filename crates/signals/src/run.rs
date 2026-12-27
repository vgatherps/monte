//! Wake masks address nodes. Snapshots and notifications address outputs.

use super::*;
use author::{Array, Binding, Slots, Storage};
use pending::Reasons;

impl SignalGraph {
    pub(super) fn dispatch(&mut self, phase: Phase<'_>, notes: &mut Vec<SignalNotification>) {
        use Phase::*;
        self.context.fired.fill(0);
        let nodes = &mut self.nodes;
        let mut run = Run {
            phase,
            context: &mut self.context,
            storage: &mut self.storage,
            pending: &mut self.pending,
            outputs: &self.outputs,
            reasons: &mut self.reasons,
            dirty: &mut self.dirty_after_packet,
            #[cfg(feature = "profiling")]
            order: &self.order,
            filter: self.notification_filter.as_ref(),
            notes,
            started: false,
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
            AfterPacket => {
                let mut always = self.always_after_packet_subscribers.iter().copied().peekable();
                loop {
                    let index = match (always.peek(), run.dirty.first()) {
                        (Some(&a), Some(d)) if d < a => d,
                        (Some(_), _) => always.next().unwrap(),
                        (None, Some(d)) => d,
                        (None, None) => break,
                    };
                    run.dirty.remove(index);
                    run.run_node(nodes, index);
                }
                &[]
            }
            Candle(..) => &self.candle_subscribers,
            Now => &self.now_subscribers,
            OwnOrders(_) => &self.own_resting_order_subscribers,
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
                run.context.advance_feed_event_id();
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
            Change | Cleanup => unreachable!(),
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
    OwnOrders(&'a InstrumentId),
    Now,
    Clock(&'a [u64]),
    /// Settle inputs through each subscriber before its end-of-packet callback.
    BeforeEndOfPacket,
    AfterPacket,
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
    fn subscriptions(&self) -> author::Subscriptions<'_> { Default::default() }
    fn output_name(&self, _slot: usize) -> Option<&'static str> { None }
}

pub(super) struct Run<'a> {
    phase: Phase<'a>,
    context: &'a mut SignalContext,
    storage: &'a mut Storage,
    pending: &'a mut PendingSignals,
    outputs: &'a [SignalId],
    reasons: &'a mut [Reasons],
    dirty: &'a mut PendingSignals,
    #[cfg(feature = "profiling")]
    order: &'a [SignalId],
    filter: Option<&'a NotificationFilter>,
    notes: &'a mut Vec<SignalNotification>,
    started: bool,
    #[cfg(feature = "profiling")]
    event: Option<SignalEventKind>,
    #[cfg(feature = "profiling")]
    profile: &'a mut SignalGraphProfile,
}

impl Run<'_> {
    fn startup(&mut self, index: usize, wake: &impl Wake, ordinal: usize) -> u64 {
        if !self.context.snapshot_by_index(index).unwrap().is_valid {
            return 0;
        }
        self.context.fired[index / 64] |= 1 << (index % 64);
        let both = SignalUpdate { value_dirty: true, validity_changed: true };
        wake.wake(self, both, ordinal)
    }

    #[inline(always)]
    fn refresh(&mut self, index: usize, spec: &author::Spec, bits: u8, _phase: Option<ContextRefreshPhase>) -> SignalUpdate {
        #[cfg(feature = "profiling")]
        let start = profile_start(self.profile.enabled());
        let update = self.storage.finish_output(self.context, index, spec, bits);
        #[cfg(feature = "profiling")]
        if update.has_changes() {
            self.record_refresh(_phase, start);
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
        _phase: Option<ContextRefreshPhase>,
    ) -> u64 {
        #[cfg(feature = "profiling")]
        let start = profile_start(self.profile.enabled());
        if matches!(self.phase, Phase::Startup) { return self.startup(index, wake, ordinal); }
        self.context.fired[index / 64] |= 1 << (index % 64);
        if self.filter.is_none_or(|filter| filter.selected[index]) {
            self.notes.push(SignalNotification {
                id: self.outputs[index].clone(),
                update,
            });
        }
        let local = wake.wake(self, update, ordinal);
        #[cfg(feature = "profiling")]
        self.record_publication(_phase, start);
        local
    }

    #[inline]
    fn event_node(&mut self, nodes: &mut nodes::Nodes, index: usize) {
        if !self.pending.is_empty() { self.drain(nodes, index); }
        self.run_node(nodes, index);
    }

    #[inline]
    fn run_node(&mut self, nodes: &mut nodes::Nodes, index: usize) {
        let local = nodes[index].call(self);
        if local != 0 {
            self.pending.insert_mask(index / 64, local);
        }
    }

    fn drain(&mut self, nodes: &mut nodes::Nodes, through: usize) {
        let phase = self.phase;
        self.phase = if phase.is_cleanup() { Phase::Cleanup } else { Phase::Change };
        while let Some((word, mut pending)) = self.pending.take_word(through) {
            let allowed = if word == through / 64 {
                u64::MAX >> (63 - through % 64)
            } else {
                u64::MAX
            };
            if !phase.is_cleanup() && !self.started {
                self.context.advance_propagation_id();
                self.started = true;
            }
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
                pending = (pending & (pending - 1)) | nodes[index].call(self);
            }
            if pending != 0 {
                self.pending.insert_mask(word, pending);
                break;
            }
        }
        self.phase = phase;
    }
}

pub(super) struct Edge {
    pub(super) word: usize,
    pub(super) all: u64,
    pub(super) split: u64,
}

// Only direct Signal implementations need separate value and validity callbacks.
pub(super) struct Mixed {
    local: Edge,
    remote: Box<[Edge]>,
}

impl Mixed {
    pub(super) fn new(index: usize, edges: Vec<Edge>) -> Self {
        let word = index / 64;
        let mut edges = edges.into_iter().peekable();
        let local = edges.next_if(|edge| edge.word == word).unwrap_or(Edge {
            word,
            all: 0,
            split: 0,
        });
        Self {
            local,
            remote: edges.collect(),
        }
    }
}

trait Wake: 'static {
    fn wake(&self, run: &mut Run<'_>, update: SignalUpdate, ordinal: usize) -> u64;
}

impl Wake for Box<[Mixed]> {
    fn wake(&self, run: &mut Run<'_>, update: SignalUpdate, ordinal: usize) -> u64 {
        self[ordinal].wake(run, update, 0)
    }
}

impl Wake for Mixed {
    #[inline(always)]
    fn wake(&self, run: &mut Run<'_>, update: SignalUpdate, _: usize) -> u64 {
        let cleanup = run.phase.is_cleanup();
        if !cleanup && self.local.split != 0 {
            run.reasons[self.local.word].add(self.local.split, update);
        }
        for edge in &self.remote {
            run.pending.insert_mask(edge.word, edge.all);
            if !cleanup && edge.split != 0 {
                run.reasons[edge.word].add(edge.split, update);
            }
        }
        self.local.all
    }
}

struct Local(u64);
struct One {
    local: u64,
    word: usize,
    mask: u64,
}
struct Many {
    local: u64,
    remote: Box<[(usize, u64)]>,
}

impl Wake for Local {
    fn wake(&self, _: &mut Run<'_>, _: SignalUpdate, _: usize) -> u64 {
        self.0
    }
}

impl Wake for One {
    fn wake(&self, run: &mut Run<'_>, _: SignalUpdate, _: usize) -> u64 {
        run.pending.insert_mask(self.word, self.mask);
        self.local
    }
}

impl Wake for Many {
    fn wake(&self, run: &mut Run<'_>, _: SignalUpdate, _: usize) -> u64 {
        for &(word, mask) in &self.remote {
            run.pending.insert_mask(word, mask);
        }
        self.local
    }
}

struct CalculationNode<C: Calculation, W> {
    signal: C,
    slots: Slots<C>,
    index: usize,
    wake: W,
}

pub(super) trait Bind {
    fn outputs(&self) -> &'static [author::Spec];
    fn visit_inputs(&self, visit: &mut author::InputVisitor<'_>);
    fn subscriptions(&self) -> author::Subscriptions<'_>;
    fn bind(self: Box<Self>, index: usize, slot: usize, ctx: &SignalContext, storage: &mut Storage, edges: &mut [Vec<Edge>]) -> Box<dyn Node>;
}

impl<C: Calculation> Bind for Binding<C> {
    fn outputs(&self) -> &'static [author::Spec] {
        Ports::<C>::OUTPUTS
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
        edges: &mut [Vec<Edge>],
    ) -> Box<dyn Node> {
        let slots = self.resolve(slot, ctx, storage);
        let signal = self.signal;
        let mut wakes = edges.iter_mut().map(|edges| Mixed::new(index, std::mem::take(edges)));
        if Ports::<C>::OUTPUTS.len() > 1 {
            let outputs: Box<[Mixed]> = wakes.collect();
            return calculation_node::<C, _>(signal, slots, index, outputs);
        }
        let wake = wakes.next().unwrap();
        let local = wake.local.all;
        if wake.local.split != 0 || wake.remote.iter().any(|edge| edge.split != 0) {
            return calculation_node::<C, _>(signal, slots, index, wake);
        }
        match &*wake.remote {
            [] => calculation_node::<C, _>(signal, slots, index, Local(local)),
            [edge] => calculation_node::<C, _>(signal, slots, index, One {
                local,
                word: edge.word,
                mask: edge.all,
            }),
            edges => {
                let remote = edges.iter().map(|edge| (edge.word, edge.all)).collect();
                calculation_node::<C, _>(signal, slots, index, Many { local, remote })
            }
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

impl<C: Calculation, W: Wake> Node for CalculationNode<C, W> {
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
            Phase::Clock(_) => signal.on_clock(&call),
            Phase::MarketData { event, .. } => signal.on_market_data(&call, event),
            Phase::Now => signal.on_now(&call),
            Phase::Startup => {
                signal.on_startup(&call);
                false
            }
            _ => return 0,
        };
        let phase = match run.phase {
            Phase::Change => Some(ContextRefreshPhase::DependencyValue),
            _ => run.phase.feed_kind().map(|_| ContextRefreshPhase::Feed),
        };
        #[cfg(feature = "profiling")]
        run.record_callback(self.index, phase, start);
        let mut local = 0;
        #[cfg(feature = "profiling")]
        let mut changed = false;
        Ports::<C>::for_each_output(|i| {
            let bits = flags[i].get();
            if bits == 0 { return; }
            let slot = slots[i] as usize;
            let update = run.refresh(slot, &Ports::<C>::OUTPUTS[i], bits, phase);
            if !update.has_changes() { return; }
            local |= run.publish(slot, update, &self.wake, i, phase);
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

pub(super) struct SignalNode {
    pub(super) signal: Box<dyn Signal>,
    pub(super) index: usize,
    pub(super) slot: usize,
    pub(super) after_update: bool,
    pub(super) wake: Mixed,
}

impl SignalNode {
    #[inline(always)]
    fn publish(
        &self,
        run: &mut Run<'_>,
        update: SignalUpdate,
        phase: Option<ContextRefreshPhase>,
    ) -> u64 {
        if !update.has_changes() {
            if phase == Some(ContextRefreshPhase::Feed)
                && self.after_update
                && self.signal.needs_after_packet_cleanup()
            {
                run.dirty.insert(self.index);
            }
            #[cfg(feature = "profiling")]
            if run.profile.enabled()
                && matches!(
                    run.phase,
                    Phase::Change | Phase::Cleanup
                )
            {
                run.profile.context_refresh_skipped += 1;
            }
            return 0;
        }
        if self.after_update && !run.phase.is_cleanup() {
            run.dirty.insert(self.index);
        }
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        let snapshot = self.signal.snapshot();
        run.context.update_snapshot(self.slot, snapshot);
        #[cfg(feature = "profiling")]
        run.record_refresh(phase, start);
        run.publish(self.slot, update, &self.wake, 0, phase)
    }
}

impl Node for SignalNode {
    fn subscriptions(&self) -> author::Subscriptions<'_> {
        author::Subscriptions::direct(self.signal.as_ref())
    }

    fn call(&mut self, run: &mut Run<'_>) -> u64 {
        use Phase::*;
        if matches!(run.phase, Change) {
            let mut local = 0;
            let reasons = run.reasons[self.index / 64].take(self.index);
            if reasons.value_dirty {
                #[cfg(feature = "profiling")]
                let start = profile_start(run.profile.enabled());
                let update = self.signal.on_signal_update(&*run.context);
                #[cfg(feature = "profiling")]
                run.record_callback(
                    self.index,
                    Some(ContextRefreshPhase::DependencyValue),
                    start,
                );
                local |= self.publish(run, update, Some(ContextRefreshPhase::DependencyValue));
            }
            if reasons.validity_changed {
                #[cfg(feature = "profiling")]
                let start = profile_start(run.profile.enabled());
                let update = self.signal.on_signal_valid_update(&*run.context);
                #[cfg(feature = "profiling")]
                run.record_callback(
                    self.index,
                    Some(ContextRefreshPhase::DependencyValid),
                    start,
                );
                local |= self.publish(run, update, Some(ContextRefreshPhase::DependencyValid));
            }
            return local;
        }
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        let ctx = &*run.context;
        let signal = self.signal.as_mut();
        let update = match run.phase {
            Startup => return run.startup(self.slot, &self.wake, 0),
            Book(event) => signal.on_book_update(ctx, event),
            MultiBook(event) => signal.on_multi_level_book_update(ctx, event),
            Trade(event) => signal.on_trade_update(ctx, event),
            Scalar(event) => signal.on_scalar_update(ctx, event),
            MarketData { event, .. } => signal.on_market_data_update(ctx, event),
            Candle(instrument, candle) => {
                if signal.candle_instrument() != Some(instrument) {
                    return 0;
                }
                signal.on_candle(ctx, candle)
            }
            OwnOrders(instrument) => {
                if !signal
                    .own_resting_order_subscriptions()
                    .contains(instrument)
                {
                    return 0;
                }
                signal.on_own_resting_orders_update(ctx, instrument)
            }
            Now => signal.on_now_changed(ctx),
            Clock(_) => signal.on_time_clock(ctx),
            BeforeEndOfPacket => signal.on_before_end_of_packet(ctx),
            AfterPacket => signal.on_after_packet(ctx),
            Cleanup => signal.on_after_packet_signal_changed(ctx),
            Change => unreachable!(),
        };
        let phase = run.phase.feed_kind().map(|_| ContextRefreshPhase::Feed);
        #[cfg(feature = "profiling")]
        run.record_callback(self.index, phase, start);
        self.publish(run, update, phase)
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
    fn record_callback(
        &mut self,
        index: usize,
        phase: Option<ContextRefreshPhase>,
        start: Option<Instant>,
    ) {
        let Some(start) = start else { return };
        let elapsed = start.elapsed();
        let id = &self.order[index];
        match phase {
            Some(ContextRefreshPhase::Feed) => self.profile.record_feed_callback(id, elapsed),
            Some(ContextRefreshPhase::DependencyValue) => {
                self.profile.record_signal_update(id, elapsed)
            }
            Some(ContextRefreshPhase::DependencyValid) => {
                self.profile.record_signal_valid_update(id, elapsed)
            }
            None if matches!(self.phase, Phase::AfterPacket) => {
                self.profile.record_after_packet_callback(id, elapsed)
            }
            None if matches!(self.phase, Phase::Cleanup) => {
                self.profile.record_after_packet_signal_change(id, elapsed)
            }
            None => return,
        }
        if let Some(kind) = self.event {
            let event = self.profile.event_profile_mut(kind);
            match phase {
                Some(ContextRefreshPhase::Feed) => event.feed_callback.record(elapsed),
                Some(ContextRefreshPhase::DependencyValue) => {
                    event.dependency_value_callback.record(elapsed)
                }
                Some(ContextRefreshPhase::DependencyValid) => {
                    event.dependency_valid_callback.record(elapsed)
                }
                None => {}
            }
        }
    }

    fn record_refresh(&mut self, phase: Option<ContextRefreshPhase>, start: Option<Instant>) {
        let Some(start) = start else { return };
        let elapsed = start.elapsed();
        self.profile.context_refresh.record(elapsed);
        if let Some(kind) = self.event {
            let event = self.profile.event_profile_mut(kind);
            match phase {
                Some(ContextRefreshPhase::Feed) => event.feed_context_refresh.record(elapsed),
                Some(ContextRefreshPhase::DependencyValue) => {
                    event.dependency_value_context_refresh.record(elapsed)
                }
                Some(ContextRefreshPhase::DependencyValid) => {
                    event.dependency_valid_context_refresh.record(elapsed)
                }
                None => {}
            }
        }
    }

    fn record_publication(&mut self, phase: Option<ContextRefreshPhase>, start: Option<Instant>) {
        if let (Some(kind), Some(start)) = (self.event, start) {
            let event = self.profile.event_profile_mut(kind);
            match phase {
                Some(ContextRefreshPhase::Feed) => event.feed_record_update.record(start.elapsed()),
                Some(ContextRefreshPhase::DependencyValue) => {
                    event.dependency_value_record_update.record(start.elapsed())
                }
                Some(ContextRefreshPhase::DependencyValid) => {
                    event.dependency_valid_record_update.record(start.elapsed())
                }
                None => {}
            }
        }
    }
}
