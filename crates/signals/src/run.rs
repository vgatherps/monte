use crate::data::{Data, bit};
use crate::nodes::{Frame, Handler, Handlers, Nodes, Target};
use crate::packet::PacketPlan;
use crate::*;
use crate::context::SignalContext;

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
    pub packet_plan: Option<Box<PacketPlan>>,
    pub batching: bool,
    #[cfg(feature = "profiling")]
    pub profile: SignalGraphProfile,
}

struct Dispatch<'a> {
    frame: Frame<'a>,
    tables: &'a [&'static Handlers],
    change: &'a [Target],
    cleanup: &'a [Target],
    batch: Option<&'a mut PacketPlan>,
    #[cfg(feature = "profiling")]
    profile: &'a mut SignalGraphProfile,
    #[cfg(feature = "profiling")]
    order: &'a [SignalId],
    #[cfg(feature = "profiling")]
    event: Option<SignalEventKind>,
}

impl Dispatch<'_> {
    #[inline(always)]
    fn block<const LIMITED: bool, const BATCH: bool, const TIMED: bool>(
        &mut self, block: usize, table: &[Target], through: u64,
    ) {
        // SAFETY: pending has one word per block. Handlers return local readers
        // and write only to later blocks, so the word stays in a register.
        let slot = unsafe { self.frame.pending.add(block) };
        let word = unsafe { *slot };
        if word & through == 0 { return; }
        // Take the word before calling user code: a caught panic must not retry it.
        unsafe { *slot = 0; }
        let deferred = if BATCH { self.batch.as_ref().unwrap().masks[block] & through } else { 0 };
        let left = if deferred == 0 {
            self.run_word::<LIMITED, false, TIMED>(block, table, word, through)
        } else {
            let left = self.run_word::<true, true, TIMED>(block, table, word, through & !deferred);
            self.batch.as_mut().unwrap().defer(block, left & deferred);
            left
        };
        if LIMITED { unsafe { *slot = left & !through; } }
    }

    #[inline(always)]
    fn run_word<const LIMITED: bool, const DEFER: bool, const TIMED: bool>(
        &mut self, block: usize, table: &[Target], mut word: u64, allowed: u64,
    ) -> u64 {
        loop {
            let next = if LIMITED { word & allowed } else { word };
            if next == 0 { return word; }
            let index = block * 64 + next.trailing_zeros() as usize;
            // Only deferred nodes can leave a lower bit set.
            if DEFER { word ^= next & next.wrapping_neg(); } else { word &= word - 1; }
            #[cfg(feature = "profiling")]
            let start = TIMED.then(Instant::now);
            // SAFETY: every pending index names a node with a matching handler and offset.
            unsafe {
                let target = *table.get_unchecked(index);
                let node = self.frame.nodes.add(target.offset as usize);
                word |= (target.handler)(node, &self.frame);
            }
            #[cfg(feature = "profiling")]
            if let Some(start) = start { self.record_change(index, table, start); }
        }
    }

    fn drain<const BATCH: bool, const TIMED: bool>(&mut self, first: usize, end: usize, table: &[Target]) {
        for block in first..end {
            self.block::<false, BATCH, TIMED>(block, table, u64::MAX);
        }
    }

    #[inline]
    fn visit_subscribers<const BATCH: bool, const TIMED: bool, const SETTLE: bool>(
        &mut self, subscribers: impl Iterator<Item = usize>,
        invoke: impl Fn(&Handlers, *mut u8, &Frame<'_>) -> u64,
        #[cfg(feature = "profiling")] kind: Callback,
    ) {
        let mut first = 0;
        for index in subscribers {
            // Feed subscription indices are public input. Check before indexing any word.
            let table = self.tables[index];
            let block = index / 64;
            if SETTLE {
                // A foreign feed can go backwards. Its direct call can put work
                // back in any block from this one on, but never in an earlier one.
                if first < block { self.drain::<BATCH, TIMED>(first, block, self.change); }
                first = block;
                let limit = u64::MAX >> (63 - index % 64);
                self.block::<true, BATCH, TIMED>(block, self.change, limit);
            }
            // SAFETY: the table and offset belong to the same installed node.
            unsafe {
                let ptr = self.frame.nodes.add(self.change[index].offset as usize);
                #[cfg(feature = "profiling")]
                let start = TIMED.then(Instant::now);
                let local = invoke(table, ptr, &self.frame);
                *self.frame.pending.add(block) |= local;
                #[cfg(feature = "profiling")]
                if let Some(start) = start { self.record_event(index, kind, start); }
            }
        }
        #[cfg(feature = "profiling")]
        let start = TIMED.then(Instant::now);
        self.drain::<BATCH, TIMED>(first, self.change.len().div_ceil(64), self.change);
        #[cfg(feature = "profiling")]
        if let (Some(start), Some(kind)) = (start, self.event) {
            self.profile.event_profile_mut(kind).dependency_total.record(start.elapsed());
        }
    }

    fn direct<const TIMED: bool>(&mut self, index: usize, handler: Handler) {
        #[cfg(feature = "profiling")]
        let start = TIMED.then(Instant::now);
        // SAFETY: only handlers from this node's own table are passed here.
        unsafe {
            let ptr = self.frame.nodes.add(self.change[index].offset as usize);
            *self.frame.pending.add(index / 64) |= handler(ptr, &self.frame);
        }
        #[cfg(feature = "profiling")]
        if let Some(start) = start {
            self.profile.record_after_packet_callback(&self.order[index], start.elapsed());
        }
    }

    fn tail<const TIMED: bool>(&mut self, candle: bool, scopes: Option<&event_scope::EventScopes>) {
        let blocks = self.tables.len().div_ceil(64);
        let reset = |pass: &mut Self| {
            for block in 0..blocks {
                // SAFETY: one reset word per node block; clocks schedule themselves.
                let mut word = unsafe { pass.frame.resets.add(block).replace(0) };
                while word != 0 {
                    let i = pop(block, &mut word);
                    if candle || scopes.is_none_or(|s| s.reaches(i, false)) {
                        pass.direct::<TIMED>(i, pass.tables[i].clock_reset.unwrap());
                    }
                }
            }
        };
        // All packet handlers must see their inputs before cleanup propagates.
        match scopes {
            None => self.after_packet::<TIMED>(blocks, |_| true),
            Some(scopes) => self.after_packet::<TIMED>(blocks, |i| scopes.reaches(i, false)),
        }
        if candle { reset(self); }
        self.drain::<false, TIMED>(0, blocks, self.cleanup);
    }

    fn after_packet<const TIMED: bool>(&mut self, blocks: usize, active: impl Fn(usize) -> bool) {
        for block in 0..blocks {
            // SAFETY: one after word per node block; only subscribed nodes set bits.
            let slot = unsafe { self.frame.after.add(block) };
            let mut word = unsafe { slot.replace(0) };
            while word != 0 {
                let i = pop(block, &mut word);
                if active(i) {
                    self.direct::<TIMED>(i, self.tables[i].after_packet.unwrap());
                } else {
                    // A startup capture can precede the first packet of its scope.
                    unsafe { *slot |= bit(i); }
                }
            }
        }
    }
}

fn pop(block: usize, word: &mut u64) -> usize {
    let i = block * 64 + word.trailing_zeros() as usize;
    *word &= *word - 1;
    i
}

impl Engine {
    pub fn new(nodes: Nodes, data: Data, context: SignalContext, order: Vec<SignalId>, outputs: Vec<SignalId>) -> Self {
        let blocks = order.len().div_ceil(64);
        Self {
            nodes, data, context, order, outputs, notification_filter: None,
            pending: vec![0; blocks], after: vec![0; blocks], resets: vec![0; blocks],
            packet_plan: None, batching: false,
            #[cfg(feature = "profiling")]
            profile: SignalGraphProfile::default(),
        }
    }

    fn dispatch(&mut self) -> Dispatch<'_> {
        Dispatch {
            frame: Frame {
                ctx: &self.context, nodes: self.nodes.arena.base(), data: self.data.arena.base(),
                valid: self.data.valid.as_mut_ptr(), changed: self.data.changed.as_mut_ptr(),
                flipped: self.data.flipped.as_mut_ptr(), pending: self.pending.as_mut_ptr(),
                after: self.after.as_mut_ptr(), resets: self.resets.as_mut_ptr(),
            },
            tables: &self.nodes.handlers, change: &self.nodes.change, cleanup: &self.nodes.cleanup,
            batch: if self.batching { self.packet_plan.as_deref_mut() } else { None },
            #[cfg(feature = "profiling")]
            profile: &mut self.profile,
            #[cfg(feature = "profiling")]
            order: &self.order,
            #[cfg(feature = "profiling")]
            event: None,
        }
    }

    pub fn start(&mut self) {
        let mut pass = self.dispatch();
        for (index, table) in pass.tables.iter().enumerate() {
            if let Some(handler) = table.startup { pass.direct::<false>(index, handler); }
        }
        pass.drain::<false, false>(0, pass.change.len().div_ceil(64), pass.change);
        self.data.changed.fill(0);
        self.data.flipped.fill(0);
    }

    fn deliver<const SETTLE: bool>(&mut self, subscribers: impl Iterator<Item = usize>,
        invoke: impl Fn(&Handlers, *mut u8, &Frame<'_>) -> u64,
        #[cfg(feature = "profiling")] kind: Callback,
        notes: &mut Vec<SignalNotification>,
    ) {
        let mut pass = self.dispatch();
        #[cfg(feature = "profiling")]
        if let Callback::Feed(event) = kind { pass.event = Some(event); }
        macro_rules! choose_loop {
            ($timed:literal) => {
                if pass.batch.is_some() {
                    pass.visit_subscribers::<true, $timed, SETTLE>(subscribers, invoke, #[cfg(feature = "profiling")] kind);
                } else {
                    pass.visit_subscribers::<false, $timed, SETTLE>(subscribers, invoke, #[cfg(feature = "profiling")] kind);
                }
            };
        }
        #[cfg(feature = "profiling")]
        if pass.profile.enabled() {
            choose_loop!(true);
            return self.complete(notes);
        }
        choose_loop!(false);
        self.complete(notes);
    }

    pub fn tail_is_empty(&self) -> bool {
        self.after.iter().chain(&self.resets).all(|&word| word == 0)
    }

    pub fn finish(&mut self, candle: bool, scopes: Option<&event_scope::EventScopes>, notes: &mut Vec<SignalNotification>) {
        let mut pass = self.dispatch();
        #[cfg(feature = "profiling")]
        if pass.profile.enabled() {
            pass.tail::<true>(candle, scopes);
            return self.complete(notes);
        }
        pass.tail::<false>(candle, scopes);
        self.complete(notes);
    }

    pub fn propagate(&mut self) {
        let mut pass = self.dispatch();
        #[cfg(feature = "profiling")]
        if pass.profile.enabled() {
            return pass.drain::<false, true>(0, pass.change.len().div_ceil(64), pass.change);
        }
        pass.drain::<false, false>(0, pass.change.len().div_ceil(64), pass.change);
    }

    pub fn complete(&mut self, notes: &mut Vec<SignalNotification>) {
        if self.batching { self.packet_plan.as_mut().unwrap().end_step(&self.data); }
        for block in 0..self.data.changed.len() {
            let changed = std::mem::take(&mut self.data.changed[block]);
            let flipped = std::mem::take(&mut self.data.flipped[block]);
            let mut word = changed | flipped;
            if let Some(filter) = &self.notification_filter { word &= filter.selected[block]; }
            while word != 0 {
                let i = pop(block, &mut word);
                notes.push(SignalNotification {
                    id: self.outputs[i].clone(),
                    update: SignalUpdate { value_dirty: changed & bit(i) != 0, validity_changed: flipped & bit(i) != 0 },
                });
            }
        }
    }
}

#[cfg(feature = "profiling")]
#[derive(Clone, Copy)]
enum Callback { Feed(SignalEventKind), Clock, Before, Other }

#[cfg(feature = "profiling")]
impl Dispatch<'_> {
    fn record_change(&mut self, index: usize, table: &[Target], start: Instant) {
        let elapsed = start.elapsed();
        let id = &self.order[index];
        if std::ptr::eq(table, self.cleanup) {
            self.profile.record_after_packet_signal_change(id, elapsed);
        } else {
            self.profile.record_signal_update(id, elapsed);
            if let Some(kind) = self.event {
                self.profile.event_profile_mut(kind).dependency_value_callback.record(elapsed);
            }
        }
    }

    fn record_event(&mut self, index: usize, kind: Callback, start: Instant) {
        let elapsed = start.elapsed();
        let id = &self.order[index];
        match kind {
            Callback::Feed(kind) => {
                self.profile.record_feed_callback(id, elapsed);
                self.profile.event_profile_mut(kind).feed_callback.record(elapsed);
            }
            Callback::Clock => self.profile.record_time_clock_callback(id, elapsed),
            Callback::Before => self.profile.record_signal_update(id, elapsed),
            Callback::Other => {}
        }
    }
}

// A feed borrowed from another graph can name a node without this handler.
macro_rules! invoke {
    ($field:ident $(, $event:expr)?) => {
        |table, ptr, frame| {
            let Some(handler) = table.$field else { return 0 };
            // SAFETY: deliver pairs the table and node from the same graph index.
            unsafe { handler(ptr, frame $(, $event)?) }
        }
    };
}

impl Engine {
    pub fn market_data_event(&mut self, event: &MarketDataUpdate, indices: &[usize], notes: &mut Vec<SignalNotification>) {
        self.deliver::<false>(indices.iter().copied(), invoke!(market_data, event), #[cfg(feature = "profiling")] Callback::Feed(SignalEventKind::MarketDataUpdate), notes);
    }
}

macro_rules! feed {
    ($method:ident, $kind:ident, $indices:ident, $ids:ident) => {
        fn $method(&mut self, feed: &Feed, invoke: impl Fn(&Handlers, *mut u8, &Frame<'_>) -> u64,
                   notes: &mut Vec<SignalNotification>) {
            let subs = feed.subscriptions();
            if let Some(indices) = subs.$indices(self.id) {
                if indices.is_empty() { return; }
                self.engine.deliver::<false>(indices.iter().copied(), invoke,
                    #[cfg(feature = "profiling")] Callback::Feed(SignalEventKind::$kind), notes);
            } else if !subs.$ids().is_empty() {
                let indices = subs.$ids().iter().filter_map(|id| self.node_indices.get(id).copied());
                self.engine.deliver::<false>(indices, invoke,
                    #[cfg(feature = "profiling")] Callback::Feed(SignalEventKind::$kind), notes);
            }
        }
    };
}

impl SignalGraph {
    feed!(deliver_book, Book, book_update_subscriber_indices_for_graph, book_update_subscribers);
    feed!(deliver_trade, Trade, trade_update_subscriber_indices_for_graph, trade_update_subscribers);

    pub(super) fn book_event(&mut self, event: &FeedBookUpdate<'_>, notes: &mut Vec<SignalNotification>) {
        self.deliver_book(event.feed, invoke!(book, event), notes);
    }

    pub(super) fn multi_book_event(&mut self, event: &FeedMultiLevelBookUpdate<'_>, notes: &mut Vec<SignalNotification>) {
        if event.feed.subscriptions().book_update_subscribers().is_empty() { return; }
        // The single-level view owns a copy of the last update. Share it across readers.
        let single = event.as_book_update();
        self.deliver_book(event.feed, |table, ptr, frame| {
            // SAFETY: deliver pairs both handlers with their own graph node.
            unsafe {
                if let Some(batch) = table.multi_book { batch(ptr, frame, event) }
                else if let Some(book) = table.book { book(ptr, frame, &single) }
                else { 0 }
            }
        }, notes);
    }

    pub(super) fn trade_event(&mut self, event: &FeedTradeUpdate<'_>, notes: &mut Vec<SignalNotification>) {
        self.deliver_trade(event.feed, invoke!(trade, event), notes);
    }

    pub(super) fn scalar_event(&mut self, event: &FeedScalarUpdate<'_>, notes: &mut Vec<SignalNotification>) {
        let ids = event.feed.subscriptions().scalar_update_subscribers();
        if ids.is_empty() { return; }
        let indices = ids.iter().filter_map(|id| self.node_indices.get(id).copied());
        self.engine.deliver::<false>(indices, invoke!(scalar, event), #[cfg(feature = "profiling")] Callback::Feed(SignalEventKind::Scalar), notes);
    }

    pub(super) fn orders_event(
        &mut self, instrument: &InstrumentId, feed: Option<&Feed>,
        delivery: own_orders::Delivery, notes: &mut Vec<SignalNotification>,
    ) {
        let Some(subscribers) = self.own_resting_order_subscribers.get(instrument) else { return };
        let indices = subscribers.targets(delivery).iter().copied().filter(|&i| self.event_scopes.as_ref().is_none_or(|s| s.reaches(i, false)));
        let event = OwnOrdersUpdate { instrument, feed };
        self.engine.deliver::<false>(indices, invoke!(own_orders, &event), #[cfg(feature = "profiling")] Callback::Other, notes);
    }

    pub(super) fn now_event(&mut self, notes: &mut Vec<SignalNotification>) {
        let indices = self.now_subscribers.iter().copied().filter(|&i| self.event_scopes.as_ref().is_none_or(|s| s.reaches(i, true)));
        self.engine.deliver::<false>(indices, invoke!(now), #[cfg(feature = "profiling")] Callback::Other, notes);
    }

    pub(super) fn before_event(&mut self, notes: &mut Vec<SignalNotification>) {
        let indices = self.before_end_of_packet_subscribers.iter().copied().filter(|&i| self.event_scopes.as_ref().is_none_or(|s| s.reaches(i, false)));
        self.engine.deliver::<true>(indices, invoke!(before_end_of_packet), #[cfg(feature = "profiling")] Callback::Before, notes);
    }

    pub(super) fn clock_event(&mut self, intervals: &[u64], notes: &mut Vec<SignalNotification>) {
        let indices = self.time_clock_subscribers.iter().filter_map(|&(i, ns)| intervals.contains(&ns).then_some(i));
        self.engine.deliver::<false>(indices, invoke!(clock), #[cfg(feature = "profiling")] Callback::Clock, notes);
    }

    pub fn on_time_clock_cleanup(&mut self) -> Vec<SignalNotification> {
        let mut notes = Vec::new();
        let indices = self.time_clock_subscribers.iter().map(|&(i, _)| i)
            .filter(|&i| self.event_scopes.as_ref().is_none_or(|s| s.reaches(i, false)));
        self.engine.resets.fill(0);
        self.engine.deliver::<false>(indices, invoke!(clock_reset), #[cfg(feature = "profiling")] Callback::Other, &mut notes);
        notes
    }

    pub(super) fn candle_event(&mut self, instrument: &InstrumentId, event: &Candle, notes: &mut Vec<SignalNotification>) {
        if let Some(indices) = self.candle_subscribers.get(instrument) {
            self.engine.deliver::<false>(indices.iter().copied(), invoke!(candle, event), #[cfg(feature = "profiling")] Callback::Other, notes);
        }
    }
}
