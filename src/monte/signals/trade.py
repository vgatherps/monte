from __future__ import annotations

from dataclasses import dataclass
import math

from .signal import Number


@dataclass(frozen=True)
class TradeImpactImpulse(Number):
    """Packet-level non-linear trade impact impulse (concave/sweep-weighted or impact_bps)."""

    def __init__(
        self,
        instrument: str,
        metric: str = "signed_power_notional",
        power: int | float = 0.5,
    ) -> None:
        if metric not in {"signed_power_notional", "impact_bps"}:
            raise ValueError("metric must be 'signed_power_notional' or 'impact_bps'")
        if (
            not isinstance(power, int | float)
            or isinstance(power, bool)
            or not math.isfinite(power)
            or power < 0
        ):
            raise ValueError("power must be non-negative and finite")
        super().__init__(
            name="TradeImpactImpulse",
            params={
                "instrument": instrument,
                "metric": metric,
                "power": float(power),
            },
        )

    @property
    def instrument(self) -> str:
        return str(self.params["instrument"])

    @property
    def metric(self) -> str:
        return str(self.params["metric"])

    @property
    def power(self) -> float:
        return float(self.params["power"])

    def _readable_str(self) -> str:
        return f"TradeImpactImpulse({self.instrument}, {self.metric}, power={self.power})"

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


__all__ = [
    "TradeImpactImpulse",
]
