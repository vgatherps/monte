from graphlib import CycleError, TopologicalSorter

from . import _params, generated
from .signal import Number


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


def BollingerBand(
    input: Number | float,
    clock: Number | float,
    length: Number | float,
    num_std: Number | float,
    output: str,
    min_std: Number | float | None = None,
) -> Number:
    if output not in generated.BollingerBands._outputs:
        raise ValueError("output must be one of " + ", ".join(generated.BollingerBands._outputs))
    return getattr(generated.BollingerBands(input, clock, length, num_std, min_std), output)


def Aggregate(
    input_signal: Number | float,
    mode: str,
    sample_signal: Number | float | None = None,
    start_ns: int | None = None,
) -> Number:
    """Read one running statistic from the samples at or after start_ns."""
    if mode not in generated.RunningStats._outputs:
        raise ValueError("mode must be one of " + ", ".join(generated.RunningStats._outputs))
    return getattr(generated.RunningStats(input_signal, sample_signal, start_ns), mode)


def EWCovariance(
    x: Number | float,
    y: Number | float,
    clock: Number | float,
    *,
    output: str = "beta",
    half_life_s: float = 300.0,
    min_samples: int = 10,
    min_var: float = 1e-12,
    demean: bool = True,
    min_w_sum: float = 0.0,
) -> Number:
    """Select one regression or covariance statistic."""
    if output not in ("beta", "corr", "cov", "residual", "r2"):
        raise ValueError("output must be one of beta, corr, cov, residual, r2")
    moments = generated.EWMoments(x, y, clock, half_life_s, demean)
    if output == "cov":
        _params.number("min_var", min_var, min=0)
        return generated.EWCov(moments, min_samples, min_w_sum)
    if output == "beta":
        return generated.EWBeta(moments, min_samples, min_var, min_w_sum)
    if output == "residual":
        return generated.EWResidual(moments, min_samples, min_var, min_w_sum)
    corr = generated.EWCorr(moments, min_samples, min_var, min_w_sum)
    return generated.Expression("s0 * s0", [corr]) if output == "r2" else corr


class RollingWindow(generated.RollingWindow):
    def __post_init__(self) -> None:
        super().__post_init__()
        if self.min_periods is not None and not 2 <= self.min_periods <= self.window:
            raise ValueError("min_periods must be between 2 and window inclusive")


def RollingRank(
    input: Number | float, clock: Number | float, window: int, output: str = "rank",
    *, min_periods: int | None = None,
) -> Number:
    """Select one order statistic from the clocked window."""
    if output not in ("rank", "q25", "median", "q75", "iqr", "scaled"):
        raise ValueError("output must be one of rank, q25, median, q75, iqr, scaled")
    if isinstance(min_periods, int) and min_periods == window:
        min_periods = None
    samples = RollingWindow(input, clock, window, min_periods)
    if output == "rank":
        return generated.WindowRank(samples)
    if output == "q25":
        return generated.WindowQ25(samples)
    if output == "median":
        return generated.WindowMedian(samples)
    if output == "q75":
        return generated.WindowQ75(samples)
    width = generated.Expression("s0 - s1", [generated.WindowQ75(samples), generated.WindowQ25(samples)])
    if output == "iqr":
        return width
    return generated.Expression("(s0 - s1) / s2", [generated.WindowLatest(samples), generated.WindowMedian(samples), width])


class RealizedApy(generated.RealizedApy):
    def __init__(self, input: Number | float, window_s: float, min_window_s: float | None = None) -> None:
        for name, value in (("window_s", window_s), ("min_window_s", min_window_s)):
            if value is None and name == "min_window_s":
                continue
            if isinstance(value, bool) or not isinstance(value, int | float) or not 1 <= value * 1e9 < 2**64:
                raise ValueError(f"{name} must be positive and fit u64 nanoseconds")
        if min_window_s is not None and min_window_s > window_s:
            raise ValueError("min_window_s must be at most window_s")
        super().__init__(input, window_s, None if min_window_s == window_s else min_window_s)

    @property
    def min_window_s(self) -> float:
        return float(self.params.get("min_window_s", self.window_s))
