from __future__ import annotations

from dataclasses import dataclass
import math
from graphlib import CycleError, TopologicalSorter
from typing import Any, Mapping, Sequence

from . import generated
from .signal import (
    Number,
    Signal,
    _readable_value,
    _require_optional_signal,
    _require_signal,
)


def _readable_ref(value: Any) -> str:
    if isinstance(value, Signal):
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
    if isinstance(value, Signal):
        return value.readable_str()
    if isinstance(value, Sequence) and not isinstance(value, str | bytes | bytearray):
        return "[" + ", ".join(_compact_readable_ref(item) for item in value) + "]"
    if isinstance(value, Mapping):
        items = ", ".join(
            f"{key}: {_compact_readable_ref(item)}" for key, item in value.items()
        )
        return f"{{{items}}}"
    return _readable_value(value)


AGGREGATE_MODES = ("sum", "delta", "min", "max", "mean", "first", "last", "count")
_BOLLINGER_BAND_OUTPUTS = ("middle", "upper", "lower", "percent_b")


class LinearCombination(generated.LinearCombination):
    def __post_init__(self) -> None:
        super().__post_init__()
        if len(self.weights) != len(self.signals):
            raise ValueError("weights and signals must have the same length")


class TreeEnsemble(generated.TreeEnsemble):
    def __post_init__(self) -> None:
        super().__post_init__()
        for i, tree in enumerate(self.trees):
            size = len(tree["left_children"])
            if not size:
                raise ValueError(f"trees[{i}] must contain at least one node")
            if any(len(values) != size for values in tree.values()):
                raise ValueError(f"trees[{i}] node arrays must have equal lengths")
            graph = TopologicalSorter()
            for node, (left, right) in enumerate(zip(tree["left_children"], tree["right_children"])):
                if left == right == -1:
                    continue
                if not (0 <= left < size and 0 <= right < size):
                    raise ValueError(f"trees[{i}] node {node} has invalid child indices ({left}, {right})")
                feature = tree["split_indices"][node]
                if not 0 <= feature < len(self.signals):
                    raise ValueError(f"trees[{i}] node {node} split_index {feature} out of range")
                graph.add(node, left, right)
            try:
                graph.prepare()
            except CycleError as exc:
                raise ValueError(f"trees[{i}] contains a cycle") from exc


@dataclass(frozen=True)
class Aggregate(Number):
    """Aggregate an input's samples over a run, from ``start_ns`` on.

    Samples at every end of packet, or each time ``sample_signal`` turns
    nonzero (as a ``TimeClock`` does on each tick). Invalid samples are
    skipped. ``delta`` sums the input's change between samples, which turns a
    running count such as ``MarketDataCounter`` into the window's increase.
    """

    _inputs = ('input_signal', 'sample_signal')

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
class Hold(Number):
    """Hold the latest input value when an update signal permits a refresh."""

    _inputs = ('input_signal', 'update_signal')

    def __init__(
        self,
        input_signal: Signal,
        update_signal: Signal,
    ) -> None:
        _require_signal("input_signal", input_signal)
        _require_signal("update_signal", update_signal)
        super().__init__(
            name="Hold",
            params={
                "input_signal": input_signal,
                "update_signal": update_signal,
            },
        )

    @property
    def input_signal(self) -> Signal:
        return self.params["input_signal"]

    @property
    def update_signal(self) -> Signal:
        return self.params["update_signal"]

    def _readable_str(self) -> str:
        return (
            "Hold("
            f"input={_readable_ref(self.input_signal)}, "
            f"update={_readable_ref(self.update_signal)}"
            ")"
        )


@dataclass(frozen=True)
class PreviousPacket(Number):
    """Emit the input signal's value from the previous packet."""

    _inputs = ('input_signal',)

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
class EWCovariance(Number):
    """Online continuous-time exponentially-weighted covariance, correlation, beta, R^2, or residual."""

    VALID_OUTPUTS = frozenset({"beta", "corr", "cov", "residual", "r2"})

    _inputs = ('x', 'y', 'clock')

    def __init__(
        self,
        x: Signal,
        y: Signal,
        clock: Signal,
        *,
        output: str = "beta",
        half_life_s: int | float = 300.0,
        min_samples: int = 10,
        min_var: int | float = 1e-12,
        demean: bool = True,
        min_w_sum: int | float = 0.0,
    ) -> None:
        _require_signal("x", x)
        _require_signal("y", y)
        _require_signal("clock", clock)
        if not isinstance(output, str) or output not in self.VALID_OUTPUTS:
            raise ValueError(f"output must be one of {sorted(self.VALID_OUTPUTS)}")
        if isinstance(min_samples, bool) or not isinstance(min_samples, int) or min_samples < 2:
            raise ValueError("min_samples must be an integer >= 2")
        if not isinstance(demean, bool):
            raise ValueError("demean must be a bool")
        for field, value in (
            ("half_life_s", half_life_s), ("min_var", min_var), ("min_w_sum", min_w_sum)
        ):
            if (
                isinstance(value, bool)
                or not isinstance(value, (int, float))
                or not math.isfinite(value)
                or value < 0
            ):
                raise ValueError(f"{field} must be a finite non-negative number")
        if half_life_s == 0:
            raise ValueError("half_life_s must be positive")
        super().__init__(
            name="EWCovariance",
            params={
                "x": x,
                "y": y,
                "clock": clock,
                "output": output,
                "half_life_s": float(half_life_s),
                "min_samples": min_samples,
                "min_var": float(min_var) or 0.0,
                "demean": demean,
                "min_w_sum": float(min_w_sum) or 0.0,
            },
        )

    @property
    def x(self) -> Signal:
        return self.params["x"]

    @property
    def y(self) -> Signal:
        return self.params["y"]

    @property
    def clock(self) -> Signal:
        return self.params["clock"]

    @property
    def output(self) -> str:
        return self.params["output"]

    @property
    def half_life_s(self) -> float:
        return self.params["half_life_s"]

    @property
    def min_samples(self) -> int:
        return self.params["min_samples"]

    @property
    def min_var(self) -> float:
        return self.params["min_var"]

    @property
    def demean(self) -> bool:
        return self.params["demean"]

    @property
    def min_w_sum(self) -> float:
        return self.params["min_w_sum"]


@dataclass(frozen=True)
class RollingRank(Number):
    """Rank or robust scale of the latest sample in a clocked window."""

    _inputs = ('input', 'clock')

    def __init__(
        self, input: Signal, clock: Signal, window: int, output: str = "rank",
        *, min_periods: int | None = None,
    ) -> None:
        _require_signal("input", input)
        _require_signal("clock", clock)
        if isinstance(window, bool) or not isinstance(window, int) or window < 2:
            raise ValueError("window must be an integer of at least 2")
        if output not in ("rank", "q25", "median", "q75", "iqr", "scaled"):
            raise ValueError("output must be rank, q25, median, q75, iqr, or scaled")
        params = {"input": input, "clock": clock, "window": window, "output": output}
        if min_periods is not None:
            if (
                isinstance(min_periods, bool)
                or not isinstance(min_periods, int)
                or not 2 <= min_periods <= window
            ):
                raise ValueError("min_periods must be an integer between 2 and window inclusive")
            # Preserve existing IDs for all full-window configurations.
            if min_periods != window:
                params["min_periods"] = min_periods
        super().__init__(name="RollingRank", params=params)

    @property
    def min_periods(self) -> int:
        """Effective number of observations required before publishing."""
        return self.params.get("min_periods", self.window)

    @property
    def input(self) -> Signal:
        return self.params["input"]

    @property
    def clock(self) -> Signal:
        return self.params["clock"]

    @property
    def window(self) -> int:
        return self.params["window"]

    @property
    def output(self) -> str:
        return self.params["output"]


@dataclass(frozen=True)
class BollingerBand(Number):
    """One output of exponentially weighted Bollinger bands on an explicit clock.

    Samples ``input`` exactly when ``EMA(input, clock, length)`` would, so
    ``output="middle"`` equals that EMA. ``upper`` and ``lower`` are the middle
    plus and minus ``num_std`` standard deviations (floored at ``min_std`` when
    provided), and ``percent_b`` places the last sampled input within the band
    (0 at ``lower``, 1 at ``upper``).
    """

    _inputs = ('input', 'clock', 'length', 'num_std', 'min_std')

    def __init__(
        self,
        input: Signal,
        clock: Signal,
        length: Signal,
        num_std: Signal,
        output: str,
        min_std: Signal | None = None,
    ) -> None:
        _require_signal("input", input)
        _require_signal("clock", clock)
        _require_signal("length", length)
        _require_signal("num_std", num_std)
        _require_optional_signal("min_std", min_std)
        if output not in _BOLLINGER_BAND_OUTPUTS:
            raise ValueError(
                "output must be 'middle', 'upper', 'lower', or 'percent_b'"
            )
        super().__init__(
            name="BollingerBand",
            params={
                "input": input,
                "clock": clock,
                "length": length,
                "num_std": num_std,
                "output": output,
                # Omit the default to preserve existing Signal IDs.
                **({} if min_std is None else {"min_std": min_std}),
            },
        )

    @property
    def input(self) -> Signal:
        return self.params["input"]

    @property
    def clock(self) -> Signal:
        return self.params["clock"]

    @property
    def length(self) -> Signal:
        return self.params["length"]

    @property
    def num_std(self) -> Signal:
        return self.params["num_std"]

    @property
    def min_std(self) -> Signal | None:
        return self.params.get("min_std")

    @property
    def output(self) -> str:
        return str(self.params["output"])

    def _readable_str(self) -> str:
        label = (
            f"BollingerBand.{self.output}("
            f"input={_readable_ref(self.input)}, "
            f"length={_readable_ref(self.length)}, "
            f"num_std={_readable_ref(self.num_std)}, "
            f"clock={_readable_ref(self.clock)}"
        )
        if self.min_std is not None:
            label += f", min_std={_readable_ref(self.min_std)}"
        return f"{label})"
