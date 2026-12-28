use monte_core::InstrumentId;

#[doc(hidden)]
#[derive(Default)]
pub struct Subscriptions<'a> {
    pub book: &'a [InstrumentId],
    pub book_reach: crate::BookReach,
    pub trade: &'a [InstrumentId],
    pub scalar: &'a [InstrumentId],
    pub market_data: Option<(&'a [InstrumentId], crate::MarketDataUpdateFilter)>,
    pub own_orders: Option<(&'a [InstrumentId], [usize; 2])>,
    pub single_book: bool,
    pub candle: &'a [InstrumentId],
    pub clock: Option<u64>,
    pub now: bool,
    pub change: bool,
    pub gate: Option<&'static str>,
    pub before: bool,
}
impl<'a> Subscriptions<'a> {
    pub(crate) fn feeds(&self) -> impl Iterator<Item = &'a InstrumentId> {
        let raw = self.market_data.map_or(&[][..], |(instruments, _)| instruments);
        let own = self.own_orders.map_or(&[][..], |(instruments, _)| instruments);
        self.book.iter().chain(self.trade).chain(self.scalar).chain(raw).chain(own)
    }
}
