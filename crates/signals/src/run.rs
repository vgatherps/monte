use crate::context::SignalContext;
use crate::data::{Data, bit};
use crate::event_scope::EventScopes;
use crate::nodes::{ColdFrame, Frame, Nodes};
use crate::packet::PacketPlan;
use crate::*;
use std::cell::Cell;

pub(super) struct Engine {
    nodes: Nodes,
    pub data: Data,
    pub context: SignalContext,
    pub order: Vec<SignalId>,
    pub outputs: Vec<SignalId>,
    pub notification_filter: Option<NotificationFilter>,
    pub pending: Vec<u64>,
    pub after: Vec<u64>,
    resets: Vec<u64>,
    pub packet_plan: Option<PacketPlan>,
    #[cfg(feature = "profiling")]
    pub profile: SignalGraphProfile,
}

#[derive(Clone, Copy)]
enum Phase {
    Run,
    Tail,
    Cleanup,
}

struct Pass<'a> {
    frame: Frame<'a>,
    pending: &'a [Cell<u64>],
    bits: &'a [Cell<data::OutputBits>],
    nodes: &'a Nodes,
    batch: Option<&'a mut PacketPlan>,
    #[cfg(feature = "profiling")]
    profile: &'a mut SignalGraphProfile,
    #[cfg(feature = "profiling")]
    order: &'a [SignalId],
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // A caller can catch a panic and reuse the graph with a different event.
            for word in self.pending {
                word.set(0);
            }
            if let Some(plan) = &mut self.batch {
                plan.batching = false;
                plan.deferred.fill(0);
                plan.first = plan.masks.len();
            }
            for word in self.bits {
                word.set(data::OutputBits {
                    written: 0,
                    ..word.get()
                });
            }
        }
    }
}

fn pop(word: usize, bits: &mut u64) -> usize {
    let i = word * 64 + bits.trailing_zeros() as usize;
    *bits &= *bits - 1;
    i
}

impl Pass<'_> {
    #[inline(always)]
    fn call(&mut self, i: usize, word: usize, phase: Phase) -> u64 {
        let arena = self.frame.cold.nodes;
        let table = match phase {
            Phase::Run | Phase::Tail => &self.nodes.run,
            Phase::Cleanup => &self.nodes.cleanup,
        };
        #[cfg(feature = "profiling")]
        let start = self.profile.enabled().then(Instant::now);
        // SAFETY: seeds and reader masks name installed callbacks. Both tables
        // pair each callback with its own signal's node.
        let local = unsafe {
            let target = table.get_unchecked(i);
            (target.handler)(arena.add(target.node as usize), word as u32, &self.frame)
        };
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.record(i, phase, start);
        }
        local
    }

    fn run<const CLEANUP: bool, const BATCH: bool>(&mut self, first: usize) {
        let phase = if CLEANUP { Phase::Cleanup } else { Phase::Run };
        for (word, slot) in self.pending.iter().enumerate().skip(first) {
            let mut bits = slot.get();
            if bits == 0 {
                continue;
            }
            let allowed = if CLEANUP {
                self.nodes.cleanup_mask[word]
            } else if BATCH {
                !self.batch.as_ref().unwrap().masks[word]
            } else {
                u64::MAX
            };
            // Callbacks only wake later bits, and return the ones in this word.
            while bits & allowed != 0 {
                let i = word * 64 + (bits & allowed).trailing_zeros() as usize;
                bits &= !bit(i);
                bits |= self.call(i, word, phase);
            }
            slot.set(0);
            if BATCH && bits != 0 {
                let batch = self.batch.as_mut().unwrap();
                batch.first = batch.first.min(word);
                batch.deferred[word] |= bits;
            }
        }
    }

    fn sweep(&mut self, due: &[Cell<u64>], scopes: Option<&EventScopes>) -> usize {
        let mut first = due.len();
        for (word, slot) in due.iter().enumerate() {
            let active = scopes.map_or(u64::MAX, |s| s.active[word]);
            let mut bits = slot.get() & active;
            if bits == 0 {
                continue;
            }
            slot.set(slot.get() & !active);
            first = first.min(word);
            while bits != 0 {
                let i = pop(word, &mut bits);
                self.call(i, word, Phase::Tail);
            }
        }
        first
    }

    #[cfg(feature = "profiling")]
    fn record(&mut self, i: usize, phase: Phase, start: Instant) {
        let elapsed = start.elapsed();
        let (owner, route) = self.nodes.profile[i];
        let id = &self.order[owner];
        match phase {
            Phase::Tail => return self.profile.record_after_packet_callback(id, elapsed),
            Phase::Cleanup => return self.profile.record_after_packet_signal_change(id, elapsed),
            Phase::Run => {}
        }
        let event = match self.frame.cold.event {
            Event::Book(_) | Event::Books { .. } => Some(SignalEventKind::Book),
            Event::Trade(_) => Some(SignalEventKind::Trade),
            Event::Scalar(_) => Some(SignalEventKind::Scalar),
            Event::Raw(_) => Some(SignalEventKind::MarketDataUpdate),
            _ => None,
        };
        match route {
            Route::Book | Route::MultiBook | Route::Trade | Route::Scalar | Route::MarketData => {
                self.profile.record_feed_callback(id, elapsed);
                self.profile
                    .event_profile_mut(event.unwrap())
                    .feed_callback
                    .record(elapsed);
            }
            Route::Clock => self.profile.record_time_clock_callback(id, elapsed),
            _ => {
                self.profile.record_signal_update(id, elapsed);
                if let Some(kind) = event {
                    self.profile
                        .event_profile_mut(kind)
                        .dependency_value_callback
                        .record(elapsed);
                }
            }
        }
    }
}

impl Engine {
    pub fn new(
        nodes: Nodes,
        data: Data,
        context: SignalContext,
        order: Vec<SignalId>,
        outputs: Vec<SignalId>,
    ) -> Self {
        let words = nodes.run.len().div_ceil(64);
        Self {
            nodes,
            data,
            context,
            order,
            outputs,
            notification_filter: None,
            pending: vec![0; words],
            after: vec![0; words],
            resets: vec![0; words],
            packet_plan: None,
            #[cfg(feature = "profiling")]
            profile: SignalGraphProfile::default(),
        }
    }

    #[inline]
    fn pass(&mut self, event: Event<'_>, run: impl FnOnce(&mut Pass<'_>)) {
        let pending = Cell::from_mut(self.pending.as_mut_slice()).as_slice_of_cells();
        let bits = Cell::from_mut(self.data.bits.as_mut_slice()).as_slice_of_cells();
        let cold = ColdFrame {
            event,
            ctx: &self.context,
            nodes: self.nodes.arena.base(),
            after: Cell::from_mut(self.after.as_mut_slice()).as_slice_of_cells(),
            resets: Cell::from_mut(self.resets.as_mut_slice()).as_slice_of_cells(),
        };
        run(&mut Pass {
            frame: Frame {
                data: self.data.arena.base(),
                bits: bits.as_ptr(),
                pending: pending.as_ptr(),
                cold: &cold,
            },
            pending,
            bits,
            nodes: &self.nodes,
            batch: self.packet_plan.as_mut(),
            #[cfg(feature = "profiling")]
            profile: &mut self.profile,
            #[cfg(feature = "profiling")]
            order: &self.order,
        });
    }

    fn seed(&mut self, mask: &[Edge], enabled: Option<&[u64]>) -> usize {
        let mut first = self.pending.len();
        for edge in mask {
            let bits = edge.mask & enabled.map_or(u64::MAX, |words| words[edge.word]);
            if bits != 0 {
                first = first.min(edge.word);
                self.pending[edge.word] |= bits;
            }
        }
        first
    }

    pub fn start(&mut self, mask: &[Edge]) {
        let first = self.seed(mask, None);
        self.pass(Event::None, |pass| pass.run::<false, false>(first));
        for word in &mut self.data.bits {
            word.written = 0;
        }
    }

    pub fn event(&mut self, event: Event<'_>, mask: &[Edge], notes: &mut Vec<SignalNotification>) {
        let first = self.seed(mask, None);
        self.run(event, first, notes);
    }

    pub fn run(&mut self, event: Event<'_>, first: usize, notes: &mut Vec<SignalNotification>) {
        if first == self.pending.len() {
            return;
        }
        self.pass(event, |pass| {
            if pass.batch.as_ref().is_some_and(|plan| plan.batching) {
                pass.run::<false, true>(first);
            } else {
                pass.run::<false, false>(first);
            }
        });
        self.complete(notes);
    }

    pub fn tail_is_empty(&self) -> bool {
        self.after.iter().chain(&self.resets).all(|&word| word == 0)
    }

    pub fn finish(
        &mut self,
        candle: bool,
        scopes: Option<&EventScopes>,
        notes: &mut Vec<SignalNotification>,
    ) {
        self.pass(Event::None, |pass| {
            let cold = pass.frame.cold;
            if !candle {
                let first = pass.sweep(cold.resets, scopes);
                pass.run::<false, false>(first);
            }
            // Packet-end callbacks must see their inputs before cleanup propagates.
            let mut first = pass.sweep(cold.after, scopes);
            if candle {
                first = first.min(pass.sweep(cold.resets, scopes));
            }
            pass.run::<true, false>(first);
        });
        self.complete(notes);
    }

    fn complete(&mut self, notes: &mut Vec<SignalNotification>) {
        for (word, bits) in self.data.bits.iter_mut().enumerate() {
            if bits.written == 0 {
                continue;
            }
            let mut written = std::mem::take(&mut bits.written);
            if let Some(filter) = &self.notification_filter {
                written &= filter.selected[word];
            }
            while written != 0 {
                let i = pop(word, &mut written);
                notes.push(SignalNotification {
                    id: self.outputs[i].clone(),
                });
            }
        }
    }
}

impl SignalGraph {
    fn feed_event(
        &mut self,
        feed: &Feed,
        event: Event<'_>,
        route: Route,
        ids: &[SignalId],
        notes: &mut Vec<SignalNotification>,
    ) {
        if ids.is_empty() {
            return;
        }
        if let Some(slot) = feed.subscriptions().graph_slot(self.id) {
            let masks = &self.feed_masks[slot];
            let mask = match route {
                Route::Book => &masks.book,
                Route::MultiBook => &masks.books,
                Route::Trade => &masks.trade,
                Route::Scalar => &masks.scalar,
                _ => unreachable!(),
            };
            return self.engine.event(event, mask, notes);
        }
        let mut first = self.engine.pending.len();
        for id in ids {
            let Some(&node) = self.node_indices.get(id) else {
                continue;
            };
            let subs = &self.subscriptions[node];
            let callback = subs.bit(route).or_else(|| {
                if route == Route::MultiBook {
                    subs.bit(Route::Book)
                } else {
                    None
                }
            });
            if let Some(i) = callback {
                first = first.min(i / 64);
                self.engine.pending[i / 64] |= bit(i);
            }
        }
        self.engine.run(event, first, notes);
    }

    pub(super) fn book_event(
        &mut self,
        event: &FeedBookUpdate<'_>,
        notes: &mut Vec<SignalNotification>,
    ) {
        self.feed_event(
            event.feed,
            Event::Book(event),
            Route::Book,
            event.feed.subscriptions().book_update_subscribers(),
            notes,
        );
    }

    pub(super) fn multi_book_event(
        &mut self,
        batch: &FeedMultiLevelBookUpdate<'_>,
        notes: &mut Vec<SignalNotification>,
    ) {
        let ids = batch.feed.subscriptions().book_update_subscribers();
        if ids.is_empty() {
            return;
        }
        let last = &batch.as_book_update();
        self.feed_event(
            batch.feed,
            Event::Books { batch, last },
            Route::MultiBook,
            ids,
            notes,
        );
    }

    pub(super) fn trade_event(
        &mut self,
        event: &FeedTradeUpdate<'_>,
        notes: &mut Vec<SignalNotification>,
    ) {
        self.feed_event(
            event.feed,
            Event::Trade(event),
            Route::Trade,
            event.feed.subscriptions().trade_update_subscribers(),
            notes,
        );
    }

    pub(super) fn scalar_event(
        &mut self,
        event: &FeedScalarUpdate<'_>,
        notes: &mut Vec<SignalNotification>,
    ) {
        self.feed_event(
            event.feed,
            Event::Scalar(event),
            Route::Scalar,
            event.feed.subscriptions().scalar_update_subscribers(),
            notes,
        );
    }

    pub(super) fn orders_event(
        &mut self,
        instrument: &InstrumentId,
        feed: Option<&Feed>,
        delivery: own_orders::Delivery,
        notes: &mut Vec<SignalNotification>,
    ) {
        let Some(subscribers) = self.own_resting_order_subscribers.get(instrument) else {
            return;
        };
        let first = self.engine.seed(
            subscribers.targets(delivery),
            self.event_scopes.as_ref().map(|s| s.active.as_slice()),
        );
        self.engine.run(
            Event::Orders(&OwnOrdersUpdate { instrument, feed }),
            first,
            notes,
        );
    }

    pub(super) fn now_event(&mut self, notes: &mut Vec<SignalNotification>) {
        let first = self.engine.seed(
            &self.now,
            self.event_scopes.as_ref().map(|s| s.advanced.as_slice()),
        );
        self.engine.run(Event::None, first, notes);
    }

    pub(super) fn before_event(&mut self, notes: &mut Vec<SignalNotification>) {
        let first = self.engine.seed(
            &self.before,
            self.event_scopes.as_ref().map(|s| s.active.as_slice()),
        );
        self.engine.run(Event::None, first, notes);
    }

    pub(super) fn clock_event(&mut self, intervals: &[u64], notes: &mut Vec<SignalNotification>) {
        let mut first = self.engine.pending.len();
        for ns in intervals {
            if let Some(mask) = self.clocks.get(ns) {
                first = first.min(self.engine.seed(mask, None));
            }
        }
        self.engine.run(Event::None, first, notes);
    }

    pub(super) fn candle_event(
        &mut self,
        instrument: &InstrumentId,
        event: &Candle,
        notes: &mut Vec<SignalNotification>,
    ) {
        if let Some(mask) = self.candles.get(instrument) {
            self.engine.event(Event::Candle(event), mask, notes);
        }
    }
}
