use crate::context::SignalContext;
use crate::data::{Arena, Data, bit};
use crate::event_scope::EventScopes;
use crate::nodes::{Frame, Handler, Nodes};
use crate::packet::PacketPlan;
use crate::*;
use std::cell::Cell;

pub(super) struct Engine {
    /// The signals themselves. Apart from `nodes`, so a pass can borrow both.
    arena: Arena,
    nodes: Nodes,
    pub data: Data,
    pub context: SignalContext,
    pub order: Vec<SignalId>,
    pub outputs: Vec<SignalId>,
    pub notification_filter: Option<NotificationFilter>,
    pub pending: Vec<u64>,
    /// Callbacks that may run now. Only a [`ClockGate`](crate::nodes::ClockGate) changes it.
    gates: Vec<u64>,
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
    arena: *mut u8,
    nodes: &'a Nodes,
    held: Option<&'a [u64]>,
    #[cfg(feature = "profiling")]
    profile: &'a mut SignalGraphProfile,
    #[cfg(feature = "profiling")]
    order: &'a [SignalId],
}

fn pop(bits: &mut u64) -> usize {
    let i = bits.trailing_zeros() as usize;
    *bits &= *bits - 1;
    i
}

impl Pass<'_> {
    /// Runs callback `i` of the block for `word`.
    #[inline(always)]
    fn call(
        &mut self,
        (word, i): (usize, usize),
        handlers: &[Handler; 64],
        offsets: &[u32; 64],
        phase: Phase,
    ) -> u64 {
        #[cfg(feature = "profiling")]
        let start = self.profile.enabled().then(Instant::now);
        // SAFETY: the builder stored each handler beside its own signal's node.
        let woken = unsafe {
            let node = self.arena.add(offsets[i] as usize);
            handlers[i](node, &self.frame)
        };
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.record(word * 64 + i, phase, start);
        }
        #[cfg(not(feature = "profiling"))]
        let _ = (word, phase);
        woken
    }

    #[inline(always)]
    fn run(&mut self, first: usize, phase: Phase) {
        let handlers = match phase {
            Phase::Cleanup => &self.nodes.cleanup,
            Phase::Run | Phase::Tail => &self.nodes.handlers,
        };
        for word in first..self.frame.pending.len() {
            let slot = &self.frame.pending[word];
            let mut bits = slot.get();
            if bits == 0 {
                continue;
            }
            let (handlers, offsets) = (&handlers[word], &self.nodes.offsets[word]);
            let allowed = self.held.map_or(u64::MAX, |held| !held[word]);
            let gate = &self.frame.gates[word];
            loop {
                let active = bits & allowed & gate.get();
                if active == 0 {
                    break;
                }
                let i = active.trailing_zeros() as usize;
                bits &= !bit(i);
                bits |= self.call((word, i), handlers, offsets, phase);
            }
            // Held callbacks stay pending until the packet's last update has run.
            // Whatever could open the other gates has run, so drop what they blocked.
            slot.set(bits & !allowed);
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
            let nodes = self.nodes;
            let (handlers, offsets) = (&nodes.handlers[word], &nodes.offsets[word]);
            let mut woken = 0;
            while bits != 0 {
                let i = pop(&mut bits);
                woken |= self.call((word, i), handlers, offsets, Phase::Tail);
            }
            let pending = &self.frame.pending[word];
            pending.set(pending.get() | woken);
        }
        first
    }

    #[cfg(feature = "profiling")]
    fn record(&mut self, i: usize, phase: Phase, start: Instant) {
        let elapsed = start.elapsed();
        let Some((owner, route)) = self.nodes.profile[i] else {
            return;
        };
        let id = &self.order[owner];
        match phase {
            Phase::Tail => return self.profile.record_after_packet_callback(id, elapsed),
            Phase::Cleanup => return self.profile.record_after_packet_signal_change(id, elapsed),
            Phase::Run => {}
        }
        let event = match self.frame.event {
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
        arena: Arena,
        nodes: Nodes,
        data: Data,
        context: SignalContext,
        order: Vec<SignalId>,
        outputs: Vec<SignalId>,
        gates: Vec<u64>,
    ) -> Self {
        let words = nodes.handlers.len();
        assert_eq!(gates.len(), words);
        assert!(nodes.edges.iter().all(|edge| edge.word < words));
        Self {
            arena,
            nodes,
            data,
            context,
            order,
            outputs,
            notification_filter: None,
            pending: vec![0; words],
            gates,
            after: vec![0; words],
            resets: vec![0; words],
            packet_plan: None,
            #[cfg(feature = "profiling")]
            profile: SignalGraphProfile::default(),
        }
    }

    /// Wake every reader whether or not its clock is on, to compare against.
    #[cfg(test)]
    pub fn ungate(&mut self) {
        use crate::nodes::{clock_gate, idle};
        self.gates.fill(u64::MAX);
        for block in self
            .nodes
            .handlers
            .iter_mut()
            .chain(&mut self.nodes.cleanup)
        {
            for handler in block {
                if std::ptr::fn_addr_eq(*handler, clock_gate as Handler) {
                    *handler = idle;
                }
            }
        }
    }

    #[inline]
    fn pass<'a>(&'a mut self, event: Event<'a>) -> Pass<'a> {
        let arena = self.arena.base();
        let pending = Cell::from_mut(self.pending.as_mut_slice()).as_slice_of_cells();
        let bits = Cell::from_mut(self.data.bits.as_mut_slice()).as_slice_of_cells();
        Pass {
            frame: Frame {
                data: self.data.arena.base(),
                bits: bits.as_ptr(),
                pending,
                gates: Cell::from_mut(self.gates.as_mut_slice()).as_slice_of_cells(),
                event,
                ctx: &self.context,
                after: Cell::from_mut(self.after.as_mut_slice()).as_slice_of_cells(),
                resets: Cell::from_mut(self.resets.as_mut_slice()).as_slice_of_cells(),
                edges: &self.nodes.edges,
            },
            arena,
            nodes: &self.nodes,
            held: self
                .packet_plan
                .as_ref()
                .filter(|p| p.batching)
                .map(|p| p.masks.as_slice()),
            #[cfg(feature = "profiling")]
            profile: &mut self.profile,
            #[cfg(feature = "profiling")]
            order: &self.order,
        }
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
        self.pass(Event::None).run(first, Phase::Run);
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
        self.pass(event).run(first, Phase::Run);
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
        let mut pass = self.pass(Event::None);
        if !candle {
            let first = pass.sweep(pass.frame.resets, scopes);
            if first != pass.frame.pending.len() {
                pass.run(first, Phase::Run);
                self.complete(notes);
                pass = self.pass(Event::None);
            }
        }
        // Packet-end callbacks must see their inputs before cleanup propagates.
        let mut first = pass.sweep(pass.frame.after, scopes);
        if candle {
            first = first.min(pass.sweep(pass.frame.resets, scopes));
        }
        if first != pass.frame.pending.len() {
            pass.run(first, Phase::Cleanup);
            self.complete(notes);
        }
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
                let i = word * 64 + pop(&mut written);
                notes.push(SignalNotification {
                    id: self.outputs[i].clone(),
                });
            }
        }
    }
}

impl SignalGraph {
    pub(super) fn orders_event(
        &mut self,
        instrument: &InstrumentId,
        feed: Option<&Feed>,
        notes: &mut Vec<SignalNotification>,
    ) {
        let Some(subscribers) = self.own_resting_order_subscribers.get(instrument) else {
            return;
        };
        let first = self.engine.seed(
            subscribers,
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
