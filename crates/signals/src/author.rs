use crate::nodes::{Callback, Frame, Out, Route};
use monte_core::InstrumentId;
use std::borrow::Cow;
use std::cell::Cell;
use std::marker::PhantomData;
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

pub(crate) type OrderDepth = (std::sync::Arc<[InstrumentId]>, [usize; 2]);

#[derive(Default)]
pub struct Subscriptions {
    pub book: Vec<InstrumentId>,
    pub book_reach: crate::BookReach,
    pub trade: Vec<InstrumentId>,
    pub scalar: Vec<InstrumentId>,
    pub market_data: Option<(Vec<InstrumentId>, crate::MarketDataUpdateFilter)>,
    pub own_orders: Option<OrderDepth>,
    pub declared: Cow<'static, [Callback]>,
    pub callbacks: Vec<(usize, Callback)>,
    pub candle: Vec<InstrumentId>,
    pub clock: Option<u64>,
    pub before: bool,
}
impl Subscriptions {
    pub(crate) fn active(&self, route: Route) -> bool {
        match route {
            Route::Cleanup => false, // Uses the change bit.
            Route::BeforeEndOfPacket => self.before,
            Route::Clock => self.clock.is_some(),
            Route::Book | Route::MultiBook => !self.book.is_empty(),
            Route::Trade => !self.trade.is_empty(),
            Route::Scalar => !self.scalar.is_empty(),
            Route::MarketData => self
                .market_data
                .as_ref()
                .is_some_and(|(ids, filter)| !ids.is_empty() && filter.bits() != 0),
            Route::OwnOrders => self
                .own_orders
                .as_ref()
                .is_some_and(|(ids, _)| !ids.is_empty()),
            Route::Candle => !self.candle.is_empty(),
            Route::Startup
            | Route::Change
            | Route::Now
            | Route::AfterPacket
            | Route::ClockReset => true,
        }
    }

    pub(crate) fn bit(&self, route: Route) -> Option<usize> {
        self.callbacks
            .iter()
            .find_map(|&(i, c)| c.routes.contains(&route).then_some(i))
    }

    pub(crate) fn feeds(&self) -> impl Iterator<Item = &InstrumentId> {
        let raw = self
            .market_data
            .as_ref()
            .map_or(&[][..], |(instruments, _)| instruments);
        self.book
            .iter()
            .chain(&self.trade)
            .chain(&self.scalar)
            .chain(raw)
    }
}

pub(crate) trait ValueKind: Sized {
    fn accepted(&self) -> bool {
        true
    }
    fn on_invalidate(&mut self) {}
}

#[derive(Clone, Copy)]
pub struct Address {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
}

pub(crate) struct Output<'a, T: ValueKind> {
    pub(crate) out: &'a Out,
    pub(crate) frame: &'a Frame<'a>,
    pub(crate) woken: &'a Cell<u64>,
    pub(crate) value: PhantomData<&'a mut T>,
}

impl<T: ValueKind> Output<'_, T> {
    fn ptr(&self) -> *mut T {
        // SAFETY: this port's slot, which holds a T from the start.
        unsafe { self.frame.data.add(self.out.address.offset as usize).cast() }
    }

    #[inline(always)]
    fn slot(&mut self) -> &mut T {
        // SAFETY: only this port writes the slot, and no input aliases it.
        unsafe { &mut *self.ptr() }
    }

    #[inline(always)]
    fn publish(&self) {
        let (word, mask) = self.frame.output_bits(self.out.address);
        let mut bits = word.get();
        bits.valid |= mask;
        bits.written |= mask;
        word.set(bits);
        self.out.wake(self.frame, self.woken);
    }

    #[inline(always)]
    pub fn invalidate(mut self) {
        let (word, mask) = self.frame.output_bits(self.out.address);
        let mut bits = word.get();
        if bits.valid & mask == 0 {
            return;
        }
        self.slot().on_invalidate();
        bits.valid &= !mask;
        bits.written |= mask;
        word.set(bits);
        self.out.wake(self.frame, self.woken);
    }

    #[inline(always)]
    pub fn write_noeq(mut self, value: T) {
        if !value.accepted() {
            return self.invalidate();
        }
        *self.slot() = value;
        self.publish();
    }
}

impl ValueKind for f64 {
    #[inline(always)]
    fn accepted(&self) -> bool {
        self.is_finite()
    }
    #[inline(always)]
    fn on_invalidate(&mut self) {
        *self = f64::NAN;
    }
}

impl ValueKind for i128 {}
impl ValueKind for String {}
