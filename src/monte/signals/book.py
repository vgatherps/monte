from __future__ import annotations

from dataclasses import dataclass

from .generated import BookDiff, OFIAdd, OFICancel, OFINet, PricesForNotional, PricesForRestingQuantity, PricesForSize
from .signal import Number


@dataclass(frozen=True)
class BookField(Number):
    """Book field signal for a bid or ask price/quantity level.

    With `exclude_own_orders`, a live strategy reads the level without its own
    resting orders, as `Microprice` does.
    """

    _label_defaults = {"level": 0}

    def __init__(
        self,
        instrument: str,
        side: str,
        field: str,
        level: int = 0,
        exclude_own_orders: bool = False,
    ) -> None:
        if side not in {"bid", "ask"}:
            raise ValueError("side must be 'bid' or 'ask'")
        # near_price and far_price read the AMM curve range a level drawn
        # from a pool covers; other venues' levels have none.
        if field not in {"price", "quantity", "near_price", "far_price"}:
            raise ValueError(
                "field must be 'price', 'quantity', 'near_price', or 'far_price'"
            )
        if level < 0:
            raise ValueError("level must be non-negative")
        if exclude_own_orders and field not in {"price", "quantity"}:
            raise ValueError(
                "exclude_own_orders applies to 'price' and 'quantity' only"
            )
        params: dict[str, object] = {
            "instrument": instrument,
            "side": side,
            "field": field,
            "level": level,
        }
        # Omitted when False so existing signal ids are unchanged.
        if exclude_own_orders:
            params["exclude_own_orders"] = True
        super().__init__(name="BookField", params=params)

    @property
    def instrument(self) -> str:
        return str(self.params["instrument"])

    @property
    def side(self) -> str:
        return str(self.params["side"])

    @property
    def field(self) -> str:
        return str(self.params["field"])

    @property
    def level(self) -> int:
        return int(self.params["level"])

    @property
    def exclude_own_orders(self) -> bool:
        return bool(self.params.get("exclude_own_orders", False))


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
    "BookField",
]
