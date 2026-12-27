from __future__ import annotations

from .generated import (
    BookCurve,
    BookDiff,
    BookLevel,
    OFIAdd,
    OFICancel,
    OFINet,
    PricesForNotional,
    PricesForRestingQuantity,
    PricesForSize,
)
from .signal import Number


def BookField(
    instrument: str,
    side: str,
    field: str,
    level: int = 0,
    exclude_own_orders: bool = False,
) -> Number:
    """Select a price or quantity from BookLevel or a range endpoint from BookCurve."""
    if side not in ("bid", "ask"):
        raise ValueError("side must be 'bid' or 'ask'")
    if field in ("near_price", "far_price"):
        if exclude_own_orders:
            raise ValueError("exclude_own_orders applies to 'price' and 'quantity' only")
        return getattr(BookCurve(instrument, level), f"{side}_{field}")
    if field not in ("price", "quantity"):
        raise ValueError("field must be 'price', 'quantity', 'near_price', or 'far_price'")
    return getattr(BookLevel(instrument, level, exclude_own_orders), f"{side}_{field}")


def _price(prices: PricesForSize | PricesForNotional | PricesForRestingQuantity, metric: str) -> Number:
    if metric not in prices._outputs:
        raise ValueError("metric must be 'bid', 'ask', or 'mean'")
    return getattr(prices, metric)


def PriceForSize(
    instrument: str,
    target_qty: int | float,
    metric: str = "mean",
    invalid_if_out_of_size: bool = True,
    max_depth_bps: int | float | None = None,
) -> Number:
    return _price(PricesForSize(instrument, target_qty, invalid_if_out_of_size, max_depth_bps), metric)


def PriceForNotional(
    instrument: str,
    target_notional: int | float,
    metric: str = "mean",
    invalid_if_out_of_size: bool = True,
    max_depth_bps: int | float | None = None,
) -> Number:
    return _price(PricesForNotional(instrument, target_notional, invalid_if_out_of_size, max_depth_bps), metric)


def PriceForRestingQuantity(
    instrument: str,
    max_depth_bps: int | float,
    metric: str = "mean",
    levels: int = 1,
    max_size: int | float | None = None,
) -> Number:
    return _price(PricesForRestingQuantity(instrument, max_depth_bps, levels, max_size), metric)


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
    diff = BookDiff(instrument, band_bps, unit, passive_only, decay_bps, levels)
    adds, cancels = OFIAdd(diff, power), OFICancel(diff, power)
    outputs = {
        "net": OFINet(diff, power),
        "add": adds.total, "queue_add": adds.queue, "reprice_add": adds.reprice,
        "cancel": cancels.total, "queue_cancel": cancels.queue, "reprice_cancel": cancels.reprice,
    }
    if component not in outputs:
        raise ValueError(f"component must be one of: {', '.join(outputs)}")
    return outputs[component]


__all__ = [
]
