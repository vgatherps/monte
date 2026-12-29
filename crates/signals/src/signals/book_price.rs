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
    let mean = signal_config(&format!("{id}_mean"), "LinearCombination", vec![
        ("weights", json!([0.5, 0.5])),
        ("signals", json!([format!("{id}_bid"), format!("{id}_ask")])),
    ]);
    [side("bid"), side("ask"), mean]
}

#[test]
fn packet_mean_matches_eager_prices_bit_for_bit_and_retains_the_last_valid_pair() {
    use crate::{SignalGraph, test_support::{apply_book, apply_book_from_levels}};
    use serde_json::json;

    let configs = side_prices("quote", "SidePriceForSize", vec![
        ("instrument", json!("EX.A")), ("target_qty", json!(1)),
    ]);
    let mut graph = SignalGraph::from_configs(&configs, &SignalRegistry::with_builtins()).unwrap();
    let mean = monte_core::SignalId::from("quote_mean");
    graph.configure_packet_valuations([&mean].into_iter(), std::iter::empty());
    let bits = |g: &SignalGraph| g.signal_value(&mean).unwrap().as_f64().unwrap().to_bits();
    for (bid, ask) in [(0.0137, 0.0138), (99.99, 100.02), (61234.5, 61235.25)] {
        graph.begin_packet_valuations();
        let mut notes = apply_book(&mut graph, "EX.A", 1., 2.);
        notes.extend(apply_book(&mut graph, "EX.A", bid, ask));
        assert!(!notes.iter().any(|n| n.id == mean));
        graph.finish_packet_valuations(&mut notes);
        assert!(graph.is_valid(&mean));
        assert_eq!(bits(&graph), ((bid + ask) / 2.).to_bits());
    }

    // The last valid pair occurred inside the packet, before the ask disappeared.
    graph.begin_packet_valuations();
    let mut notes = apply_book(&mut graph, "EX.A", 9., 10.);
    notes.extend(apply_book_from_levels(&mut graph, "EX.A", vec![(8., 1.)], vec![]));
    graph.finish_packet_valuations(&mut notes);
    assert!(!graph.is_valid(&mean));
    assert_eq!(bits(&graph), 9.5_f64.to_bits());
}
