from __future__ import annotations

from dataclasses import dataclass
from math import isfinite

from .signal import Number


@dataclass(frozen=True)
class Midpoint(Number):
    """Best-bid/best-ask midpoint signal for one instrument.

    With `exclude_own_orders`, a live strategy reads the best prices without
    its own resting orders, as `Microprice` does.
    """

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


@dataclass(frozen=True)
class Microprice(Number):
    """Best-level quantity-weighted midpoint for one instrument.

    Emits `(bid * ask_quantity + ask * bid_quantity) / (bid_quantity +
    ask_quantity)`. With `exclude_own_orders`, a live strategy prices the book
    without its own resting orders; signal sampling and simulation replay
    books that never show them, so there it changes nothing.
    """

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


@dataclass(frozen=True)
class BookField(Number):
    """Book field signal for a bid or ask price/quantity level.

    With `exclude_own_orders`, a live strategy reads the level without its own
    resting orders, as `Microprice` does.
    """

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


def _finite_number(value: object) -> bool:
    return (isinstance(value, int) and not isinstance(value, bool)) or (
        isinstance(value, float) and isfinite(value)
    )


def _validated_depth_bps(max_depth_bps: int | float) -> int | float:
    if not _finite_number(max_depth_bps) or max_depth_bps < 0:
        raise ValueError("max_depth_bps must be a non-negative number")
    # 100.0 and 100 are the same limit, so give them the same signal id.
    if isinstance(max_depth_bps, float) and max_depth_bps.is_integer():
        return int(max_depth_bps)
    return max_depth_bps


@dataclass(frozen=True)
class PriceForSize(Number):
    """Book-derived price required to execute a target base quantity."""

    def __init__(
        self,
        instrument: str,
        target_qty: int | float,
        metric: str = "mean",
        invalid_if_out_of_size: bool = True,
        max_depth_bps: int | float | None = None,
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
        # Omitted when None so existing signal ids are unchanged.
        if max_depth_bps is not None:
            params["max_depth_bps"] = _validated_depth_bps(max_depth_bps)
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

    def _readable_str(self) -> str:
        suffix = "" if self.invalid_if_out_of_size else ", invalid_if_out_of_size=False"
        if self.max_depth_bps is not None:
            suffix += f", max_depth_bps={self.max_depth_bps}"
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
        return f"PriceForSize({', '.join(parts)})"

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


@dataclass(frozen=True)
class PriceForNotional(Number):
    """Book-derived price required to execute a target quote notional."""

    def __init__(
        self,
        instrument: str,
        target_notional: int | float,
        metric: str = "mean",
        invalid_if_out_of_size: bool = True,
        max_depth_bps: int | float | None = None,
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
        # Omitted when None so existing signal ids are unchanged.
        if max_depth_bps is not None:
            params["max_depth_bps"] = _validated_depth_bps(max_depth_bps)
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

    def _readable_str(self) -> str:
        suffix = "" if self.invalid_if_out_of_size else ", invalid_if_out_of_size=False"
        if self.max_depth_bps is not None:
            suffix += f", max_depth_bps={self.max_depth_bps}"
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
        return f"PriceForNotional({', '.join(parts)})"

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


@dataclass(frozen=True)
class PriceForRestingQuantity(Number):
    """Book-derived price inferred from resting quantity across book levels."""

    def __init__(
        self,
        instrument: str,
        max_depth_bps: int | float,
        metric: str = "mean",
        levels: int = 1,
        max_size: int | float | None = None,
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

    def _readable_str(self) -> str:
        max_size = "" if self.max_size is None else f", max_size={self.max_size}"
        return (
            "PriceForRestingQuantity("
            f"{self.instrument}, metric={self.metric}, levels={self.levels}, "
            f"max_depth_bps={self.max_depth_bps}{max_size}"
            ")"
        )

    @property
    def required_instruments(self) -> set[str]:
        return {self.instrument}


__all__ = [
    "BookField",
    "Microprice",
    "Midpoint",
    "PriceForNotional",
    "PriceForRestingQuantity",
    "PriceForSize",
]
