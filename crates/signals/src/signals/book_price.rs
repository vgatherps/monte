use crate::prelude::*;
use monte_core::Side;

#[derive(Clone, Copy, Choice)]
pub(super) enum BookSide { Bid, Ask }

impl BookSide {
    pub(super) fn side(self) -> Side {
        match self { Self::Bid => Side::Buy, Self::Ask => Side::Sell }
    }

    pub(super) fn opposite(self) -> Side {
        match self { Self::Bid => Side::Sell, Self::Ask => Side::Buy }
    }
}

#[derive(Io)]
pub(crate) struct DepthIo<'a> {
    pub(super) pricing: BookPricing<'a>,
    pub(super) price: Output<'a, f64>,
}

#[cfg(test)]
pub(super) fn side_prices(
    id: &str, kind: &str, params: Vec<(&str, serde_json::Value)>,
) -> [monte_config::SignalConfig; 3] {
    use crate::test_support::signal_config;
    use serde_json::json;

    let side = |name: &str| {
        let mut settings = params.clone();
        settings.push(("side", json!(name)));
        signal_config(&format!("{id}_{name}"), kind, settings)
    };
    let mean = signal_config(&format!("{id}_mean"), "Expression", vec![
        ("expression", json!("(s0 + s1) / 2")),
        ("signals", json!([format!("{id}_bid"), format!("{id}_ask")])),
    ]);
    [side("bid"), side("ask"), mean]
}
