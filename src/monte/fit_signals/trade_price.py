from __future__ import annotations

from dataclasses import dataclass
from typing import ClassVar

from monte.fit_signals.base import FitSignal
from monte.signals import (
    Constant,
    Expression,
    Trade,
    VolumeClockedEMA,
    WeightedEMA,
)


@dataclass(frozen=True)
class EventWeightedEMATradePriceFitSignal(FitSignal):
    """Fit signal for an event-clocked, quantity-weighted trade-price EMA."""

    instrument: str
    length: int | float

    price_centered: ClassVar[bool] = True

    @property
    def name(self) -> str:
        return f"trade_ew_vwap_l{self.length}_{self.instrument}"

    def get_signal(self) -> WeightedEMA:
        trade = Trade(self.instrument)
        trade_clock = Expression("s0 != 0", [trade.quantity])
        return WeightedEMA(
            input=trade.price,
            weight=trade.quantity,
            clock=trade_clock,
            length=Constant(self.length),
        )


@dataclass(frozen=True)
class VolumeClockedEMATradePriceFitSignal(FitSignal):
    """Fit signal for a volume-clocked trade-price EMA."""

    instrument: str
    half_life: int | float

    price_centered: ClassVar[bool] = True

    @property
    def name(self) -> str:
        return f"trade_volume_clocked_ema_hl{self.half_life}_{self.instrument}"

    def get_signal(self) -> VolumeClockedEMA:
        trade = Trade(self.instrument)
        return VolumeClockedEMA(
            input=trade.price,
            weight=trade.quantity,
            half_life=Constant(self.half_life),
        )
