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
- [Dirty Flags](#dirty-flags)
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
- Every subscription list (per instrument, per callback kind, per timer
  interval) is stored as a **pre-sorted slice of topological indices**.

### Runtime: inputs settle before an event handler runs

The graph walks subscribers in dependency order. Before each event handler,
it runs all pending input changes through that Signal, including the Signal's
own `change` handler. It then finishes any remaining calculations.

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

### Snapshots and `SignalUpdate`

Callbacks never pass values directly to each other. Instead:

- The runtime maintains a flat snapshot array of every Signal's latest
  `(value, is_valid)` inside `SignalContext`.
- For `#[signal]`, the graph publishes the handler's writes and computes
  the flags. Custom Rust values live in typed slots in the graph.
- A direct `Signal` callback reads `&SignalContext`, mutates `self`, and
  returns a `SignalUpdate`:

  ```rust
  SignalUpdate {
      value_dirty: bool,
      validity_changed: bool,
  }
  ```

- For a direct implementation, either flag tells the graph to call
  `signal.snapshot()` and schedule dependents. By default, `snapshot()`
  reads `value()` and `is_valid()`.

## Dirty Flags

Direct `Signal` implementations return these flags. With `#[signal]`, use
`set` for a value change, `emit` for every occurrence, and `invalidate`
when the output is no longer valid.

| Return | When |
| --- | --- |
| `value_dirty = true` | Downstream Signals should react to this callback as a value event. |
| `validity_changed = true` | `is_valid` flipped (`false -> true` or `true -> false`). |
| Both | Both changed. |
| `SignalUpdate::none()` | Nothing changed; downstream Signals should not run. |

- **Continuous Signals** (e.g., a price or moving average): set `value_dirty`
  when the stored value actually changed.
- **One-shot / impulse Signals** (e.g., "the size of the event that just
  happened"): set `value_dirty = true` even when the numeric value repeats. Two
  consecutive buy events can both emit `+1`, and downstream accumulators still
  need to see the second one.

## Choosing The Right Callback

Every callback follows the same topological-order rule; they differ only in
**which event triggers them** and **when they run inside a batch (packet)**.

| What the Signal needs | Declare | Implement | Examples |
| --- | --- | --- | --- |
| Raw, venue-specific update payload *before* local `Feed` state updates | `#[on(market_data(instrument, MarketDataUpdateFilter::TRADES))]` or `market_data_update_subscriptions()` + `market_data_update_filter()` | Handler taking `&MarketDataUpdate` or `on_market_data_update` | `AggressorTradeImpulse` |
| Normalized book state *after* local `Feed` updates | `#[on(book(instrument))]` or `book_update_subscriptions()` | Handler taking `&FeedBookUpdate` or `on_book_update`; direct implementations can override `on_multi_level_book_update` | `Midpoint`, `BookLevel`, `BookCurve` |
| Normalized trade prints | `#[on(trade(instrument))]` or `trade_update_subscriptions()` | Handler taking `&FeedTradeUpdate` or `on_trade_update` | `TradeAttrImpulse`, trade counters |
| Scalar feed values | `#[on(scalar(instrument))]` | Handler taking `&FeedScalarUpdate` | `ExternalScalar` |
| Completed candles during [historical candle replay](../core-workflow/candle-replay.md) | `#[on(candle(instrument))]` | Handler taking `&Candle` | [`Candle`](../signals/candle-field.md) |
| Outputs of other Signals | `Input` or `Inputs` fields, or `dependencies()` and `resolve_dependencies()` | `#[on(change, cleanup)]` or `#[on(change, ignore_cleanup)]`; direct implementations use `on_signal_update` and `on_signal_valid_update` | `Expression`, `LinearCombination`, `Hold`, `EMA` |
| A packet-final value | `#[on(before_end_of_packet)]` or `before_end_of_packet_subscribed()` | Packet-final handler or `on_before_end_of_packet` | `Accumulator` |
| Resetting a one-shot impulse *after* consumers read the packet | `#[on(after_packet)]` or `after_packet_subscribed()` (optionally `after_packet_only_when_updated()`) | Reset handler or `on_after_packet` | `TradeAttrImpulse`, `TradePacketAccumulatorImpulse`, `AggressorTradeImpulse` |
| Reflecting post-read cleanup resets | Input dependencies | `#[on(change, cleanup)]` or `on_after_packet_signal_changed` | `Expression`, `Cond`, `LinearCombination` |
| Synthetic periodic timer ticks | `#[on(clock(interval_ns))]` | Clock handler, then `after_packet` for a pulse | `TimeClock` |
| Event timestamp whenever it advances | `#[on(now)]` or `now_subscribed()` | Use `now: Now<'a>` and read `io.now.ns()`, or `ctx.now_ns()` in `on_now_changed` | `ImpliedApy`, `Now` |
| This strategy's resting orders (live strategies only) | `#[on(own_orders(instrument, [bids, asks]))]` | Read `io.orders.get(instrument)` or `io.orders.level(instrument, side, index)` on an `OwnOrders` field | `Microprice` and `Midpoint` with `exclude_own_orders` |

## Market-Data Callbacks

For each market update:

1. The engine advances `now_ns` and runs time subscribers.
2. `market_data` handlers see the raw payload, including venue-specific
   fields such as taker order IDs, before the local `Feed` changes.
3. The engine applies the update to the `Feed`.
4. Book, multi-level book, trade and scalar callbacks read the new state.

Notes on normalized book callbacks:

- **The event carries the updated `Feed`.** Read best bid, best ask, depth, or
  book-derived prices from it or through `SignalContext` helpers.
- **A multi-level batch is one callback.** A venue message touching many price
  levels wakes each subscribed Signal once against the final `Feed` state, not
  once per level.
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
Use `get()` for the current value or `fired()` for a valid value that
notified in this pass. During cleanup, `EMA` ignores resets and
`BollingerBand` refreshes its outputs without taking another sample.
`TimeLag` records its input in `#[on(change, cleanup)]` and publishes the
lagged observation in `#[on(now)]`.

Direct `Signal` implementations declare `dependencies()` and resolve each
`Dependency` in `resolve_dependencies()`. In one visit the graph calls
`on_signal_update` for a value change, then `on_signal_valid_update` for a
validity change.

## Packet-Tail Callbacks
Because a single packet can contain multiple updates (and multiple callback
waves), `SignalGraph` provides two batch-level hooks at the end of every
packet. Both walk their subscribed nodes in topological order:

| Phase | When it runs | Purpose | How dependents are notified |
| --- | --- | --- | --- |
| `before_end_of_packet` | Before packet-final readers run | Compute packet totals, as `Accumulator` does | Normal dependency handlers run through each subscriber's index before its callback so it sees settled inputs. |
| `after_packet` | After packet-final readers run | Reset impulses | `cleanup` or `on_after_packet_signal_changed` runs instead of normal dependency handlers. |

- `#[on(after_packet)]` runs if a handler ran during the packet, even if it
  wrote nothing. Startup alone does not schedule cleanup. Direct implementations can opt into cleanup after a
  reported change with `after_packet_only_when_updated()`.
- **The impulse lifecycle:**
  1. A handler calls `emit`, or a direct callback returns `value_dirty = true`.
  2. Downstream Signals and external consumers observe that value during the
     packet and at end-of-packet.
  3. The after-packet handler resets the impulse to its neutral value (or invalid)
     before the next packet begins.
- **Never emit a consumer-visible value in `on_after_packet`**—consumers have
  already read the graph for the current packet.

## Time-Clock Callbacks

The event loop schedules every distinct clock interval in the graph.
A tick sets each matching `TimeClock` to `1.0`. The graph runs
`before_end_of_packet`, then Actors and samplers read the results.
`after_packet` resets the clocks to `0.0` along with the other impulses.
Use `cleanup` to react to those resets without counting another tick.

[Candle replay](../core-workflow/candle-replay.md) uses the same sequence
at each candle close. See [Clock Ticks](../architecture/packet-lifecycle.md#clock-ticks)
for interleaved intervals and sampler-only ticks.

## Event Time

The graph maintains `now_ns`, the nanosecond timestamp of the event currently
being processed. Read it via `ctx.now_ns()` inside callbacks (or
`MarketDataEngine::now_ns()` outside).

- **Event time, not wall clock:** in offline replay, `now_ns` comes from the
  recorded packet/clock timestamps. In live mode, it is set once per packet to
  the process's receive time (and never steps backward). It stays fixed from a
  packet's first update through its after-packet cleanup. See
  [Timestamps](timestamps.md).
- Candle replay sets `now_ns` to the exclusive end of each candle before
  calling `on_candle`.
- **Time subscribers run first:** whenever `now_ns` advances, `#[on(now)]`
  and `on_now_changed` run in graph order, then changes propagate downstream,
  all *before* the packet's updates are applied.

### Depend on elapsed time, never on callback count

How often `now_ns` advances depends on what is attached to the graph: offline
signal sampling may inject extra periodic `ClockSampler` ticks that do not
exist in simulation or live trading.

- **Wrong:** doing a fixed step of work per callback (e.g., multiplying by a
  constant decay factor in `on_now_changed` or counting callbacks). Adding a
  sampler changes the Signal's output.
- **Right:** store `last_ns` and compute from elapsed time
  `ctx.now_ns() - last_ns` (e.g., `exp(-elapsed / tau)`). Extra no-op time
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
