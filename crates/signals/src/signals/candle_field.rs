use crate::prelude::*;

#[derive(Params)]
pub(crate) struct CandleFieldSignal {
    instrument: InstrumentId,
}

#[derive(Io)]
pub(crate) struct CandleIo<'a> {
    open: Output<'a, f64>,
    high: Output<'a, f64>,
    low: Output<'a, f64>,
    close: Output<'a, f64>,
    volume: Output<'a, f64>,
}

/// Prices and volume of the latest completed candle in historical replay.
#[signal(name = "CandleField", params = Self)]
impl CandleFieldSignal {
    #[on(candle(instrument))]
    fn update(&mut self, io: CandleIo<'_>, candle: &Candle) {
        io.open.set(candle.open);
        io.high.set(candle.high);
        io.low.set(candle.low);
        io.close.set(candle.close);
        io.volume.set(candle.volume);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SignalGraph, SignalRegistry,
        test_support::{assert_notification, signal_config},
    };

    #[test]
    fn zero_volume_becomes_valid_only_on_the_subscribed_close() {
        let config = signal_config(
            "CandleField:v",
            "CandleField",
            vec![("instrument", "EX.A".into())],
        );
        let mut graph =
            SignalGraph::from_configs(&[config], &SignalRegistry::with_builtins()).unwrap();
        let mut candle = Candle {
            start_ns: 0,
            open: 1.,
            high: 1.,
            low: 1.,
            close: 1.,
            volume: 0.,
        };
        assert!(graph.on_candle(&"EX.B".into(), &candle).is_empty());
        assert!(!graph.is_valid(&"CandleField:v.volume".into()));
        let instrument = InstrumentId::from("EX.A");
        assert_notification(
            &graph.on_candle(&instrument, &candle),
            "CandleField:v.volume",
            false,
            true,
        );
        assert!(graph.on_candle(&instrument, &candle).is_empty());
        candle.volume = 2.;
        assert_notification(
            &graph.on_candle(&instrument, &candle),
            "CandleField:v.volume",
            true,
            false,
        );
    }
}
