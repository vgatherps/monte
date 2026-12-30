from __future__ import annotations

from dataclasses import dataclass

from .generated import (
    BookCurveFarPrice,
    BookCurveNearPrice,
    BookDiff,
    BookLevelPrice,
    BookLevelQuantity,
    OFIAdd,
    OFICancel,
    OFINet,
    MeanPriceForNotional,
    MeanPriceForRestingQuantity,
    MeanPriceForSize,
    SidePriceForNotional,
    SidePriceForRestingQuantity,
    SidePriceForSize,
)
from .signal import Number


def BookField(
    instrument: str,
    side: str,
    field: str,
    level: int = 0,
    exclude_own_orders: bool = False,
) -> Number:
    """Read one level’s price, quantity or AMM range endpoint."""
    if side not in ("bid", "ask"):
        raise ValueError("side must be 'bid' or 'ask'")
    if field in ("near_price", "far_price"):
        if exclude_own_orders:
            raise ValueError("exclude_own_orders applies to 'price' and 'quantity' only")
        curve = BookCurveNearPrice if field == "near_price" else BookCurveFarPrice
        return curve(instrument, side, level)
    if field not in ("price", "quantity"):
        raise ValueError("field must be 'price', 'quantity', 'near_price', or 'far_price'")
    value = BookLevelPrice if field == "price" else BookLevelQuantity
    return value(instrument, side, level, exclude_own_orders)


def _price(side, mean, metric: str, instrument: str, *settings) -> Number:
    if metric == "mean":
        return mean(instrument, *settings)
    if metric not in ("bid", "ask"):
        raise ValueError("metric must be 'bid', 'ask', or 'mean'")
    return side(instrument, metric, *settings)


def PriceForSize(
    instrument: str,
    target_qty: int | float,
    metric: str = "mean",
    invalid_if_out_of_size: bool = True,
    max_depth_bps: int | float | None = None,
    exclude_own_orders: bool = False,
) -> Number:
    return _price(
        SidePriceForSize, MeanPriceForSize, metric, instrument,
        target_qty, invalid_if_out_of_size, max_depth_bps, exclude_own_orders,
    )


def PriceForNotional(
    instrument: str,
    target_notional: int | float,
    metric: str = "mean",
    invalid_if_out_of_size: bool = True,
    max_depth_bps: int | float | None = None,
    exclude_own_orders: bool = False,
) -> Number:
    return _price(
        SidePriceForNotional, MeanPriceForNotional, metric, instrument,
        target_notional, invalid_if_out_of_size, max_depth_bps, exclude_own_orders,
    )


def PriceForRestingQuantity(
    instrument: str,
    max_depth_bps: int | float,
    metric: str = "mean",
    levels: int = 1,
    max_size: int | float | None = None,
    exclude_own_orders: bool = False,
) -> Number:
    return _price(
        SidePriceForRestingQuantity, MeanPriceForRestingQuantity, metric, instrument,
        max_depth_bps, levels, max_size, exclude_own_orders,
    )


_OFI_COMPONENTS = {
    "net": (OFINet, None),
    "add": (OFIAdd, "total"), "queue_add": (OFIAdd, "queue"), "reprice_add": (OFIAdd, "reprice"),
    "cancel": (OFICancel, "total"), "queue_cancel": (OFICancel, "queue"), "reprice_cancel": (OFICancel, "reprice"),
}


def PassiveOFIImpulse(
    instrument: str,
    band_bps: int | float = 15,
    unit: str = "notional",
    component: str = "net",
    passive_only: bool = True,
    decay_bps: int | float | None = None,
    levels: int | None = None,
    power: int | float = 1.0,
) -> Number:
    """Build BookDiff and return the selected order flow signal."""
    if component not in _OFI_COMPONENTS:
        raise ValueError(f"component must be one of: {', '.join(_OFI_COMPONENTS)}")
    constructor, output = _OFI_COMPONENTS[component]
    diff = BookDiff(instrument, band_bps, unit, passive_only, decay_bps, levels)
    flow = constructor(diff, power)
    return flow if output is None else getattr(flow, output)



@dataclass(frozen=True, eq=False)
class BookActivityImpulse(Number):
    """Packet additions and cancellations with equal weight for each tracked price."""
    _inputs = ()

    _METRICS = frozenset({
        "gross_add", "gross_cancel", "net_liquidity",
        "bid_add", "ask_add", "bid_cancel", "ask_cancel",
    })

    def __init__(
        self,
        instrument: str,
        *,
        metric: str = "gross_cancel",
        levels: int = 3,
        unit: str = "normalized",
        passive_only: bool = True,
    ) -> None:
        if not isinstance(instrument, str) or not instrument.strip():
            raise ValueError("instrument must be a non-empty string")
        if not isinstance(metric, str) or metric not in self._METRICS:
            raise ValueError(f"metric must be one of {sorted(self._METRICS)}")
        if isinstance(levels, bool) or not isinstance(levels, int) or not 1 <= levels <= 20:
            raise ValueError("levels must be an integer between 1 and 20")
        if unit not in ("normalized", "base", "notional"):
            raise ValueError("unit must be normalized, base, or notional")
        if not isinstance(passive_only, bool):
            raise ValueError("passive_only must be a bool")
        super().__init__(
            name="BookActivityImpulse",
            params={
                "instrument": instrument.strip(),
                "metric": metric,
                "levels": levels,
                "unit": unit,
                "passive_only": passive_only,
            },
        )

    @property
    def instrument(self) -> str:
        return str(self.params["instrument"])

    @property
    def metric(self) -> str:
        return str(self.params["metric"])

    @property
    def levels(self) -> int:
        return int(self.params["levels"])

    @property
    def unit(self) -> str:
        return str(self.params["unit"])

    @property
    def passive_only(self) -> bool:
        return bool(self.params["passive_only"])
