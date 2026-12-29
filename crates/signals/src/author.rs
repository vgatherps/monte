use crate::nodes::{Frame, Out};
use monte_core::InstrumentId;
use std::cell::Cell;

#[derive(Clone, Copy)]
pub enum PortType {
    Number,
    Integer,
    Text,
}

pub(crate) struct Spec {
    pub key: &'static str,
    pub value: PortType,
}

pub struct Subscriptions {
    pub book: Vec<InstrumentId>,
    pub book_reach: crate::BookReach,
    pub trade: Vec<InstrumentId>,
    pub scalar: Vec<InstrumentId>,
    pub market_data: Option<(Vec<InstrumentId>, crate::MarketDataUpdateFilter)>,
    pub own_orders: Option<(Vec<InstrumentId>, [usize; 2])>,
    pub single_book: bool,
    pub candle: Vec<InstrumentId>,
    pub clock: Option<u64>,
    pub now: bool,
    pub change: bool,
    pub gate: Option<&'static str>,
    pub before: bool,
}
impl Subscriptions {
    pub(crate) fn feeds(&self) -> impl Iterator<Item = &InstrumentId> {
        let raw = self.market_data.as_ref().map_or(&[][..], |(instruments, _)| instruments);
        let own = self.own_orders.as_ref().map_or(&[][..], |(instruments, _)| instruments);
        self.book.iter().chain(&self.trade).chain(&self.scalar).chain(raw).chain(own)
    }
}

pub(crate) struct Output<'a> {
    pub out: &'a Out,
    pub frame: &'a Frame<'a>,
    pub local: &'a Cell<u64>,
}

impl Output<'_> {

    #[inline(always)]
    pub(crate) fn publish(&self, changed: bool) {
        let word = self.out.slot as usize / 64;
        let mask = 1 << (self.out.slot % 64);
        // SAFETY: the non-copyable port owns this slot; callbacks run sequentially.
        unsafe {
            let valid = self.frame.valid.add(word);
            if *valid & mask == 0 {
                *valid |= mask;
                *self.frame.flipped.add(word) |= mask;
            }
            if changed { *self.frame.changed.add(word) |= mask; }
        }
        self.out.wake(self.frame, self.local);
    }

    #[inline(always)]
    pub fn invalidate(self) {
        let word = self.out.slot as usize / 64;
        let mask = 1 << (self.out.slot % 64);
        // SAFETY: all three bit arrays have one bit per slot.
        unsafe {
            let valid = self.frame.valid.add(word);
            if *valid & mask == 0 { return; }
            *valid &= !mask;
            *self.frame.flipped.add(word) |= mask;
        }
        self.out.wake(self.frame, self.local);
    }
}
