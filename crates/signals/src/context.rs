use crate::book_pricing::BookPricingCache;
use crate::own_orders::{AdjustedBook, OwnRestingOrders};
use monte_core::{InstrumentId, SignalId};
use monte_feed::Feed;
use std::cell::RefCell;
use std::collections::BTreeMap;

/// Each signal's index in the graph, looked up on every cycle by the
/// strategy's valuations and on every book update. Hashed rather than kept in
/// a tree: a tree lookup compares the id against a dozen keys, and ids of one
/// type share a long prefix (`SidePriceForNotional:`), so each comparison reads
/// most of both strings. Nothing iterates it, so its order never shows.
pub(crate) type SignalIndices = rustc_hash::FxHashMap<SignalId, usize>;

#[derive(Clone, Debug, PartialEq)]
pub enum SignalValue {
    Number(f64),
    Integer(i128),
    Text(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ValueRef<'a> {
    Number(f64),
    Integer(i128),
    Text(&'a str),
}

impl SignalValue {
    pub fn as_ref(&self) -> ValueRef<'_> {
        match self {
            Self::Number(n) => ValueRef::Number(*n),
            Self::Integer(n) => ValueRef::Integer(*n),
            Self::Text(text) => ValueRef::Text(text),
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        self.as_ref().as_f64()
    }
}

impl ValueRef<'_> {
    pub fn as_f64(self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(n),
            Self::Integer(n) => Some(n as f64),
            Self::Text(_) => None,
        }
    }
}

impl From<ValueRef<'_>> for SignalValue {
    fn from(value: ValueRef<'_>) -> Self {
        match value {
            ValueRef::Number(n) => Self::Number(n),
            ValueRef::Integer(n) => Self::Integer(n),
            ValueRef::Text(text) => Self::Text(text.to_owned()),
        }
    }
}


/// The [`SignalValue`] variant a signal publishes while valid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ValueType {
    #[default]
    Number,
    Integer,
    Text,
}

impl ValueType {
    pub fn of(value: &SignalValue) -> Self {
        match value {
            SignalValue::Number(_) => Self::Number,
            SignalValue::Integer(_) => Self::Integer,
            SignalValue::Text(_) => Self::Text,
        }
    }
}

impl From<f64> for SignalValue {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl Default for SignalValue {
    fn default() -> Self {
        Self::Number(0.0)
    }
}

impl TryFrom<&SignalValue> for monte_core::signal_envelope::SignalOutputValue {
    type Error = &'static str;

    fn try_from(value: &SignalValue) -> Result<Self, Self::Error> {
        value.as_ref().try_into()
    }
}

impl TryFrom<ValueRef<'_>> for monte_core::signal_envelope::SignalOutputValue {
    type Error = &'static str;

    fn try_from(value: ValueRef<'_>) -> Result<Self, Self::Error> {
        match value {
            ValueRef::Number(v) if v.is_finite() => Ok(Self::Number(v)),
            ValueRef::Number(_) => Err("non-finite floating-point signal value"),
            ValueRef::Integer(v) => Ok(Self::Integer(v)),
            ValueRef::Text(v) => Ok(Self::Text(v.to_owned())),
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SignalUpdate {
    /// Marks the signal's value path dirty for downstream consumers.
    ///
    /// Most signals set this when their stored value changes. Impulse signals
    /// may also set it when a same-valued event should still be observed.
    pub value_dirty: bool,
    /// Marks the signal's validity path dirty for downstream consumers.
    pub validity_changed: bool,
}

impl SignalUpdate {
    pub fn none() -> Self {
        Self::default()
    }

    pub fn has_changes(&self) -> bool {
        self.value_dirty || self.validity_changed
    }

    pub fn combine(&mut self, other: Self) {
        self.value_dirty |= other.value_dirty;
        self.validity_changed |= other.validity_changed;
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SignalSnapshot {
    pub value: SignalValue,
    pub is_valid: bool,
}

/// Whether a clock signal with this number, NaN when invalid or not numeric,
/// tells the signals it gates to act.
pub(crate) fn is_active_clock(number: f64) -> bool {
    number.is_finite() && number != 0.0
}

#[derive(Debug)]
pub struct SignalContext {
    pub(super) signal_indices: SignalIndices,
    /// Timestamp of the event the graph is responding to: a market data
    /// packet, a time-clock event, or a signal sampling clock tick; never the
    /// wall clock. It holds one value from a packet's first update through its
    /// after-packet cleanup. `0` until the first event.
    now_ns: u64,
    pub(crate) feed_event_id: u64,
    pub(crate) adjusted_books: Vec<AdjustedBook>,
    pub(crate) adjusted_slots: BTreeMap<InstrumentId, u32>,
    /// This strategy's orders the venue's book shows, by instrument; see
    /// `SignalGraph::set_own_resting_orders`. Empty outside a live strategy.
    own_resting_orders: BTreeMap<InstrumentId, OwnRestingOrders>,
    pub(crate) book_pricing_cache: RefCell<BookPricingCache>,
    pub(crate) adjusted_pricing_cache: RefCell<BookPricingCache>,
}

impl SignalContext {
    pub(crate) fn new(signal_indices: SignalIndices) -> Self {
        Self {
            signal_indices,
            now_ns: 0,
            feed_event_id: 0,
            adjusted_books: Vec::new(),
            adjusted_slots: BTreeMap::new(),
            own_resting_orders: BTreeMap::new(),
            book_pricing_cache: RefCell::new(BookPricingCache::default()),
            adjusted_pricing_cache: RefCell::new(BookPricingCache::default()),
        }
    }

    pub(crate) fn advance_feed_event_id(&mut self) {
        self.feed_event_id = self.feed_event_id.wrapping_add(1);
    }

    /// Identifies a feed callback dispatch within this graph. Subscribers to
    /// the same dispatch see the same ID, even when timestamps repeat across events.
    pub fn feed_event_id(&self) -> u64 {
        self.feed_event_id
    }

    pub(crate) fn request_book(&mut self, id: &InstrumentId, depth: [usize; 2]) -> u32 {
        let slot = *self.adjusted_slots.entry(id.clone()).or_insert_with(|| {
            let slot = u32::try_from(self.adjusted_books.len()).unwrap();
            self.adjusted_books.push(AdjustedBook::default());
            slot
        });
        self.adjusted_books[slot as usize].request(depth);
        slot
    }

    pub fn now_ns(&self) -> u64 {
        self.now_ns
    }

    pub(crate) fn set_now_ns(&mut self, now_ns: u64) {
        self.now_ns = now_ns;
    }

    /// This strategy's orders the venue's book shows on `instrument`; empty
    /// when it has none there, and always outside a live strategy.
    pub fn own_resting_orders(&self, instrument: &InstrumentId) -> Option<&OwnRestingOrders> {
        self.own_resting_orders.get(instrument)
    }

    /// Stores `orders` for `instrument`, returning whether they changed.
    pub(crate) fn set_own_resting_orders(
        &mut self,
        instrument: &InstrumentId,
        orders: OwnRestingOrders,
    ) -> bool {
        let current = self.own_resting_orders.get(instrument);
        if current.map_or(orders.is_empty(), |current| *current == orders) {
            return false;
        }
        if let Some(&slot) = self.adjusted_slots.get(instrument) {
            self.adjusted_books[slot as usize].refresh(Some(&orders));
        }
        self.clear_book_pricing();
        if orders.is_empty() {
            self.own_resting_orders.remove(instrument);
        } else {
            self.own_resting_orders.insert(instrument.clone(), orders);
        }
        true
    }

    pub fn signal_index(&self, id: &SignalId) -> Option<usize> {
        self.signal_indices.get(id).copied()
    }

    #[inline]
    pub(crate) fn prepare_book_update(&mut self, feed: &Feed) {
        self.clear_book_pricing();
        // Keep the instrument lookup off the path for graphs that read only the feed.
        if !self.adjusted_books.is_empty()
            && let Some(&slot) = self.adjusted_slots.get(feed.instrument())
        {
            self.adjusted_books[slot as usize]
                .capture(feed, self.own_resting_orders.get(feed.instrument()));
        }
    }

    #[inline]
    pub(crate) fn clear_book_pricing(&mut self) {
        self.book_pricing_cache.get_mut().clear();
        self.adjusted_pricing_cache.get_mut().clear();
    }
}
