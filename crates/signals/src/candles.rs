use super::{BuildError, SignalGraph, SignalNotification};
use monte_core::{Candle, InstrumentId};

impl SignalGraph {
    /// A tick graph must have a feed for every subscribed instrument.
    pub fn validate_tick_inputs(
        &self,
        has_feed: impl Fn(&InstrumentId) -> bool,
    ) -> Result<(), BuildError> {
        for (index, id) in self.engine.order.iter().enumerate() {
            let subs = &self.subscriptions[index];
            if !subs.candle.is_empty() {
                return Err(BuildError::InvalidField {
                    signal: Some(id.clone()),
                    field: "subscription".into(),
                    message: "candle subscriptions require historical candle replay".into(),
                });
            }
            if let Some(instrument) = subs.feeds().find(|i| !has_feed(i)) {
                return Err(BuildError::InvalidField {
                    signal: Some(id.clone()),
                    field: "subscription".into(),
                    message: format!("missing feed for {instrument}"),
                });
            }
        }
        Ok(())
    }

    /// Publish the bar's clock reset and packet cleanup in one cleanup pass.
    pub fn on_after_candle(&mut self) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.finish_packet(true, &mut notifications);
        notifications
    }

    /// A single historical series cannot supply tick callbacks, other
    /// instruments or clocks between closes. Reject them before the first row.
    pub fn validate_candle_inputs(
        &self,
        instrument: &InstrumentId,
        interval_ns: u64,
    ) -> Result<(), BuildError> {
        for (index, id) in self.engine.order.iter().enumerate() {
            let subs = &self.subscriptions[index];
            if subs.feeds().next().is_some()
                || subs.candle.iter().any(|id| id != instrument)
                || subs.clock.is_some_and(|ns| ns != interval_ns)
            {
                return Err(BuildError::InvalidField {
                    signal: Some(id.clone()),
                    field: "subscription".to_owned(),
                    message: format!("unavailable from {instrument} candles at {interval_ns} ns"),
                });
            }
        }
        Ok(())
    }

    /// Deliver the completed candle to subscribers for this instrument.
    pub fn on_candle(
        &mut self,
        instrument: &InstrumentId,
        candle: &Candle,
    ) -> Vec<SignalNotification> {
        #[cfg(feature = "profiling")]
        if self.engine.profile.enabled() {
            self.engine.profile.begin_candle();
        }
        let mut notifications = Vec::new();
        self.candle_event(instrument, candle, &mut notifications);
        notifications
    }
}
