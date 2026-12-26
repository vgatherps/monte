use super::*;
use pending::Reasons;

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
    Before,
    After,
    /// Reset clocks and packet impulses in the same cleanup pass.
    CandleCleanup,
    Inputs,
    /// An input changed during packet cleanup.
    AfterChange,
}

impl Phase<'_> {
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
    fn signal(&self) -> Option<&dyn Signal>;
    fn visit_inputs(&self, visit: &mut dyn FnMut(&SignalId));
}

pub(super) struct Run<'a> {
    phase: Phase<'a>,
    values: &'a mut author::Values,
    pending: &'a mut PendingSignals,
    staged: &'a mut [SignalUpdate],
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
        if !self.values.ctx.snapshot_by_index(index).unwrap().is_valid {
            return 0;
        }
        let both = SignalUpdate { value_dirty: true, validity_changed: true };
        wake.wake(self, both, false)
    }

    #[inline(always)]
    fn notify(&mut self, index: usize, update: SignalUpdate) {
        if self.filter.is_none_or(|filter| filter.selected[index]) {
            self.notes.push(SignalNotification {
                id: self.order[index].clone(),
                update,
            });
        }
    }

    #[inline]
    fn direct(&mut self, nodes: &mut [Box<dyn Node>], index: usize) {
        let local = nodes[index].call(self);
        if local != 0 {
            self.pending.insert_mask(index / 64, local);
        }
    }

    fn drain(&mut self, nodes: &mut [Box<dyn Node>], through: usize, after: bool) {
        let phase = self.phase;
        self.phase = if after {
            Phase::AfterChange
        } else {
            Phase::Inputs
        };
        while let Some((word, mut pending)) = self.pending.take_word(through) {
            let allowed = if word == through / 64 {
                u64::MAX >> (63 - through % 64)
            } else {
                u64::MAX
            };
            if !after && !self.started {
                self.values.ctx.advance_propagation_id();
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

trait Wake {
    fn wake(&self, run: &mut Run<'_>, update: SignalUpdate, after: bool) -> u64;
}

impl Wake for Mixed {
    #[inline(always)]
    fn wake(&self, run: &mut Run<'_>, update: SignalUpdate, after: bool) -> u64 {
        if !after && self.local.split != 0 {
            run.reasons[self.local.word].add(self.local.split, update);
        }
        for edge in &self.remote {
            run.pending.insert_mask(edge.word, edge.all);
            if !after && edge.split != 0 {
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
    fn wake(&self, _: &mut Run<'_>, _: SignalUpdate, _: bool) -> u64 {
        self.0
    }
}

impl Wake for One {
    fn wake(&self, run: &mut Run<'_>, _: SignalUpdate, _: bool) -> u64 {
        run.pending.insert_mask(self.word, self.mask);
        self.local
    }
}

impl Wake for Many {
    fn wake(&self, run: &mut Run<'_>, _: SignalUpdate, _: bool) -> u64 {
        for &(word, mask) in &self.remote {
            run.pending.insert_mask(word, mask);
        }
        self.local
    }
}

struct Fused<C: Calculation, W> {
    calc: C,
    index: usize,
    wake: W,
}

pub(super) trait Bind {
    fn outputs(&self) -> &'static [author::OutputSpec];
    fn visit_inputs(&self, visit: &mut author::InputVisitor<'_>);
    fn output_key(&self) -> Option<&'static str>;
    fn bind_outputs(&mut self, slots: &[usize]);
    fn after(&self) -> author::After;
    fn subscriptions(&self) -> author::Subscriptions<'_>;
    fn bind(self: Box<Self>, index: usize, ctx: &SignalContext, wake: Mixed) -> Box<dyn Node>;
}

impl<C: Calculation> Bind for C {
    fn outputs(&self) -> &'static [author::OutputSpec] {
        C::OUTPUTS
    }
    fn visit_inputs(&self, visit: &mut author::InputVisitor<'_>) {
        author::Ports::visit_inputs(self, visit);
    }
    fn output_key(&self) -> Option<&'static str> {
        C::OUTPUT_KEY
    }
    fn bind_outputs(&mut self, slots: &[usize]) {
        author::Ports::bind_outputs(self, slots);
    }
    fn after(&self) -> author::After {
        C::AFTER
    }
    fn subscriptions(&self) -> author::Subscriptions<'_> {
        Calculation::subscriptions(self)
    }
    fn bind(
        mut self: Box<Self>,
        index: usize,
        ctx: &SignalContext,
        wake: Mixed,
    ) -> Box<dyn Node> {
        self.resolve(ctx);
        if C::OUTPUTS.len() == 1 {
            author::Ports::bind_outputs(&mut *self, &[index]);
        }
        let local = wake.local.all;
        if wake.local.split != 0 || wake.remote.iter().any(|edge| edge.split != 0) {
            return fused(*self, index, wake);
        }
        match &*wake.remote {
            [] => fused(*self, index, Local(local)),
            [edge] => fused(*self, index, One {
                local,
                word: edge.word,
                mask: edge.all,
            }),
            edges => {
                let remote = edges.iter().map(|edge| (edge.word, edge.all)).collect();
                fused(*self, index, Many { local, remote })
            }
        }
    }
}

fn fused<C: Calculation, W: Wake + 'static>(
    calc: C,
    index: usize,
    wake: W,
) -> Box<dyn Node> {
    Box::new(Fused {
        calc,
        index,
        wake,
    })
}

impl<C: Calculation, W: Wake> Node for Fused<C, W> {
    fn signal(&self) -> Option<&dyn Signal> {
        None
    }

    fn visit_inputs(&self, visit: &mut dyn FnMut(&SignalId)) {
        self.calc.visit_inputs(&mut |_, id, _| visit(id));
    }

    fn call(&mut self, run: &mut Run<'_>) -> u64 {
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        let io = author::Io { values: run.values };
        match run.phase {
            Phase::Inputs => self.calc.on_inputs(io),
            Phase::AfterChange => self.calc.on_cleanup(io),
            Phase::Before => self.calc.on_before_end_of_packet(io),
            Phase::After => self.calc.on_after_packet(io),
            Phase::Book(event) => self.calc.on_book(io, event),
            Phase::MultiBook(event) => self.calc.on_book(io, &event.as_book_update()),
            Phase::Trade(event) => self.calc.on_trade(io, event),
            Phase::MarketData { event, .. } => self.calc.on_market_data(io, event),
            Phase::Now => self.calc.on_now(io),
            Phase::Startup => return run.startup(self.index, &self.wake),
            _ => return 0,
        };
        let after = matches!(run.phase, Phase::AfterChange | Phase::After);
        #[cfg(feature = "profiling")]
        let phase = match run.phase {
            Phase::Inputs => Some(ContextRefreshPhase::DependencyValue),
            Phase::Book(_) | Phase::MultiBook(_) | Phase::Trade(_) | Phase::MarketData { .. } => {
                Some(ContextRefreshPhase::Feed)
            }
            _ => None,
        };
        #[cfg(feature = "profiling")]
        run.record_callback(self.index, phase, start);
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        let updated = C::AFTER == author::After::Updated;
        if updated && !after && self.calc.wrote_output() {
            run.dirty.insert(self.index);
        }
        let update = self.calc.publish(&mut author::Publish {
            staged: run.staged,
            cleanup: (updated && matches!(run.phase, Phase::After)).then_some(&mut *run.dirty),
            values: run.values,
            index: self.index,
        });
        if !update.has_changes() {
            #[cfg(feature = "profiling")]
            if run.profile.enabled() && matches!(run.phase, Phase::Inputs | Phase::AfterChange) {
                run.profile.context_refresh_skipped += 1;
            }
            return 0;
        }
        #[cfg(feature = "profiling")]
        run.record_refresh(phase, start);
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        run.notify(self.index, update);
        let local = self.wake.wake(run, update, after);
        #[cfg(feature = "profiling")]
        run.record_publication(phase, start);
        local
    }
}

// Each output has the same inputs and subscriptions, but publishes in its own turn.
pub(super) struct Sibling {
    pub(super) index: usize,
    pub(super) inputs: Box<[SignalId]>,
    pub(super) wake: Mixed,
}

impl Node for Sibling {
    fn signal(&self) -> Option<&dyn Signal> {
        None
    }

    fn visit_inputs(&self, visit: &mut dyn FnMut(&SignalId)) {
        for id in &self.inputs {
            visit(id);
        }
    }

    fn call(&mut self, run: &mut Run<'_>) -> u64 {
        if matches!(run.phase, Phase::Startup) {
            return run.startup(self.index, &self.wake);
        }
        let update = std::mem::take(&mut run.staged[self.index]);
        if !update.has_changes() {
            return 0;
        }
        run.notify(self.index, update);
        let after = matches!(run.phase, Phase::AfterChange | Phase::After);
        self.wake.wake(run, update, after)
    }
}

pub(super) struct Legacy {
    pub(super) signal: Box<dyn Signal>,
    pub(super) index: usize,
    pub(super) after_update: bool,
    pub(super) wake: Mixed,
}

impl Legacy {
    #[inline(always)]
    fn publish(
        &self,
        run: &mut Run<'_>,
        update: SignalUpdate,
        phase: Option<ContextRefreshPhase>,
        after: bool,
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
                    Phase::Inputs | Phase::AfterChange | Phase::CandleCleanup
                )
            {
                run.profile.context_refresh_skipped += 1;
            }
            return 0;
        }
        if !after && self.after_update {
            run.dirty.insert(self.index);
        }
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        run.values.ctx
            .update_snapshot(self.index, self.signal.snapshot());
        #[cfg(feature = "profiling")]
        run.record_refresh(phase, start);
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        run.notify(self.index, update);
        let local = self.wake.wake(run, update, after);
        #[cfg(feature = "profiling")]
        run.record_publication(phase, start);
        local
    }
}

impl Node for Legacy {
    fn signal(&self) -> Option<&dyn Signal> {
        Some(self.signal.as_ref())
    }

    fn visit_inputs(&self, visit: &mut dyn FnMut(&SignalId)) {
        self.signal.dependencies().iter().for_each(visit);
    }

    fn call(&mut self, run: &mut Run<'_>) -> u64 {
        use Phase::*;
        if matches!(run.phase, Inputs) {
            let mut local = 0;
            let reasons = run.reasons[self.index / 64].take(self.index);
            if reasons.value_dirty {
                #[cfg(feature = "profiling")]
                let start = profile_start(run.profile.enabled());
                let update = self.signal.on_signal_update(&run.values.ctx);
                #[cfg(feature = "profiling")]
                run.record_callback(
                    self.index,
                    Some(ContextRefreshPhase::DependencyValue),
                    start,
                );
                local |= self.publish(
                    run,
                    update,
                    Some(ContextRefreshPhase::DependencyValue),
                    false,
                );
            }
            if reasons.validity_changed {
                #[cfg(feature = "profiling")]
                let start = profile_start(run.profile.enabled());
                let update = self.signal.on_signal_valid_update(&run.values.ctx);
                #[cfg(feature = "profiling")]
                run.record_callback(
                    self.index,
                    Some(ContextRefreshPhase::DependencyValid),
                    start,
                );
                local |= self.publish(
                    run,
                    update,
                    Some(ContextRefreshPhase::DependencyValid),
                    false,
                );
            }
            return local;
        }
        self.direct(run)
    }
}

impl Legacy {
    fn direct(&mut self, run: &mut Run<'_>) -> u64 {
        use Phase::*;
        #[cfg(feature = "profiling")]
        let start = profile_start(run.profile.enabled());
        let ctx = &run.values.ctx;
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
                return self.wake.wake(run, both, false);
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
            Before => signal.on_before_end_of_packet(ctx),
            After => signal.on_after_packet(ctx),
            AfterChange => signal.on_after_packet_signal_changed(ctx),
            Inputs => unreachable!(),
        };
        let phase = run.phase.feed_kind().map(|_| ContextRefreshPhase::Feed);
        #[cfg(feature = "profiling")]
        run.record_callback(self.index, phase, start);
        let after = matches!(run.phase, After | AfterChange | CandleCleanup);
        self.publish(run, update, phase, after)
    }
}

impl SignalGraph {
    pub(super) fn dispatch(&mut self, phase: Phase<'_>, notes: &mut Vec<SignalNotification>) {
        use Phase::*;
        let nodes = &mut self.signals;
        let mut run = Run {
            phase,
            values: &mut self.values,
            pending: &mut self.pending,
            staged: &mut self.staged,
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
                    run.direct(nodes, index);
                }
                &[]
            }
            Before => {
                for &index in &self.before_end_of_packet_subscribers {
                    run.drain(nodes, index, false);
                    run.direct(nodes, index);
                }
                &[]
            }
            After | CandleCleanup => {
                run.phase = After;
                let mut always = self
                    .always_after_packet_subscribers
                    .iter()
                    .copied()
                    .peekable();
                loop {
                    let index = match (always.peek(), run.dirty.first()) {
                        (Some(&a), Some(d)) if d < a => d,
                        (Some(_), _) => always.next().unwrap(),
                        (None, Some(d)) => d,
                        (None, None) => break,
                    };
                    run.dirty.remove(index);
                    run.direct(nodes, index);
                }
                if matches!(phase, CandleCleanup) {
                    run.phase = CandleCleanup;
                    for &index in &self.time_clock_subscribers {
                        run.direct(nodes, index);
                    }
                }
                if !run.pending.is_empty() {
                    run.drain(nodes, usize::MAX, true);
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
                run.values.ctx.advance_feed_event_id();
                if let Some(indices) = indices {
                    indices
                } else {
                    for id in ids {
                        if let Some(&index) = self.signal_indices.get(id) {
                            run.direct(nodes, index);
                        }
                    }
                    // A foreign feed can omit a sibling or list it before the lead.
                    for index in 0..run.staged.len() {
                        if run.staged[index].has_changes() {
                            run.direct(nodes, index);
                        }
                    }
                    &[]
                }
            }
            Inputs | AfterChange => unreachable!(),
        };
        for &index in indices {
            run.direct(nodes, index);
        }
        if !run.pending.is_empty() {
            #[cfg(feature = "profiling")]
            let start = profile_start(run.profile.enabled());
            run.drain(nodes, usize::MAX, false);
            #[cfg(feature = "profiling")]
            if let (Some(kind), Some(start)) = (run.event, start) {
                run.profile
                    .event_profile_mut(kind)
                    .dependency_total
                    .record(start.elapsed());
            }
        }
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
            None if matches!(self.phase, Phase::After) => {
                self.profile.record_after_packet_callback(id, elapsed)
            }
            None if matches!(self.phase, Phase::AfterChange) => {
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
