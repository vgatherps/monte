from .generated import AggressorTrade, SignedPowerNotionalImpulse, Trade, TradeImpactBpsImpulse, TradePacket
from .signal import Number, Text


def _attribute(node: Trade | TradePacket | AggressorTrade, attr: str) -> Number | Text:
    if attr not in node._outputs:
        raise ValueError("attr must be one of " + ", ".join(node._outputs))
    return getattr(node, attr)


def TradeAttrImpulse(instrument: str, attr: str) -> Number:
    return _attribute(Trade(instrument), attr)


def TradePacketAccumulatorImpulse(instrument: str, attr: str) -> Number:
    return _attribute(TradePacket(instrument), attr)


def AggressorTradeImpulse(instrument: str, attr: str) -> Number | Text:
    return _attribute(AggressorTrade(instrument), attr)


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
