from .generated import SignedPowerNotionalImpulse, TradeImpactBpsImpulse
from .signal import Number


def TradeImpactImpulse(
    instrument: str,
    metric: str = "signed_power_notional",
    power: int | float = 0.5,
) -> Number:
    """Sum signed flow or execution displacement over one packet."""
    if metric == "signed_power_notional":
        return SignedPowerNotionalImpulse(instrument, power)
    if metric == "impact_bps":
        return TradeImpactBpsImpulse(instrument, power)
    raise ValueError("metric must be 'signed_power_notional' or 'impact_bps'")
