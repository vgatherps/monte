# BookDiff and PassiveOFI

Use one `BookDiff` to compare successive books, then pass it to `PassiveOFI`
for each power. Each output measures order flow imbalance within the packet.
Adding bids or pulling asks contributes positively. Pulling bids or adding
asks contributes negatively.

```python
from monte.signals import BookDiff, PassiveOFI

diff = BookDiff("KURU2.MONUSDC", band_bps=15, unit="base")
linear = PassiveOFI(diff)
compressed = PassiveOFI(diff, power=0.5)
fields = [linear.net, linear.queue_cancel, compressed.net]
```

## Parameters

| Signal | Parameter | Default | Meaning |
| --- | --- | --- | --- |
| `BookDiff` | `instrument` | required | Instrument ID |
| | `band_bps` | `15` | Nonnegative distance from the previous midpoint in basis points. Zero selects the BBO. |
| | `unit` | `"notional"` | `"base"` for quantity, `"notional"` for price times quantity, or `"normalized"` to divide by the larger of the old and new weighted notional depths. |
| | `passive_only` | `True` | Match trades against removals in the same packet. Set to `False` to include fills. |
| | `decay_bps` | `None` | Positive exponential distance scale for a positive band. |
| | `levels` | `None` | Positive integer. Use the top N prices per side with reciprocal rank weights instead of the band and decay. |
| `PassiveOFI` | `diff` | required | A `BookDiff` Signal. |
| | `power` | `1` | Nonnegative exponent applied to each signed change before summing. Zero counts signed changes. |
| | `output` | `"net"` | `net`, `add`, `cancel`, `queue_add`, `queue_cancel`, `reprice_add`, or `reprice_cancel`. |

`linear.cancel` and `PassiveOFI(diff, output="cancel")` select the same Signal.
The outputs use the [PassiveOFIImpulse calculation](passive-ofi-impulse.md#behavior-and-validity),
including its trade matching and queue versus reprice rules. Keep
`PassiveOFIImpulse` for existing IDs.

## Updates and validity

Both start invalid. The first valid book seeds the comparison and gives zero
imbalance. An invalid, empty or crossed book invalidates both and clears the
packet. A snapshot reseeds the book and clears unmatched trades and removals
without adding a change to the packet total.

`BookDiff` publishes on book updates and, with `passive_only=True`, on valid
trades. `PassiveOFI` counts each change once. For example, if the best ask
drops from 20 to 14 units, `linear.net` adds 6. A buy of 6 at that price
in the same packet cancels the contribution.

At packet cleanup `PassiveOFI` resets to zero if the book is valid.
`BookDiff` retains its last change. Use `ImpulseSampler(diff)` to take a
sample when it changes. Put `linear.net` or another `PassiveOFI` output in
the column. `BookDiff` itself cannot be a column or a lookahead.
