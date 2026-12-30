mod accumulator;
mod aggregate;
mod aggressor_trade_impulse;
mod blockchain_attr;
mod bollinger_band;
mod book_activity_impulse;
mod book_field;
mod book_price;
mod candle_field;
mod cond;
mod constant;
mod ema;
mod ew_covariance;
mod expression;
mod external_scalar;
mod hold;
mod implied_apy;
mod invalid;
mod linear_combination;
mod market_data_counter;
mod microprice;
mod midpoint;
mod now;
mod passive_flow;
mod ofi;
mod previous_packet;
mod price_for_notional;
mod price_for_resting_quantity;
mod price_for_size;
mod realized_apy;
mod rolling_rank;
mod time_clock;
mod time_lag;
mod time_to_expiry;
mod to_number;
mod trade_attr_impulse;
mod trade_impact_impulse;
mod trade_packet_accumulator_impulse;
mod tree_ensemble;
mod volume_clocked_ema;
mod weighted_ema;

pub(crate) use book_activity_impulse::{BookActivitySignal, AmountBaseSignal, AmountNotionalSignal, AmountNormalizedSignal};
pub(crate) use accumulator::AccumulatorSignal;
pub(crate) use aggressor_trade_impulse::AggressorTradeSignal;
pub(crate) use blockchain_attr::BlockchainSignal;
pub(crate) use book_field::{BookLevelPriceSignal, BookLevelQuantitySignal, BookCurveNearPriceSignal, BookCurveFarPriceSignal};
pub(crate) use cond::CondSignal;
pub(crate) use constant::ConstantSignal;
pub(crate) use ema::EmaSignal;
pub(crate) use expression::ExpressionSignal;
pub(crate) use external_scalar::ExternalScalarSignal;
pub use hold::Hold;
pub(crate) use invalid::InvalidSignal;
pub(crate) use linear_combination::LinearCombinationSignal;
pub(crate) use market_data_counter::MarketDataCountsSignal;
pub(crate) use microprice::MicropriceSignal;
pub(crate) use midpoint::MidpointSignal;
pub(crate) use now::NowSignal;
pub(crate) use to_number::ToNumberSignal;
pub(crate) use ofi::{BookDiffSignal, OfiAddSignal, OfiCancelSignal, OfiNetSignal};
pub use previous_packet::PreviousPacket;
pub(crate) use price_for_notional::{MeanPriceForNotionalSignal, SidePriceForNotionalSignal};
pub(crate) use price_for_resting_quantity::{MeanPriceForRestingQuantitySignal, SidePriceForRestingQuantitySignal};
pub(crate) use price_for_size::{MeanPriceForSizeSignal, SidePriceForSizeSignal};
pub(crate) use time_clock::TimeClockSignal;
pub(crate) use time_lag::TimeLagSignal;
pub(crate) use time_to_expiry::TimeToExpirySignal;
pub(crate) use trade_attr_impulse::TradeSignal;
pub(crate) use trade_impact_impulse::{SignedPowerNotionalImpulseSignal, TradeImpactBpsImpulseSignal};
pub(crate) use trade_packet_accumulator_impulse::TradePacketSignal;
pub(crate) use tree_ensemble::TreeEnsembleSignal;
pub(crate) use volume_clocked_ema::VolumeClockedEmaSignal;
pub(crate) use weighted_ema::WeightedEmaSignal;
pub(crate) use aggregate::build_aggregate_signal;
pub(crate) use bollinger_band::BollingerBandFactory;
pub(crate) use candle_field::build_candle_field_signal;
pub(crate) use ew_covariance::EwCovarianceFactory;
pub(crate) use implied_apy::build_implied_apy_signal;
pub(crate) use realized_apy::build_realized_apy_signal;
pub(crate) use rolling_rank::RollingRankFactory;

/// Deduplicates `on_signal_update` and `on_signal_valid_update` calls within a
/// single dependency propagation pass.
#[derive(Clone, Copy, Debug, Default)]
pub struct PropagationGate {
    last_propagation_id: Option<u64>,
}

impl PropagationGate {
    /// Returns `true` on the first call for a propagation pass and `false` on
    /// subsequent calls within the same pass.
    pub fn enter(&mut self, ctx: &crate::SignalContext) -> bool {
        let propagation_id = ctx.propagation_id();
        if self.last_propagation_id == Some(propagation_id) {
            return false;
        }
        self.last_propagation_id = Some(propagation_id);
        true
    }
}

/// Returns `true` when `clock` is valid, finite, and nonzero.
fn clock_active(ctx: &crate::SignalContext, clock: &crate::Dependency) -> bool {
    crate::context::is_active_clock(ctx.numeric_or_nan(clock))
}

#[inline]
fn side_sign(side: monte_core::Side) -> f64 {
    match side {
        monte_core::Side::Buy => 1.0,
        monte_core::Side::Sell => -1.0,
    }
}

/// Standard EMA smoothing factor `2 / (max(length, 2) + 1)`.
///
/// Callers must pass a finite `length` (e.g. from `SignalContext::valid_finite_number`).
fn ema_alpha(length: f64) -> f64 {
    debug_assert!(length.is_finite());
    2.0 / (length.max(2.0) + 1.0)
}

#[cfg(test)]
mod tests {
    use super::ema_alpha;

    #[test]
    fn ema_alpha_clamps_lengths_below_two_and_scales_above() {
        let clamped = 2.0 / 3.0;
        assert_eq!(ema_alpha(-5.0), clamped);
        assert_eq!(ema_alpha(0.0), clamped);
        assert_eq!(ema_alpha(1.5), clamped);
        assert_eq!(ema_alpha(2.0), clamped);
        assert_eq!(ema_alpha(3.0), 0.5);
        assert_eq!(ema_alpha(9.0), 0.2);
    }
}
