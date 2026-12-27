from __future__ import annotations

from dataclasses import dataclass

from .signal import Number, _input


AGGREGATE_MODES = ("sum", "delta", "min", "max", "mean", "first", "last", "count")


@dataclass(frozen=True)
class Aggregate(Number):
    """Aggregate an input's samples over a run, from ``start_ns`` on.

    Samples at every end of packet, or each time ``sample_signal`` turns
    nonzero (as a ``TimeClock`` does on each tick). Invalid samples are
    skipped. ``delta`` sums the input's change between samples, which turns a
    running count such as ``MarketDataCounter`` into the window's increase.
    """

    _inputs = ("input_signal", "sample_signal")
    _defaults = {"sample_signal": None, "start_ns": None}

    def __init__(
        self,
        input_signal: Number | float,
        mode: str,
        sample_signal: Number | float | None = None,
        start_ns: int | None = None,
    ) -> None:
        input_signal = _input("input_signal", input_signal, Number)
        if sample_signal is not None:
            sample_signal = _input("sample_signal", sample_signal, Number)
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
    def input_signal(self) -> Number:
        return self.params["input_signal"]

    @property
    def mode(self) -> str:
        return str(self.params["mode"])

    @property
    def sample_signal(self) -> Number | None:
        return self.params["sample_signal"]

    @property
    def start_ns(self) -> int | None:
        return self.params["start_ns"]


@dataclass(frozen=True)
class PreviousPacket(Number):
    """Emit the input signal's value from the previous packet."""

    _inputs = ("input_signal",)

    def __init__(self, input_signal: Number | float) -> None:
        input_signal = _input("input_signal", input_signal, Number)
        super().__init__(
            name="PreviousPacket",
            params={"input_signal": input_signal},
        )

    @property
    def input_signal(self) -> Number:
        return self.params["input_signal"]


@dataclass(frozen=True)
class TimeClock(Number):
    """Time-based clock signal that ticks at a fixed second interval."""

    def __init__(self, interval_seconds: int | float) -> None:
        super().__init__(
            name="TimeClock",
            params={"interval_seconds": interval_seconds},
        )

    @property
    def interval_seconds(self) -> int | float:
        return self.params["interval_seconds"]


@dataclass(frozen=True)
class Now(Number):
    """Timestamp in integer nanoseconds of the packet or clock event being applied."""

    def __init__(self) -> None:
        super().__init__(name="Now")


@dataclass(frozen=True)
class TimeLag(Number):
    """Event-time lagged value of another numeric signal."""

    _inputs = ("input",)

    def __init__(
        self,
        input: Number | float,
        lag_seconds: int | float,
    ) -> None:
        input = _input("input", input, Number)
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
    def input(self) -> Number:
        return self.params["input"]

    @property
    def lag_seconds(self) -> float:
        return float(self.params["lag_seconds"])


__all__ = [
    "Aggregate",
    "Now",
    "PreviousPacket",
    "TimeClock",
    "TimeLag",
]
