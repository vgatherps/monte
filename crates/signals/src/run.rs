//! Wake masks address nodes. Snapshots and notifications address outputs.

use super::*;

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
                for &index in &self.always_after { run.dirty.insert(index); }
                run.phase = AfterPacket;
                while let Some(index) = run.dirty.first() {
                    run.dirty.remove(index);
                    run.run_node(nodes, index);
                }
                if matches!(phase, AfterCandle) {
                    for &(index, _) in &self.time_clock_subscribers { run.clock_resets.insert(index); }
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
            ClockReset => { run.reset_clocks(nodes); &[] }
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

pub(super) trait Node {
    /// Return only the wakes in this node's word. Later words go into `run`.
    fn call(&mut self, run: &mut Run<'_>) -> u64;
    fn packet_formula(&mut self) -> Option<&mut dyn packet::PacketFormula> { None }
    fn subscriptions(&self) -> author::Subscriptions<'_> { Default::default() }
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

    fn reset_clocks(&mut self, nodes: &mut [Box<dyn run::Node>]) {
        self.phase = Phase::ClockReset;
        while let Some(index) = self.clock_resets.first() {
            self.clock_resets.remove(index);
            self.run_node(nodes, index);
        }
    }

    #[inline]
    fn event_node(&mut self, nodes: &mut [Box<dyn run::Node>], index: usize) {
        if matches!(self.phase, Phase::BeforeEndOfPacket) && !self.pending.is_empty() { self.drain(nodes, index); }
        self.run_node(nodes, index);
    }

    #[inline]
    fn run_node(&mut self, nodes: &mut [Box<dyn run::Node>], index: usize) {
        if self.scopes.is_some_and(|s| !s.reaches(index, matches!(self.phase, Phase::Now))) { return; }
        let local = nodes[index].call(self);
        if local != 0 {
            self.pending.insert_mask(index / 64, local);
        }
    }

    fn drain(&mut self, nodes: &mut [Box<dyn run::Node>], through: usize) {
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

pub(super) trait Bind {
    fn visit_inputs(&self, visit: &mut dyn FnMut(&'static str, &SignalId));
    fn subscriptions(&self) -> author::Subscriptions<'_>;
    fn always_after(&self) -> bool;
    fn prepare(&mut self, ctx: &mut SignalContext, slot: usize);
    fn bind(self: Box<Self>, index: usize, slot: usize, edges: &mut [Wakes]) -> Box<dyn Node>;
}

impl Bind for Legacy {
    fn visit_inputs(&self, visit: &mut dyn FnMut(&'static str, &SignalId)) {
        let gate = self.0.gating_clock();
        if let Some(clock) = gate {
            assert!(self.0.dependencies().contains(clock),
                "{}: gating clock {clock} is not one of its dependencies", self.0.id());
        }
        for id in self.0.dependencies() {
            visit(if Some(id) == gate { "clock" } else { "" }, id);
        }
    }
    fn subscriptions(&self) -> author::Subscriptions<'_> { self.subscriptions() }
    fn always_after(&self) -> bool {
        self.0.after_packet_subscribed() && !self.0.after_packet_only_when_updated()
    }
    fn prepare(&mut self, ctx: &mut SignalContext, slot: usize) {
        self.0.resolve_dependencies(ctx);
        ctx.push_value_type(self.0.value_type(ctx));
        let snapshot = self.0.snapshot();
        ctx.numeric[slot].set(SignalContext::numeric_value(&snapshot));
        ctx.snapshots[slot] = snapshot;
    }
    fn bind(self: Box<Self>, index: usize, slot: usize, edges: &mut [Wakes]) -> Box<dyn Node> {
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
    fn packet_formula(&mut self) -> Option<&mut dyn PacketFormula> { self.legacy.0.packet_formula() }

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
            Clock(_) => signal.on_time_clock(ctx),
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
