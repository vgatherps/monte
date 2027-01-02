from __future__ import annotations

from dataclasses import dataclass

from .generated import BookDiff, OFIAdd, OFICancel, OFINet
from .signal import Number


@dataclass(frozen=True, eq=False)
class Midpoint(Number):
    """Best-bid/best-ask midpoint signal for one instrument.

    With `exclude_own_orders`, a live strategy reads the best prices without
    its own resting orders, as `Microprice` does.
    """
    _inputs = ()

    def __init__(self, instrument: str, exclude_own_orders: bool = False) -> None:
        params: dict[str, object] = {"instrument": instrument}
        # Omitted when False so existing signal ids are unchanged.
        if exclude_own_orders:
            params["exclude_own_orders"] = True
        super().__init__(name="Midpoint", params=params)

    @property
    def instrument(self) -> str:
        return str(self.params["instrument"])

    @property
    def exclude_own_orders(self) -> bool:
        return bool(self.params.get("exclude_own_orders", False))

    def _readable_str(self) -> str:
        suffix = ", exclude_own_orders" if self.exclude_own_orders else ""
        return f"Midpoint({self.instrument}{suffix})"

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


@dataclass(frozen=True, eq=False)
class Microprice(Number):
    """Best-level quantity-weighted midpoint for one instrument.

    Emits `(bid * ask_quantity + ask * bid_quantity) / (bid_quantity +
    ask_quantity)`. With `exclude_own_orders`, a live strategy prices the book
    without its own resting orders; signal sampling and simulation replay
    books that never show them, so there it changes nothing.
    """
    _inputs = ()

    def __init__(self, instrument: str, exclude_own_orders: bool = False) -> None:
        params: dict[str, object] = {"instrument": instrument}
        if exclude_own_orders:
            params["exclude_own_orders"] = True
        super().__init__(name="Microprice", params=params)

    @property
    def instrument(self) -> str:
        return str(self.params["instrument"])

    @property
    def exclude_own_orders(self) -> bool:
        return bool(self.params.get("exclude_own_orders", False))

    def _readable_str(self) -> str:
        suffix = ", exclude_own_orders" if self.exclude_own_orders else ""
        return f"Microprice({self.instrument}{suffix})"

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


@dataclass(frozen=True, eq=False)
class BookField(Number):
    """Book field signal for a bid or ask price/quantity level.

    With `exclude_own_orders`, a live strategy reads the level without its own
    resting orders, as `Microprice` does.
    """
    _inputs = ()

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

    def _readable_str(self) -> str:
        suffix = ", exclude_own_orders" if self.exclude_own_orders else ""
        return (
            "BookField("
            f"{self.instrument}, {self.side}.{self.field}[{self.level}]{suffix}"
            ")"
        )

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


def _validated_depth_bps(max_depth_bps: int | float) -> int | float:
    if (
        not isinstance(max_depth_bps, int | float)
        or isinstance(max_depth_bps, bool)
        or max_depth_bps < 0
    ):
        raise ValueError("max_depth_bps must be a non-negative number")
    # 100.0 and 100 are the same limit, so give them the same signal id.
    if isinstance(max_depth_bps, float) and max_depth_bps.is_integer():
        return int(max_depth_bps)
    return max_depth_bps


@dataclass(frozen=True, eq=False)
class PriceForSize(Number):
    """Book-derived price required to execute a target base quantity."""
    _inputs = ()

    def __init__(
        self,
        instrument: str,
        target_qty: int | float,
        metric: str = "mean",
        invalid_if_out_of_size: bool = True,
        max_depth_bps: int | float | None = None,
        exclude_own_orders: bool = False,
    ) -> None:
        if metric not in {"bid", "ask", "mean"}:
            raise ValueError("metric must be 'bid', 'ask', or 'mean'")
        if not isinstance(invalid_if_out_of_size, bool):
            raise ValueError("invalid_if_out_of_size must be a bool")
        params = {
            "instrument": instrument,
            "target_qty": target_qty,
            "metric": metric,
            "invalid_if_out_of_size": invalid_if_out_of_size,
        }
        # Omitted when unset so existing signal ids are unchanged.
        if max_depth_bps is not None:
            params["max_depth_bps"] = _validated_depth_bps(max_depth_bps)
        if exclude_own_orders:
            params["exclude_own_orders"] = True
        super().__init__(name="PriceForSize", params=params)

    @property
    def instrument(self) -> str:
        return str(self.params["instrument"])

    @property
    def target_qty(self) -> int | float:
        return self.params["target_qty"]

    @property
    def metric(self) -> str:
        return str(self.params["metric"])

    @property
    def invalid_if_out_of_size(self) -> bool:
        return bool(self.params["invalid_if_out_of_size"])

    @property
    def max_depth_bps(self) -> int | float | None:
        return self.params.get("max_depth_bps")

    @property
    def exclude_own_orders(self) -> bool:
        return bool(self.params.get("exclude_own_orders", False))

    def _readable_str(self) -> str:
        suffix = "" if self.invalid_if_out_of_size else ", invalid_if_out_of_size=False"
        if self.max_depth_bps is not None:
            suffix += f", max_depth_bps={self.max_depth_bps}"
        if self.exclude_own_orders:
            suffix += ", exclude_own_orders"
        return (
            "PriceForSize("
            f"{self.instrument}, qty={self.target_qty}, metric={self.metric}{suffix}"
            ")"
        )

    def _compact_readable_str(self) -> str:
        parts = [self.instrument, f"qty={self.target_qty}"]
        if self.metric != "mean":
            parts.append(f"metric={self.metric}")
        if self.max_depth_bps is not None:
            parts.append(f"max_depth_bps={self.max_depth_bps}")
        if self.exclude_own_orders:
            parts.append("exclude_own_orders")
        return f"PriceForSize({', '.join(parts)})"

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


@dataclass(frozen=True, eq=False)
class PriceForNotional(Number):
    """Book-derived price required to execute a target quote notional."""
    _inputs = ()

    def __init__(
        self,
        instrument: str,
        target_notional: int | float,
        metric: str = "mean",
        invalid_if_out_of_size: bool = True,
        max_depth_bps: int | float | None = None,
        exclude_own_orders: bool = False,
    ) -> None:
        if metric not in {"bid", "ask", "mean"}:
            raise ValueError("metric must be 'bid', 'ask', or 'mean'")
        if not isinstance(invalid_if_out_of_size, bool):
            raise ValueError("invalid_if_out_of_size must be a bool")
        params = {
            "instrument": instrument,
            "target_notional": target_notional,
            "metric": metric,
            "invalid_if_out_of_size": invalid_if_out_of_size,
        }
        # Omitted when unset so existing signal ids are unchanged.
        if max_depth_bps is not None:
            params["max_depth_bps"] = _validated_depth_bps(max_depth_bps)
        if exclude_own_orders:
            params["exclude_own_orders"] = True
        super().__init__(name="PriceForNotional", params=params)

    @property
    def instrument(self) -> str:
        return str(self.params["instrument"])

    @property
    def target_notional(self) -> int | float:
        return self.params["target_notional"]

    @property
    def metric(self) -> str:
        return str(self.params["metric"])

    @property
    def invalid_if_out_of_size(self) -> bool:
        return bool(self.params["invalid_if_out_of_size"])

    @property
    def max_depth_bps(self) -> int | float | None:
        return self.params.get("max_depth_bps")

    @property
    def exclude_own_orders(self) -> bool:
        return bool(self.params.get("exclude_own_orders", False))

    def _readable_str(self) -> str:
        suffix = "" if self.invalid_if_out_of_size else ", invalid_if_out_of_size=False"
        if self.max_depth_bps is not None:
            suffix += f", max_depth_bps={self.max_depth_bps}"
        if self.exclude_own_orders:
            suffix += ", exclude_own_orders"
        return (
            "PriceForNotional("
            f"{self.instrument}, notional={self.target_notional}, "
            f"metric={self.metric}{suffix}"
            ")"
        )

    def _compact_readable_str(self) -> str:
        parts = [self.instrument, f"notional={self.target_notional}"]
        if self.metric != "mean":
            parts.append(f"metric={self.metric}")
        if self.max_depth_bps is not None:
            parts.append(f"max_depth_bps={self.max_depth_bps}")
        if self.exclude_own_orders:
            parts.append("exclude_own_orders")
        return f"PriceForNotional({', '.join(parts)})"

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


@dataclass(frozen=True, eq=False)
class PriceForRestingQuantity(Number):
    """Book-derived price inferred from resting quantity across book levels."""
    _inputs = ()

    def __init__(
        self,
        instrument: str,
        max_depth_bps: int | float,
        metric: str = "mean",
        levels: int = 1,
        max_size: int | float | None = None,
        exclude_own_orders: bool = False,
    ) -> None:
        if metric not in {"bid", "ask", "mean"}:
            raise ValueError("metric must be 'bid', 'ask', or 'mean'")
        if not isinstance(levels, int) or isinstance(levels, bool) or levels <= 0:
            raise ValueError("levels must be a positive integer")
        if (
            not isinstance(max_depth_bps, int | float)
            or isinstance(max_depth_bps, bool)
            or max_depth_bps < 0
        ):
            raise ValueError("max_depth_bps must be a non-negative number")
        if max_size is not None and (
            not isinstance(max_size, int | float)
            or isinstance(max_size, bool)
            or max_size <= 0
        ):
            raise ValueError("max_size must be a positive number")
        params = {
            "instrument": instrument,
            "metric": metric,
            "levels": levels,
            "max_depth_bps": max_depth_bps,
        }
        if max_size is not None:
            params["max_size"] = max_size
        if exclude_own_orders:
            params["exclude_own_orders"] = True
        super().__init__(
            name="PriceForRestingQuantity",
            params=params,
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
    def max_depth_bps(self) -> int | float:
        return self.params["max_depth_bps"]

    @property
    def max_size(self) -> int | float | None:
        value = self.params.get("max_size")
        return None if value is None else value

    @property
    def exclude_own_orders(self) -> bool:
        return bool(self.params.get("exclude_own_orders", False))

    def _readable_str(self) -> str:
        suffix = "" if self.max_size is None else f", max_size={self.max_size}"
        if self.exclude_own_orders:
            suffix += ", exclude_own_orders"
        return (
            "PriceForRestingQuantity("
            f"{self.instrument}, metric={self.metric}, levels={self.levels}, "
            f"max_depth_bps={self.max_depth_bps}{suffix}"
            ")"
        )

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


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


__all__ = [
    "BookActivityImpulse",
    "BookField",
    "Microprice",
    "Midpoint",
    "PassiveOFIImpulse",
    "PriceForNotional",
    "PriceForRestingQuantity",
    "PriceForSize",
]
