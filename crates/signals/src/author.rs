use crate::nodes::{Callback, Frame, Local, Out, Route};
use monte_core::InstrumentId;
use std::borrow::Cow;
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
    pub gate: Option<&'static str>,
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
            .find_map(|&(i, c)| c.0.contains(&route).then_some(i))
    }

    pub(crate) fn feeds(&self) -> impl Iterator<Item = &InstrumentId> {
        let raw = self
            .market_data
            .as_ref()
            .map_or(&[][..], |(instruments, _)| instruments);
        let own = self
            .own_orders
            .as_ref()
            .map_or(&[][..], |(instruments, _)| instruments);
        self.book
            .iter()
            .chain(&self.trade)
            .chain(&self.scalar)
            .chain(raw)
            .chain(own)
    }
}

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct Address {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
}

pub(crate) trait ValueKind: Sized {
    fn on_invalidate(_: &Output<'_, Self>) {}
    fn store(self, output: Output<'_, Self>, equal: impl FnOnce(&Self, &Self) -> bool);
}
pub(crate) struct Output<'a, T: ValueKind> {
    pub(crate) out: &'a Out,
    pub(crate) frame: &'a Frame<'a>,
    pub(crate) local: &'a Local,
    pub(crate) value: PhantomData<&'a mut T>,
}

impl<T: ValueKind> Output<'_, T> {
    #[inline(always)]
    fn valid(&self) -> bool {
        self.frame.valid(self.out.slot)
    }
    #[inline(always)]
    fn publish(&self) {
        let word = self.frame.output_bits(self.out.slot);
        let mut bits = word.get();
        let mask = 1 << (self.out.slot % 64);
        bits.valid |= mask;
        bits.written |= mask;
        word.set(bits);
        self.out.wake(self.frame, self.local);
    }

    #[inline(always)]
    pub fn invalidate(self) {
        let word = self.frame.output_bits(self.out.slot);
        let mut bits = word.get();
        let mask = 1 << (self.out.slot % 64);
        if bits.valid & mask == 0 {
            return;
        }
        T::on_invalidate(&self);
        bits.valid &= !mask;
        bits.written |= mask;
        word.set(bits);
        self.out.wake(self.frame, self.local);
    }

    #[inline(always)]
    pub fn write_noeq(self, value: T) {
        value.store(self, |_, _| false);
    }
}

impl ValueKind for f64 {
    #[inline(always)]
    fn on_invalidate(out: &Output<'_, Self>) {
        // SAFETY: only this port writes the number at this offset.
        unsafe {
            *out.frame.data.add(out.out.offset as usize).cast::<f64>() = f64::NAN;
        }
    }
    #[inline(always)]
    fn store(self, out: Output<'_, Self>, equal: impl FnOnce(&Self, &Self) -> bool) {
        if !self.is_finite() {
            return out.invalidate();
        }
        // SAFETY: only this port writes the slot, and no input aliases it.
        let old = unsafe { &mut *out.frame.data.add(out.out.offset as usize).cast::<f64>() };
        // An invalid number is NaN, unequal even to a recovering signed zero.
        if equal(old, &self) {
            return;
        }
        *old = self;
        out.publish();
    }
}

impl ValueKind for i128 {
    fn store(self, out: Output<'_, Self>, equal: impl FnOnce(&Self, &Self) -> bool) {
        // SAFETY: this port owns the integer initialized by Data::new.
        let old = unsafe { &mut *out.frame.data.add(out.out.offset as usize).cast::<i128>() };
        if equal(old, &self) && out.valid() {
            return;
        }
        *old = self;
        out.publish();
    }
}

impl ValueKind for String {
    fn store(self, out: Output<'_, Self>, equal: impl FnOnce(&Self, &Self) -> bool) {
        out.store_text(self, equal);
    }
}

impl Output<'_, String> {
    #[inline]
    fn store_text<'a, S: Into<Cow<'a, str>>>(
        self,
        value: S,
        equal: impl FnOnce(&String, &S) -> bool,
    ) {
        // SAFETY: the destination is this port's String, disjoint from every input.
        let old = unsafe {
            &mut *self
                .frame
                .data
                .add(self.out.offset as usize)
                .cast::<String>()
        };
        if !equal(old, &value) {
            match value.into() {
                Cow::Borrowed(text) => text.clone_into(old),
                Cow::Owned(text) => *old = text,
            }
        } else if self.valid() {
            return;
        }
        self.publish();
    }
}
