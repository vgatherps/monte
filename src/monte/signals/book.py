from __future__ import annotations

from . import _params
from .generated import (
    AmountBase,
    AmountNormalized,
    AmountNotional,
    BookActivity,
    BookCurveFarPrice,
    BookCurveNearPrice,
    BookDiff,
    BookLevelPrice,
    BookLevelQuantity,
    Expression,
    OFIAdd,
    OFICancel,
    OFINet,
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


def BookActivityImpulse(
    instrument: str,
    *,
    metric: str = "gross_cancel",
    levels: int = 3,
    unit: str = "normalized",
    passive_only: bool = True,
) -> Number:
    """Read additions or cancellations in the top levels of the book."""
    amount = {"normalized": AmountNormalized, "base": AmountBase, "notional": AmountNotional}.get(unit)
    if amount is None:
        raise ValueError("unit must be normalized, base, or notional")
    activity = BookActivity(_params.string("instrument", instrument).strip(), levels, passive_only)
    if metric in activity._outputs:
        return amount([getattr(activity, metric)])
    if metric not in ("gross_add", "gross_cancel", "net_liquidity"):
        raise ValueError(f"unknown book activity metric {metric!r}")

    if metric == "gross_add":
        return amount([activity.bid_add, activity.ask_add])
    if metric == "gross_cancel":
        return amount([activity.bid_cancel, activity.ask_cancel])
    return Expression("s0 - s1", [
        amount([activity.bid_add, activity.ask_add]),
        amount([activity.bid_cancel, activity.ask_cancel]),
    ])
