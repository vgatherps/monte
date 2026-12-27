from .generated import RunningStats
from .signal import Number


def Aggregate(
    input_signal: Number | float,
    mode: str,
    sample_signal: Number | float | None = None,
    start_ns: int | None = None,
) -> Number:
    """Read one running statistic from the samples at or after start_ns."""
    if mode not in RunningStats._outputs:
        raise ValueError("mode must be one of " + ", ".join(RunningStats._outputs))
    return getattr(RunningStats(input_signal, sample_signal, start_ns), mode)
