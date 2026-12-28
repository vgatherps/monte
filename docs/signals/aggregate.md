# RunningStats

`RunningStats` computes eight statistics over the same samples. Read them
throughout a run or use `EndSampler` to get one final row.

```python
from monte.signals import MarketDataCounts, Midpoint, RunningStats, TimeClock

instrument = "KURU2.MONUSDC"
start_ns = 1_782_205_260_000_000_000
prices = RunningStats(Midpoint(instrument), TimeClock(1), start_ns=start_ns)
mean_mid = prices.mean
max_mid = prices.max
window_packets = RunningStats(MarketDataCounts(instrument).packets, start_ns=start_ns).delta
```

| Parameter | Type | Default | Description |
| --- | --- | --- | --- |
| `input_signal` | `Number` or `float` | required | Value to sample |
| `sample_signal` | `Number`, `float` or `None` | `None` | Optional trigger, often a [TimeClock](time-clock.md) |
| `start_ns` | `int` or `None` | `None` | First timestamp to count, in non-negative nanoseconds |

Without a trigger, the Signal samples at every packet end, including clock
ticks, before impulses reset. With a trigger, it samples when the trigger
turns valid and nonzero. Cleanup can rearm the trigger but never samples.
Invalid or non-finite inputs are skipped.

`sum`, `count` and `delta` start at a valid zero. `sum` adds the samples
and `count` counts them. `delta` adds the change since each preceding
sample, using zero before the first. Samples before `start_ns` only move
that baseline. For example, if a [packet counter](market-data-counter.md)
reads 12 before the window and then 13 and 14 inside it, `delta` is 2.

`min`, `max`, `mean`, `first` and `last` become valid on the first counted
sample. `mean` is `sum / count`. An overflow invalidates the affected
outputs. The statistics never reset during a run. For a resettable sum,
use [Accumulator](accumulator.md).

`Aggregate(input_signal, mode, sample_signal, start_ns)` still returns the
output named by `mode`, for example `"mean"`.
