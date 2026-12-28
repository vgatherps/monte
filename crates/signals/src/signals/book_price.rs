use crate::prelude::*;

#[derive(Io)]
pub(crate) struct PriceIo<'a> {
    pub(super) pricing: BookPricing<'a>,
    bid: Output<'a, f64>,
    ask: Output<'a, f64>,
    mean: Output<'a, f64>,
}

impl PriceIo<'_> {
    pub(super) fn publish(self, bid: Option<f64>, ask: Option<f64>) {
        self.bid.set_or_invalidate(bid);
        self.ask.set_or_invalidate(ask);
        self.mean.set_or_invalidate(bid.zip(ask).map(|(b, a)| (b + a) / 2.0));
    }
}
