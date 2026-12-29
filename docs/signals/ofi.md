# Order Flow Imbalance

`BookDiff` compares successive books. Share it across as many OFI signals
and powers as you need. Adding bids or pulling asks contributes positively.
Adding asks or pulling bids contributes negatively.

```python
from monte.signals import BookDiff, OFIAdd, OFICancel, OFINet

diff = BookDiff("KURU2.MONUSDC", levels=3, unit="base")
adds = OFIAdd(diff)
cancels = OFICancel(diff)
net = OFINet(diff, power=0.5)
columns = [adds.total, cancels.queue, cancels.reprice, net]
```

| Signal | What it measures within a packet |
| --- | --- |
| `OFIAdd(diff, power=1)` | Signed additions. `queue` increases an existing level, `reprice` opens a new one, and `total` counts both. |
| `OFICancel(diff, power=1)` | Signed removals. `queue` reduces a level, `reprice` clears it, and `total` counts both. |
| `OFINet(diff, power=1)` | The net of additions and cancellations on each update. Use the signal itself as the column. |

Each signal applies `sign(x) * abs(x)**power` to each change before summing.
`power=0` counts signed changes. With `power=0.5`, a net change of 9 counts
as 3. For powers other than 1, summing separately powered components need
not give the same result as powering the total.

`PassiveOFIImpulse(instrument, component="queue_cancel")` is shorthand for
`OFICancel(BookDiff(instrument)).queue`. It returns the selected signal.

## BookDiff settings

| Setting | Default | Meaning |
| --- | --- | --- |
| `instrument` | required | Feed instrument. |
| `band_bps` | `15` | Distance from the previous midpoint in basis points. Zero compares only the best bid and ask. |
| `levels` | `None` | Use prices at or better than the old book's Nth best on each side, instead of a band or decay. Old and new prices are ranked together, best first, and weighted by `1 / rank`. |
| `decay_bps` | `None` | Exponential distance scale in basis points for a positive band. |
| `unit` | `"notional"` | `"base"` uses quantity. `"notional"` multiplies by price. `"normalized"` divides notional by the larger of the old and new weighted depths. |
| `passive_only` | `True` | Match removals to trades in the same packet. Set to `False` to include fills. |

## Updates and validity

The first valid book seeds the comparison and gives zero imbalance. A crossed
or empty book invalidates the signals. A snapshot replaces the reference book
and clears pending matches without adding flow. On `PENDLELOB` every image
is a full snapshot, so changes between images contribute no passive flow.

For example, if the best ask drops from 20 to 14 units, cancellations in base
units rise by 6. A buy of 6 at that price in the same packet cancels that
contribution, whether the trade or the reduction came first.
An unmatched trade counts as the opposite flow immediately. If the buy
arrives alone, it contributes −6 now. If the ask falls by 6 in a later
packet, that packet records +6.

When a trade arrives first and sweeps several tracked levels, only the removal
at the execution price can match it. The other levels count as passive
cancellations, even if the execution price lies outside the tracked window.

Off-book trades, such as fills of Retail Price Improvement (RPI) orders,
remove no visible depth and never change the signal. This depends on the
venue flagging the trade. Recordings made before the flag was archived treat
these fills as ordinary trades.

The three numeric signals reset to zero after each packet while the book is
valid. `BookDiff` holds the latest `BookChange`. It can trigger an
`ImpulseSampler`, but it is not a numeric column.
