# Book fields

`BookLevelPrice` and `BookLevelQuantity` read the price and total quantity
at one depth on one side of the book. On AMM pools, `BookCurveNearPrice`
and `BookCurveFarPrice` read the start and end prices of that range.

- **Feed subscription:** book updates for `instrument`
- **Impulse:** no

## Parameters

| Parameter | Type | Default | Constraints |
| --- | --- | --- | --- |
| `instrument` | `str` | required | Canonical instrument ID |
| `side` | `str` | required | `"bid"` or `"ask"` |
| `level` | `int` | `0` | Zero-based aggregate book level (`>= 0`) |
| `exclude_own_orders` | `bool` | `false` | If `true`, reads the book without this strategy's own resting orders. Price and quantity only |

## Behavior And Validity

- Starts invalid until the first book update for `instrument`.
- Reads the selected field on every book update for `instrument` at
  aggregate level `level`. An aggregate book merges all resting orders sharing
  the same price into one level, sorted best-first: bids from highest price
  down, asks from lowest price up, so `level=0` is always the top of book (best
  bid or best ask), `level=1` is the second-best price, and so on.
- **AMM curve fields (`near_price`, `far_price`):** concentrated-liquidity AMMs
  (UNIV3, UNIV4, SLIPSTREAM) have no discrete resting orders; Monte instead
  represents each tick range as a synthetic book level whose execution price
  moves continuously along the pool's bonding curve from `near_price` (where a
  taker starts) to `far_price` (where consuming the entire level ends), both
  before pool fees (`near_price` at `level=0` is the pool's exact spot price).
  On UNIV3 and UNIV4, each side’s price equals its `far_price` before fees. Include
  [taker costs](../venues/market-data/univ4.md#using-pre-fee-prices) separately
  when comparing prices across venues. SLIPSTREAM includes the fee in
  `price`. Only these three venues carry curve ranges.
- **Excluding own orders (`exclude_own_orders=true`):** our quantity is taken off
  each level first and a level left empty is skipped, as in
  [`Microprice`](microprice.md#behavior-and-validity), so `level` counts the
  levels holding someone else's quantity. Recorded books never show our orders,
  so offline both settings give the same value.
- **Invalid when:**
  - The requested `level` does not exist on that side.
  - With `exclude_own_orders=true`, reaching the requested level would require
    skipping 16 or more levels occupied entirely by our orders.
  - For either curve price, the level has no AMM curve range.

## Python Usage

```python
from monte.signals import BookLevelPrice, BookLevelQuantity

best_bid = BookLevelPrice("KURU2.MONUSDC", "bid")
best_ask_qty = BookLevelQuantity("KURU2.MONUSDC", "ask")
```

`BookField(instrument, "bid", "price")` returns `BookLevelPrice(instrument, "bid")`.
Pass `"quantity"`, `"near_price"` or `"far_price"` to select a different field.
You cannot exclude own orders on an AMM curve.

## FitSignal

See [Fit Signals](fit-signals.md) for what a `FitSignal` is and how it adds
fitting metadata and a stable feature name.

These fit signals use book prices or quantities:

- [`SpreadFilteredMidpointFitSignal`](fit-signals.md#spreadfilteredmidpointfitsignal)
- [`TopOfBookImbalanceFitSignal`](fit-signals.md#topofbookimbalancefitsignal)

## Related Signals

- [`Midpoint`](midpoint.md), [`Microprice`](microprice.md): top-of-book
  composite prices.
- [`Expression`](expression.md): combine book fields (for
  example, spread or imbalance).
