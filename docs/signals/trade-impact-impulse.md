# Signed flow and trade impact

Both Signals sum trades within a packet. They start at a valid zero, publish
on each accepted trade and reset to zero after readers see the packet total.

```python
from monte.signals import SignedPowerNotionalImpulse, TradeImpactBpsImpulse

instrument = "HYPERLIQUID.HYPEUSDCP"
flow = SignedPowerNotionalImpulse(instrument)
displacement = TradeImpactBpsImpulse(instrument, power=0)
```

| Parameter | Type | Default | Description |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Feed instrument to observe |
| `power` | `float` | `0.5` | Finite, non-negative exponent |

Each trade gets a weight of `(price × size) ^ power` before summing.
Use `power=0` for equal weights or `power=1` for notional weights.

## SignedPowerNotionalImpulse

Only trades matter. A buy adds its weight and a sell subtracts it.
With the default power, a buy of 400 notional followed by a sell of 100
leaves `√400 − √100 = 10`.

## TradeImpactBpsImpulse

Each trade adds `10,000 × (price − mid) / mid × weight`, where `mid` is
the book midpoint just before the trade. Prices above the midpoint give
positive contributions regardless of side. Use `power=0` for basis points.

For example, with a bid of 99 and asks at 101 and 105, a buy that clears
101 pays 100 bps above the midpoint of 100. The next fill at 105 pays
294.12 bps above the new midpoint of 102. At `power=0`, the packet total
is 394.12 bps. When a book removal is linked to a fill, the new midpoint
applies only after that fill. Synthetic book updates do not move it.

The Signal skips trades when either side is missing, the book is crossed,
or a best price or the midpoint is non-positive or non-finite.

## Validity

Both Signals skip trades with non-positive notional or non-finite notional,
weight or contribution. A skipped trade leaves the sum unchanged. If the
sum overflows, it stays invalid until cleanup. Use [Accumulator](accumulator.md)
to keep packet totals over a longer interval.

`TradeImpactImpulse(instrument, metric, power)` still accepts
`"signed_power_notional"` (default) and `"impact_bps"`.
