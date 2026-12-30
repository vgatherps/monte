# Constant

Always emits a fixed numeric value.

- **Feed subscription:** none
- **Dependencies:** none
- **Impulse:** no

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `value` | `int \| float` | required | Numeric literal |

## Behavior And Validity

- Starts valid and always emits `value`.
- Has no feed subscriptions or Signal dependencies.
- Commonly passed as a parameter Signal (such as `length`, `half_life`, or
  `num_std`) to [`EMA`](ema.md), [`WeightedEMA`](weighted-ema.md),
  [`VolumeClockedEMA`](volume-clocked-ema.md), or
  [`BollingerBands`](bollinger-band.md), or as a constant valuation in tests.

## Python Usage

```python
from monte.signals import Constant

ema_length = Constant(100)
```

## Related Signals

- [`Invalid`](invalid.md): constant always-invalid Signal.
