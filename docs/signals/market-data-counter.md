# MarketDataCounts

`MarketDataCounts(instrument)` counts source book and trade updates for one
instrument. Both outputs start at a valid integer zero and never reset.
Sample either count directly for an exact integer. Python inserts `ToNumber`
when you use a count in a formula.

```python
from monte.signals import MarketDataCounts

counts = MarketDataCounts("KURU2.MONUSDC")
packets = counts.packets
updates = counts.updates
```

| Parameter | Type | Default | Description |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID |

`updates` increases by one for each trade or source book update. A multi-level
batch or snapshot counts once. `packets` increases on the first such update
in each packet. A packet with one snapshot and two trades adds three to
`updates` and one to `packets`. Both ignore synthetic book updates.

Use [the change over a window](aggregate.md) to exclude warmup from either
count. `MarketDataCounter(instrument, "packets")` and
`MarketDataCounter(instrument, "updates")` still return the same outputs.
