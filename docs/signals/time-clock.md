# TimeClock

Pulses `1.0` on an absolute fixed-interval time grid and resets to `0.0` during
after-packet cleanup.

- **Feed subscription:** none (driven by the runtime's time clock)
- **Impulse:** yes

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `interval_seconds` | `int \| float` | required | Must round to a positive `u64` number of nanoseconds |

## Behavior And Validity

- Starts valid at `0.0`.
- Emits `1.0` on each tick of the runtime's clock matching `interval_seconds`;
  the graph routes it no other clock's ticks.
- After Actors and samplers read the pulse, it returns to `0.0` before the
  other impulses reset. Readers see both edges as ordinary changes, so an
  expression such as `s0 == 0` turns on again after the sample.
- At a candle close, the clock resets with the other impulses instead.
  That reset runs cleanup handlers, not ordinary change handlers.
- Every tick also runs the strategy's time-clock cycle, which re-prices Actors
  only if their valuation changed. See
  [Clock Ticks](../architecture/packet-lifecycle.md#clock-ticks).
- Commonly used as the `clock` input to [`EMA`](ema.md),
  [`WeightedEMA`](weighted-ema.md), or [`BollingerBands`](bollinger-band.md), or
  as the `sample_signal` of [`RunningStats`](aggregate.md) for fixed-time sampling.

## Python Usage

```python
from monte.signals import EMA, Midpoint, TimeClock

clock = TimeClock(interval_seconds=0.5)
mid_ema = EMA(
    input=Midpoint("COINBASE.MONUSD"),
    clock=clock,
    length=100,
)
```

## Related Signals

- [`Now`](now.md): timestamp in integer nanoseconds of the current packet or
  clock event.
- [`EMA`](ema.md), [`BollingerBands`](bollinger-band.md),
  [`RunningStats`](aggregate.md): Signals commonly driven by `TimeClock`.
