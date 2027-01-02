# Signal Callbacks

The graph calls a Signal when a subscribed event arrives or an input changes.
Before each event handler runs, its inputs reflect that event, including
values computed by other Signals.

Actors and samplers can read the graph after a market update or at the end
of the packet. End-of-packet readers see the packet totals before impulses reset.

Read [Signals](signals.md) and [Why a Signal Graph?](why-signal-graph.md) first
for the high-level model. Exact phase order:
[Packet Lifecycle](../architecture/packet-lifecycle.md). Implementing a Signal
step by step:
[Writing A New Signal](../core-workflow/writing-a-new-signal.md).

## Contents

- [Why Callbacks Exist](#why-callbacks-exist)
- [The Callback Model](#the-callback-model)
  - [Outputs and notifications](#outputs-and-notifications)
- [Choosing The Right Callback](#choosing-the-right-callback)
- [Market-Data Callbacks](#market-data-callbacks)
- [Dependency Callbacks](#dependency-callbacks)
- [Packet-Tail Callbacks](#packet-tail-callbacks)
- [Time-Clock Callbacks](#time-clock-callbacks)
- [Event Time](#event-time)
- [Where Consumers Fit](#where-consumers-fit)

## Why Callbacks Exist

An external data stream delivers thousands of discrete events per second
(incoming network updates, timer ticks, batch boundaries). In a naive
pull-based design, either:

- every node recomputes on every event (wasting CPU on unrelated branches of
  the graph), or
- stateful nodes (like rolling averages or event counters) get out of sync
  depending on who happened to read them and when.

A **push-based callback model** solves both problems:

1. **Sparse work:** each event wakes only the nodes that explicitly subscribed
   to it, plus the downstream nodes whose inputs actually changed.
2. **Consistent state:** every node sees a single, deterministic sequence of
   updates regardless of which external consumers are attached.

## The Callback Model

### Startup: one topological order for the entire graph

When `SignalGraph` is constructed, it validates that there are no missing
references or cycles and sorts the nodes into a flat array in topological
order, with one index per configured output:

- If node `B` depends on node `A`, then `index(A) < index(B)`.
- Unrelated nodes are ordered deterministically by Signal ID.
- The graph assigns one bit to each callback. The callbacks of a Signal
  share its state and outputs.

### Runtime: inputs settle before an event handler runs

An update sets the bits of its subscribers. The graph runs those callbacks
in order. Publishing an output sets the bits of its readers later in the
same pass. A Signal's startup callback runs before `change`, and `change`
runs before a separate event callback. If one method handles both, as in
`#[on(now, change, cleanup)]`, it runs once even when both routes wake it.

### Concrete walkthrough (diamond DAG)

Suppose a graph has four nodes sorted in topological order:

```mermaid
flowchart LR
    A["A (idx 0)<br/>subscribed to event"] --> B["B (idx 1)<br/>subscribed to event, depends on A"]
    A --> C["C (idx 2)<br/>depends on A"]
    B --> D["D (idx 3)<br/>depends on B, C"]
    C --> D
```

When the event fires:

1. `A` publishes a value. The graph schedules `B` and `C`.
2. `B` handles the input change before its own event callback. Either can
   wake `D`.
3. `C` reads the new `A`. If `C` also wakes `D`, `D` still runs only once.
4. `D` reads the final values of both `B` and `C`.

### Outputs and notifications

At the end of each pass, the graph reports the ID of each selected output
that woke its readers, once per output and in output order. Read the value
with `SignalGraph::signal`. It returns `None` when the output is invalid.

Use `write` for a price or moving average. It wakes readers if the value
changes or becomes valid. Use `write_noeq` for an occurrence: two consecutive
buys can both emit `+1`, and the accumulator needs to see both. `invalidate`
wakes readers only when the output was valid.

## Choosing The Right Callback
Every callback follows the same topological-order rule; they differ only in
**which event triggers them** and **when they run inside a batch (packet)**.

| What the Signal needs | Declare | Implement | Examples |
| --- | --- | --- | --- |
| Raw payload before the local `Feed` changes | `#[on(market_data(instrument, MarketDataUpdateFilter::TRADES))]` | `&MarketDataUpdate` | `AggressorTrade` |
| Updated book | `#[on(book(instrument))]` | `&FeedBookUpdate` | `Midpoint`, `BookLevelPrice`, `BookCurveNearPrice` |
| Multi-level update or snapshot | `#[on(multi_book(instrument))]` | `&FeedMultiLevelBookUpdate` | `BookDiff` |
| Normalized trade prints | `#[on(trade(instrument))]` | `&FeedTradeUpdate` | `Trade` |
| Scalar feed values | `#[on(scalar(instrument))]` | Handler taking `&FeedScalarUpdate` | `ExternalScalar` |
| Completed candles during [historical candle replay](../core-workflow/candle-replay.md) | `#[on(candle(instrument))]` | Handler taking `&Candle` | [`Candle`](../signals/candle-field.md) |
| Outputs of other Signals | `Input` or `Inputs` fields | `#[on(change, cleanup)]` or `#[on(change, ignore_cleanup)]` | `Expression`, `LinearCombination`, `Hold`, `EMA` |
| A packet-final value | `#[on(before_end_of_packet)]` | Packet-final handler | `Accumulator`, `RunningStats` |
| Resetting a one-shot impulse after consumers read the packet | `#[on(after_packet)]` | Reset handler | `Trade`, `TradePacket`, `AggressorTrade` |
| Reflecting post-read cleanup resets | Input dependencies | `#[on(change, cleanup)]` | `Expression`, `Cond`, `LinearCombination` |
| Synthetic periodic timer ticks | `#[on(clock(interval_ns))]` | Clock handler, then `clock_reset` after consumers read the pulse | `TimeClock` |
| Event timestamp whenever it advances | `#[on(now)]` | Read `io.now.ns()` from `now: Now<'a>` | `ImpliedApy`, `Now` |
| This strategy's resting orders (live strategies only) | `#[on(own_orders(instrument, [bids, asks]))]` | `&OwnOrdersUpdate` carries the instrument and the current feed if available. Read orders and retained levels from `OwnOrders`. | `Microprice`, `Midpoint`, book levels and depth prices with `exclude_own_orders` |

## Market-Data Callbacks

For each market update:

1. The engine advances `now_ns` and runs time subscribers.
2. `market_data` handlers see the raw payload, including venue-specific
   fields such as taker order IDs, before the local `Feed` changes.
3. The engine applies the update to the `Feed`.
4. Book, multi-level book, trade and scalar callbacks read the new state.

Notes on normalized book callbacks:

- **The event carries the updated `Feed`.** Read best bid, best ask, depth, or
  book-derived prices from it. A `BookPricing` field shares depth calculations.
- **A multi-level batch is one callback.** A venue message touching many price
  levels wakes each subscribed Signal once against the final `Feed` state, not
  once per level. `book` handles batches unless the Signal has a separate
  `multi_book` handler.
- **Synthetic book callbacks can follow trade cleaning.** On some venues, trade
  prints arrive slightly before the corresponding book diff, so the engine
  locally removes traded quantity from the book and emits a synthetic book
  callback to refresh book-derived Signals. Signal sampling counts each as a
  book update (and as a BBO change if it moves the best bid or offer); a custom
  Signal should decide explicitly whether synthetic updates count for its logic.

## Dependency Callbacks

An input can change validity without changing its last value. With `#[signal]`,
declare inputs on the `Io` struct. The graph resolves them at startup.
It calls `change` once per propagation pass for either kind of change.
Use `get()` for the current value. `written()` tells you whether this pass
wrote the input, including an invalidation. `written_valid()` returns the
value only for a valid write in this pass. During cleanup, `EMA` ignores resets and
`BollingerBands` refreshes its outputs without taking another sample.
`TimeLag` records its input in `#[on(change, cleanup)]` and publishes the
lagged observation in `#[on(now)]`.

## Packet-Tail Callbacks
Because a single packet can contain multiple updates (and multiple callback
waves), `SignalGraph` provides two batch-level hooks at the end of every
packet. Both walk their subscribed nodes in topological order:

| Phase | When it runs | Purpose | How dependents are notified |
| --- | --- | --- | --- |
| `before_end_of_packet` | Before packet-final readers run | Compute packet totals, as `Accumulator` does | Input changes and packet-final callbacks run in one pass. |
| `after_packet` | After packet-final readers run | Reset impulses | All scheduled callbacks run before `cleanup` propagates their writes. |

- `#[on(after_packet)]` runs once if the Signal called `schedule()` on its
  `AfterPacket` port. For example, a trade waiting to be matched with a
  book change must expire at the packet end even if no output changed.
- **The impulse lifecycle:**
  1. A handler calls `write_noeq` and schedules `after_packet`.
  2. Downstream Signals and external consumers observe that value during the
     packet and at end-of-packet.
  3. The after-packet handler resets the impulse to its neutral value (or invalid)
     before the next packet begins.
- **Never emit a consumer-visible value in `after_packet`**—consumers have
  already read the graph for the current packet.

## Time-Clock Callbacks

The event loop schedules every distinct clock interval in the graph.
A tick sets each matching `TimeClock` to `1.0` and schedules a reset
through its `ClockReset` port. The graph runs
`before_end_of_packet`, then Actors and samplers read the results.
The graph then calls `#[on(clock_reset)]` on the clocks that fired. A fall
to `0.0` runs ordinary `change` handlers, including those marked
`ignore_cleanup`. Only then does the graph run `after_packet` handlers.
For example, an EMA that reads the pulse as data and always samples sees
both `1.0` and `0.0`. An EMA gated by the pulse samples only at `1.0`.

[Candle replay](../core-workflow/candle-replay.md) resets the clock with
the other impulses in one cleanup pass at candle close. See [Clock Ticks](../architecture/packet-lifecycle.md#clock-ticks)
for interleaved intervals and sampler-only ticks.

## Event Time

The graph maintains `now_ns`, the nanosecond timestamp of the event currently
being processed. Read it via `io.now.ns()` inside callbacks (or
`MarketDataEngine::now_ns()` outside).

- **Event time, not wall clock:** in offline replay, `now_ns` comes from the
  recorded packet/clock timestamps. In live mode, it is set once per packet to
  the process's receive time (and never steps backward). It stays fixed from a
  packet's first update through its after-packet cleanup. See
  [Timestamps](timestamps.md).
- Candle replay sets `now_ns` to the exclusive end of each candle before
  calling `candle` handlers.
- **Time subscribers run first:** whenever `now_ns` advances, `#[on(now)]`
  handlers run in graph order, then changes propagate downstream,
  all *before* the packet's updates are applied.

### Depend on elapsed time, never on callback count

How often `now_ns` advances depends on what is attached to the graph: offline
signal sampling may inject extra periodic `ClockSampler` ticks that do not
exist in simulation or live trading.

- **Wrong:** doing a fixed step of work per callback (e.g., multiplying by a
  constant decay factor in `#[on(now)]` or counting callbacks). Adding a
  sampler changes the Signal's output.
- **Right:** store `last_ns` and compute from elapsed time
  `io.now.ns() - last_ns` (e.g., `exp(-elapsed / tau)`). Extra no-op time
  callbacks then leave the value identical across sampling, simulation, and
  live trading.

## Where Consumers Fit

Market-update readers see changes before the end-of-packet handlers run.
Packet-final readers also see those handlers' results. Neither reads during cleanup.

```mermaid
flowchart TD
    Update[Market update] --> Now[Advance event time]
    Now --> Raw[Raw market-data callbacks]
    Raw --> Feed[Update the Feed]
    Feed --> Norm[Book, trade or scalar callbacks]
    Norm --> Readers[Market-update Actors and samplers]
    Readers -->|more updates| Update
    Readers -->|last update| EOP[before_end_of_packet]
    EOP --> Consumers[Packet-final Actors and samplers]
    Consumers --> After[after_packet and cleanup]
```
