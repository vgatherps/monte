from __future__ import annotations

from dataclasses import dataclass
from typing import Any, Mapping, Sequence

from .signal import (
    Signal,
    SignalBase,
    _readable_value,
    _require_optional_signal,
    _require_signal,
)


def _readable_ref(value: Any) -> str:
    if isinstance(value, SignalBase):
        if value.name == "Constant" and "value" in value.params:
            return _readable_value(value.params["value"])
        if value.name == "TimeClock":
            return value.readable_str()
        return value.name
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        return "[" + ", ".join(_readable_ref(item) for item in value) + "]"
    if isinstance(value, Mapping):
        items = ", ".join(
            f"{key}: {_readable_ref(item)}" for key, item in value.items()
        )
        return f"{{{items}}}"
    return _readable_value(value)


def _compact_readable_ref(value: Any) -> str:
    if isinstance(value, SignalBase):
        return value._compact_readable_str()
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        return "[" + ", ".join(_compact_readable_ref(item) for item in value) + "]"
    if isinstance(value, Mapping):
        items = ", ".join(
            f"{key}: {_compact_readable_ref(item)}" for key, item in value.items()
        )
        return f"{{{items}}}"
    return _readable_value(value)


AGGREGATE_MODES = ("sum", "delta", "min", "max", "mean", "first", "last", "count")


@dataclass(frozen=True)
class Aggregate(Signal):
    """Aggregate an input's samples over a run, from ``start_ns`` on.

    Samples at every end of packet, or each time ``sample_signal`` turns
    nonzero (as a ``TimeClock`` does on each tick). Invalid samples are
    skipped. ``delta`` sums the input's change between samples, which turns a
    running count such as ``MarketDataCounter`` into the window's increase.
    """

    def __init__(
        self,
        input_signal: Signal,
        mode: str,
        sample_signal: Signal | None = None,
        start_ns: int | None = None,
    ) -> None:
        _require_signal("input_signal", input_signal)
        _require_optional_signal("sample_signal", sample_signal)
        if mode not in AGGREGATE_MODES:
            raise ValueError("mode must be one of " + ", ".join(AGGREGATE_MODES))
        if start_ns is not None and (
            isinstance(start_ns, bool) or not isinstance(start_ns, int) or start_ns < 0
        ):
            raise ValueError("start_ns must be a non-negative integer or None")
        super().__init__(
            name="Aggregate",
            params={
                "input_signal": input_signal,
                "mode": mode,
                "sample_signal": sample_signal,
                "start_ns": start_ns,
            },
        )

    @property
    def input_signal(self) -> Signal:
        return self.params["input_signal"]

    @property
    def mode(self) -> str:
        return str(self.params["mode"])

    @property
    def sample_signal(self) -> Signal | None:
        return self.params["sample_signal"]

    @property
    def start_ns(self) -> int | None:
        return self.params["start_ns"]

    def _readable_str(self) -> str:
        label = f"Aggregate({self.mode}, input={_readable_ref(self.input_signal)}"
        if self.sample_signal is not None:
            label += f", sample={_readable_ref(self.sample_signal)}"
        if self.start_ns is not None:
            label += f", start_ns={self.start_ns}"
        return f"{label})"


@dataclass(frozen=True)
class PreviousPacket(Signal):
    """Emit the input signal's value from the previous packet."""

    def __init__(self, input_signal: Signal) -> None:
        _require_signal("input_signal", input_signal)
        super().__init__(
            name="PreviousPacket",
            params={"input_signal": input_signal},
        )

    @property
    def input_signal(self) -> Signal:
        return self.params["input_signal"]

    def _readable_str(self) -> str:
        return f"PreviousPacket(input={_readable_ref(self.input_signal)})"


@dataclass(frozen=True)
class TimeClock(Signal):
    """Time-based clock signal that ticks at a fixed second interval."""

    def __init__(self, interval_seconds: int | float) -> None:
        super().__init__(
            name="TimeClock",
            params={"interval_seconds": interval_seconds},
        )

    @property
    def interval_seconds(self) -> int | float:
        return self.params["interval_seconds"]

    def _readable_str(self) -> str:
        return f"TimeClock({self.interval_seconds}s)"

    @property
    def required_instruments(self) -> set[str]:
        return set()


@dataclass(frozen=True)
class Now(Signal):
    """Timestamp in integer nanoseconds of the packet or clock event being applied."""

    def __init__(self) -> None:
        super().__init__(name="Now")

    def _readable_str(self) -> str:
        return "Now()"

    @property
    def required_instruments(self) -> set[str]:
        return set()


@dataclass(frozen=True)
class TimeLag(Signal):
    """Event-time lagged value of another numeric signal."""

    def __init__(
        self,
        input: Signal,
        lag_seconds: int | float,
    ) -> None:
        _require_signal("input", input)
        if (
            not isinstance(lag_seconds, int | float)
            or isinstance(lag_seconds, bool)
            # Rust rounds positive half-nanoseconds up before converting to u64.
            or not 0.5 <= lag_seconds * 1_000_000_000 < 2**64
        ):
            raise ValueError("lag_seconds must round to a positive u64 nanosecond duration")
        super().__init__(
            name="TimeLag",
            params={"input": input, "lag_seconds": float(lag_seconds)},
        )

    @property
    def input(self) -> Signal:
        return self.params["input"]

    @property
    def lag_seconds(self) -> float:
        return float(self.params["lag_seconds"])

    def _readable_str(self) -> str:
        return f"TimeLag({_readable_ref(self.input)}, {self.lag_seconds}s)"

    def _instrument_sources(self) -> Sequence[Signal]:
        return (self.input,)


__all__ = [
    "Now",
    "PreviousPacket",
    "TimeClock",
    "TimeLag",
]
