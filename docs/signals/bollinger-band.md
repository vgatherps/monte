# BollingerBands

Computes exponentially weighted Bollinger bands on an explicit `clock` signal.

Bollinger bands form a rolling volatility envelope around the input's moving
average: `upper` and `lower` widen during volatile regimes and tighten when the
market is calm, giving a regime-adaptive sense of how extreme the current value
is. `percent_b` rescales that position like a z-score—`0.5` sits right at the
rolling mean, `0` and `1` sit at `±num_std` standard deviations, and values
below `0` or above `1` indicate moves outside the band.

```text
alpha         = 2.0 / (max(length, 2.0) + 1.0)
diff          = (input - previous_input) + previous_residual
residual      = (1.0 - alpha) * diff
mean          = input - residual
variance      = (1.0 - alpha) * (variance + alpha * diff^2)
effective_std = max(sqrt(variance), min_std)   # min_std defaults to 0
upper         = mean + num_std * effective_std
lower         = mean - num_std * effective_std
percent_b     = 0.5 + residual / (2 * num_std * effective_std)
```

- **Dependencies:** `input`, `clock`, `length`, `num_std`, optional `min_std`
- **Impulse:** no

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `input` | `Signal` | required | Numeric Signal to track |
| `clock` | `Signal` | required | Numeric Signal; samples when `clock` is valid and nonzero |
| `length` | `Signal` | required | Number or numeric Signal; clamped to `max(length, 2.0)` |
| `num_std` | `Signal` | required | Number or numeric Signal; must be non-negative when read |
| `min_std` | `Signal` or `None` | `None` | Non-negative floor on the standard deviation, in units of `input`. Omit for zero. |

## Behavior And Validity

- With the same samples, `bands.middle` equals [`EMA`](ema.md) with the
  same `input`, `clock`, and `length`. While the clock stays nonzero, a
  change to `num_std` or `min_std` also takes a sample. A
  [`TimeClock`](time-clock.md) avoids these extra samples.
- A floor keeps a one-tick move after a quiet period from looking like a
  breakout. For example, with `min_std` set to one tick and `num_std` set
  to two, the bands stay at least two ticks from the mean.
- The first valid sample sets `mean = input`, `residual = 0`, and `variance = 0`, so the band
  starts narrow and widens over roughly `length` samples.
- **Outputs:**
  - `middle`: exponentially weighted mean (ignores `num_std`).
  - `upper` / `lower`: `middle ± num_std * effective_std`.
  - `percent_b`: `(input - lower) / (upper - lower)` for the last sampled input
    (`0` at `lower`, `1` at `upper`). Invalid while the band has zero width
    (`upper == lower`) or twice the half-width overflows. Using the residual
    directly avoids subtracting nearly equal prices when the band is narrow.
- **Invalidation and restart:**
  - A clocked update where `input` or `length` is invalid invalidates the
    output and restarts from the next valid sample.
  - An invalid or negative `num_std` or `min_std` invalidates `upper`,
    `lower`, and `percent_b`. The mean and variance keep updating.
- One node computes all four outputs. A reference to `bands.upper` is the
  node ID followed by `.upper`.
## Python Usage

`BollingerBand(input, clock, length, num_std, output="upper")` selects `BollingerBands(input, clock, length, num_std).upper`.

```python
from monte.signals import BollingerBands, Midpoint, TimeClock

mid = Midpoint("COINBASE.MONUSD")
clock = TimeClock(interval_seconds=1.0)
bands = BollingerBands(mid, clock, 60, 2.0)
width = bands.upper - bands.lower
pct_b = bands.percent_b
```

## Related Signals

- [`EMA`](ema.md): identical to `BollingerBands(...).middle` without
  tracking variance.
- [`TimeClock`](time-clock.md): typical `clock` input for fixed-interval bands.
