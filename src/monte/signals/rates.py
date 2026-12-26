"""Fixed-maturity rate and yield-tokenization Signals."""

from __future__ import annotations

from dataclasses import dataclass
from typing import Any

from .signal import Number

_VALID_EXPIRY_UNITS = frozenset({"years", "seconds"})


def _validated_expiry_s(expiry_s: int) -> int:
    if isinstance(expiry_s, bool) or not isinstance(expiry_s, int) or expiry_s <= 0:
        raise ValueError("expiry_s must be a positive integer UNIX timestamp in seconds")
    if expiry_s * 1_000_000_000 > (1 << 64) - 1:
        raise ValueError("expiry_s overflows u64 nanoseconds")
    return expiry_s


@dataclass(frozen=True)
class TimeToExpiry(Number):
    """Remaining time until a fixed UNIX expiry timestamp (`years` or `seconds`)."""

    def __init__(self, expiry_s: int, unit: str = "years") -> None:
        expiry_s = _validated_expiry_s(expiry_s)
        if unit not in _VALID_EXPIRY_UNITS:
            raise ValueError("unit must be 'years' or 'seconds'")
        params: dict[str, Any] = {"expiry_s": expiry_s}
        if unit != "years":
            params["unit"] = unit
        super().__init__(name="TimeToExpiry", params=params)

    @property
    def expiry_s(self) -> int:
        return int(self.params["expiry_s"])

    @property
    def unit(self) -> str:
        return str(self.params.get("unit", "years"))

    def _readable_str(self) -> str:
        suffix = f", unit={self.unit}" if self.unit != "years" else ""
        return f"TimeToExpiry(expiry_s={self.expiry_s}{suffix})"


__all__ = [
    "TimeToExpiry",
]
