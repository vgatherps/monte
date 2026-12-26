//! `dispatch` visits direct subscribers in graph order. Each node calls its
//! handler and publishes any change to the graph's snapshots. A calculation
//! with several outputs runs at the first output and wakes all their readers.
//!
//! Waking returns a bit mask for readers in the same word and queues later
//! words directly. `drain` runs these readers in order, merging more wakes
//! into the current word as it goes. Cleanup uses the same walk but calls
//! cleanup handlers instead of reporting the resets as new observations.

use super::*;
use author::{Array, Binding, Storage};
use pending::Reasons;

impl SignalGraph {
    pub(super) fn dispatch(&mut self, phase: Phase<'_>, notes: &mut Vec<SignalNotification>) {
        use Phase::*;
        let nodes = &mut self.nodes;
        let mut run = Run {
            phase,
            context: &mut self.context,
            storage: &mut self.storage,
            pending: &mut self.pending,
            other_outputs: &self.other_outputs,
            reasons: &mut self.reasons,
            dirty: &mut self.dirty_after_packet,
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
                for index in 0..nodes.len() {
                    if let Some((lead, wake)) = self.other_outputs.get(&index) {
                        let local = run.startup(index, wake);
                        if local != 0 {
                            run.pending.insert_mask(lead / 64, local);
                        }
                    } else {
                        run.run_node(nodes, index);
                    }
                }
                &[]
            }
            BeforeEndOfPacket => {
                for &index in &self.before_end_of_packet_subscribers {
                    run.drain(nodes, index);
                    run.run_node(nodes, index);
                }
                &[]
            }
            AfterPacket | CandleCleanup => {
                run.phase = AfterPacket;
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
                if matches!(phase, CandleCleanup) {
                    run.phase = CandleCleanup;
                    for &index in &self.time_clock_subscribers {
                        run.run_node(nodes, index);
                    }
                }
                if !run.pending.is_empty() {
                    run.drain(nodes, usize::MAX);
                }
                return;
            }
            Candle(..) => &self.candle_subscribers,
            Now => &self.now_subscribers,
            OwnOrders(_) => &self.own_resting_order_subscribers,
            Clock(_) | ClockCleanup => &self.time_clock_subscribers,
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
                    let mut seen = BTreeSet::new();
                    for id in ids {
                        let Some(i) = run.context.signal_index(id) else { continue };
                        let lead = self.other_outputs.get(&i).map_or(i, |&(lead, _)| lead);
                        if seen.insert(lead) { run.run_node(nodes, lead); }
                    }
                    &[]
                }
            }
            Change | Cleanup => unreachable!(),
        };
        for &index in indices {
            run.run_node(nodes, index);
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
    ClockCleanup,
    /// Settle inputs through each subscriber before its end-of-packet callback.
    BeforeEndOfPacket,
    AfterPacket,
    /// Reset clocks and packet impulses in the same cleanup pass.
    CandleCleanup,
    Change,
    /// An input changed during packet cleanup.
    Cleanup,
}

impl Phase<'_> {
    fn is_cleanup(self) -> bool {
        matches!(self, Self::AfterPacket | Self::Cleanup | Self::CandleCleanup)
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
    fn signal(&self) -> Option<&dyn Signal> {
        None
    }
}

// Non-lead slots have snapshots but no callbacks. Keep the dispatch table dense.
impl Node for () {
    fn call(&mut self, _: &mut Run<'_>) -> u64 { 0 }
}

pub(super) struct Run<'a> {
    phase: Phase<'a>,
    context: &'a mut SignalContext,
    storage: &'a mut Storage,
    pending: &'a mut PendingSignals,
    other_outputs: &'a FxHashMap<usize, (usize, Mixed)>,
    reasons: &'a mut [Reasons],
    dirty: &'a mut PendingSignals,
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
    fn startup(&mut self, index: usize, wake: &impl Wake) -> u64 {
        if !self.context.snapshot_by_index(index).unwrap().is_valid {
            return 0;
        }
        let both = SignalUpdate { value_dirty: true, validity_changed: true };
        wake.wake(self, both)
    }

    #[inline(always)]
    fn publish(
        &mut self,
        index: usize,
        update: SignalUpdate,
        wake: &impl Wake,
        _phase: Option<ContextRefreshPhase>,
    ) -> u64 {
        #[cfg(feature = "profiling")]
        let start = profile_start(self.profile.enabled());
        if self.filter.is_none_or(|filter| filter.selected[index]) {
            self.notes.push(SignalNotification {
                id: self.order[index].clone(),
                update,
            });
        }
        let local = wake.wake(self, update);
        #[cfg(feature = "profiling")]
        self.record_publication(_phase, start);
        local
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

// Specializing wakes saved 1.1% on grid and 0.5% on events.
// Build the cheapest wake for each producer. Only Mixed needs to record
// separate value and validity changes for Signal callbacks.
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
    fn wake(&self, run: &mut Run<'_>, update: SignalUpdate) -> u64;
}

impl Wake for Mixed {
    #[inline(always)]
    fn wake(&self, run: &mut Run<'_>, update: SignalUpdate) -> u64 {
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
    fn wake(&self, _: &mut Run<'_>, _: SignalUpdate) -> u64 {
        self.0
    }
}

impl Wake for One {
    fn wake(&self, run: &mut Run<'_>, _: SignalUpdate) -> u64 {
        run.pending.insert_mask(self.word, self.mask);
        self.local
    }
}

impl Wake for Many {
    fn wake(&self, run: &mut Run<'_>, _: SignalUpdate) -> u64 {
        for &(word, mask) in &self.remote {
            run.pending.insert_mask(word, mask);
        }
        self.local
    }
}

struct CalculationNode<C: Calculation, W> {
    fields: C::Fields,
    slots: C::Slots,
    index: usize,
    wake: W,
}

pub(super) trait Bind {
    fn outputs(&self) -> &'static [author::OutputSpec];
    fn visit_inputs(&self, visit: &mut author::InputVisitor<'_>);
    fn bind_outputs(&mut self, slots: &[usize]);
    fn after(&self) -> author::AfterPacket;
    fn subscriptions(&self) -> author::Subscriptions<'_>;
    fn bind(self: Box<Self>, index: usize, ctx: &SignalContext, storage: &mut Storage, wake: Mixed) -> Box<dyn Node>;
}

impl<C: Calculation> Bind for Binding<C> {
    fn outputs(&self) -> &'static [author::OutputSpec] {
        C::OUTPUTS
    }
    fn visit_inputs(&self, visit: &mut author::InputVisitor<'_>) {
        self.visit(visit);
    }
    fn bind_outputs(&mut self, slots: &[usize]) {
        self.outputs = slots.to_vec();
    }
    fn after(&self) -> author::AfterPacket {
        C::AFTER
    }
    fn subscriptions(&self) -> author::Subscriptions<'_> {
        C::subscriptions(&self.fields)
    }
    fn bind(
        mut self: Box<Self>,
        index: usize,
        ctx: &SignalContext,
        storage: &mut Storage,
        wake: Mixed,
    ) -> Box<dyn Node> {
        if C::OUTPUTS.len() == 1 {
            self.outputs.push(index);
        }
        let slots = self.resolve(ctx, storage);
        let fields = self.fields;
        let local = wake.local.all;
        if wake.local.split != 0 || wake.remote.iter().any(|edge| edge.split != 0) {
            return calculation_node::<C, _>(fields, slots, index, wake);
        }
        match &*wake.remote {
            [] => calculation_node::<C, _>(fields, slots, index, Local(local)),
            [edge] => calculation_node::<C, _>(fields, slots, index, One {
                local,
                word: edge.word,
                mask: edge.all,
            }),
            edges => {
                let remote = edges.iter().map(|edge| (edge.word, edge.all)).collect();
                calculation_node::<C, _>(fields, slots, index, Many { local, remote })
            }
        }
    }
}

fn calculation_node<C: Calculation, W: Wake + 'static>(
    fields: C::Fields,
    slots: C::Slots,
    index: usize,
    wake: W,
) -> Box<dyn Node> {
    Box::new(CalculationNode::<C, _> { fields, slots, index, wake })
}

impl<C: Calculation, W: Wake> CalculationNode<C, W> {
    #[inline(never)]
    fn publish_output(&self, run: &mut Run<'_>, i: usize, bits: u8, update: SignalUpdate, phase: Option<ContextRefreshPhase>) -> u64 {
        let index = self.slots.offsets()[i] as usize;
        run.storage.finish_output(run.context, index, &C::OUTPUTS[i], bits);
        if index == self.index {
            run.publish(index, update, &self.wake, phase)
        } else {
            let wake = &run.other_outputs[&index].1;
            run.publish(index, update, wake, phase)
        }
    }
}

impl<C: Calculation, W: Wake> Node for CalculationNode<C, W> {
    fn call(&mut self, run: &mut Run<'_>) -> u64 {
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        let slots = self.slots.offsets();
        let flags = C::Slots::flags();
        let flags = flags.as_ref();
        let call = run.storage.call(run.context, slots, flags, self.index);
        let fields = &mut self.fields;
        match run.phase {
            Phase::Change => C::on_change(fields, &call),
            Phase::Cleanup => C::on_cleanup(fields, &call),
            Phase::BeforeEndOfPacket => C::on_before_end_of_packet(fields, &call),
            Phase::AfterPacket => C::on_after_packet(fields, &call),
            Phase::Book(event) => C::on_book(fields, &call, event),
            Phase::MultiBook(event) => C::on_book(fields, &call, &event.as_book_update()),
            Phase::Trade(event) => C::on_trade(fields, &call, event),
            Phase::MarketData { event, .. } => C::on_market_data(fields, &call, event),
            Phase::Now => C::on_now(fields, &call),
            Phase::Startup => return run.startup(self.index, &self.wake),
            _ => return 0,
        };
        let phase = match run.phase {
            Phase::Change => Some(ContextRefreshPhase::DependencyValue),
            _ => run.phase.feed_kind().map(|_| ContextRefreshPhase::Feed),
        };
        #[cfg(feature = "profiling")]
        run.record_callback(self.index, phase, start);
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        let mut written = false;
        let mut local = 0;
        #[cfg(feature = "profiling")]
        let mut changed = false;
        C::for_each_output(|i| {
            let bits = flags[i].get();
            written |= bits != 0;
            let Some(update) = author::update(bits) else { return };
            #[cfg(feature = "profiling")]
            { changed = true; }
            local |= if C::OUTPUTS.len() == 1 {
                run.storage.finish_output(run.context, self.index, &C::OUTPUTS[0], bits);
                run.publish(self.index, update, &self.wake, phase)
            } else {
                self.publish_output(run, i, bits, update, phase)
            };
        });
        if C::AFTER == author::AfterPacket::Updated && written && !run.phase.is_cleanup() {
            run.dirty.insert(self.index);
        }
        #[cfg(feature = "profiling")]
        if changed {
            run.record_refresh(phase, start);
        } else if run.profile.enabled() && matches!(run.phase, Phase::Change | Phase::Cleanup) {
            run.profile.context_refresh_skipped += 1;
        }
        local
    }
}

pub(super) struct SignalNode {
    pub(super) signal: Box<dyn Signal>,
    pub(super) index: usize,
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
                    Phase::Change | Phase::Cleanup | Phase::CandleCleanup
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
        run.context.update_snapshot(self.index, snapshot);
        #[cfg(feature = "profiling")]
        run.record_refresh(phase, start);
        run.publish(self.index, update, &self.wake, phase)
    }
}

impl Node for SignalNode {
    fn signal(&self) -> Option<&dyn Signal> {
        Some(self.signal.as_ref())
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
            Startup => {
                if !signal.is_valid() {
                    return 0;
                }
                let both = SignalUpdate {
                    value_dirty: true,
                    validity_changed: true,
                };
                return self.wake.wake(run, both);
            }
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
            Clock(intervals) => {
                if !signal
                    .time_clock_interval_ns()
                    .is_some_and(|ns| intervals.contains(&ns))
                {
                    return 0;
                }
                signal.on_time_clock(ctx)
            }
            ClockCleanup | CandleCleanup => signal.on_time_clock_cleanup(ctx),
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
