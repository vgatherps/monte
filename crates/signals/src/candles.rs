use super::{BuildError, Phase, SignalGraph, SignalNotification};
use monte_core::{Candle, InstrumentId};

impl SignalGraph {
    /// Extension signals can subscribe to candles under any registered name.
    pub fn validate_tick_inputs(&self) -> Result<(), BuildError> {
        if let Some(&index) = self.candle_subscribers.first() {
            return Err(BuildError::InvalidField {
                signal: Some(self.order[index].clone()),
                field: "subscription".to_owned(),
                message: "candle subscriptions require historical candle replay".to_owned(),
            });
        }
        Ok(())
    }

    /// A candle and its clock pulse share a packet. Propagate both resets
    /// together so Hold cannot see the new PreviousPacket with the old pulse,
    /// and clock cleanup cannot overwrite the previous row's captured values.
    pub fn on_after_candle(&mut self) -> Vec<SignalNotification> {
        let mut notifications = Vec::new();
        self.finish_packet(Phase::AfterCandle, &mut notifications);
        notifications
    }

    /// A single historical series cannot supply tick callbacks, other
    /// instruments or clocks between closes. Reject them before the first row.
    pub fn validate_candle_inputs(
        &self,
        instrument: &InstrumentId,
        interval_ns: u64,
    ) -> Result<(), BuildError> {
        for (index, id) in self.order.iter().enumerate() {
            let subs = self.nodes[index].subscriptions();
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
        if self.profile.enabled() { self.profile.begin_candle(); }
        let mut notifications = Vec::new();
        self.dispatch(Phase::Candle(instrument, candle), &mut notifications);
        notifications
    }
}
