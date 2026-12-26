# Signal Callbacks

Think of `SignalGraph` as a **push-based reactive DAG** (like a spreadsheet or
incremental build graph) driven by a stream of discrete events. You do not need
a trading background to understand how it executes:

- **Why callbacks exist:** recomputing every node on every incoming event would
  be far too slow. Instead, each node subscribes to only the events or parent
  nodes it cares about, and the runtime pushes updates through the graph only
  when inputs change.
- **Every callback sweeps the graph in topological order:** at startup, the
  graph sorts all nodes into a flat array (`0..N`) where every dependency has a
  smaller index than its dependents. When an event fires, the graph visits only
  the nodes subscribed to that event **in ascending topological order**, then
  cascades changes to their dirty dependents **in ascending topological order**.
- **Diamonds never glitch:** because pending dependents are drained in
  topological order, a node with two dirty parents runs **once**, after both
  parents have finished updating.
- **Changes wake readers:** `#[signal]` handlers write outputs. The graph
  tracks value and validity changes for each output. Direct `Signal`
  implementations return those flags themselves.
- **Every network message ("packet") is a small batch:** it applies one or more
  updates, runs a pre-read finalization hook (`on_before_end_of_packet`), lets
  external consumers read the settled graph, and finishes with a post-read
  cleanup hook (`on_after_packet`).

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

### Runtime: the two-stage topological wave

For each feed update, timer tick or timestamp change:

1. Visit direct subscribers in graph order. A handler reads the current
   outputs through its input ports or `&SignalContext`. If several outputs share a
   calculation, its first node runs the handler once. Each changed output
   immediately notifies consumers and queues its own dependents.
2. Visit pending dependents in graph order. A `change` handler runs once
   whether inputs changed value, validity or both. Each change can queue
   more dependents.

[Packet-tail callbacks](#packet-tail-callbacks) follow the same order but
settle inputs before each packet-final calculation and handle resets separately.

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

1. **Stage 1 (subscribed nodes, in ascending index order `[0, 1]`):**
   - Visit **`A` (0)**: `A` updates and returns `value_dirty = true`. The graph
     refreshes `A`'s snapshot and marks `A`'s dependents (`B` = 1, `C` = 2)
     pending.
   - Visit **`B` (1)**: `B` runs *after* `A`, so `ctx` already holds `A`'s new
     value. Suppose `B` updates and returns `value_dirty = true`. The graph
     refreshes `B`'s snapshot and marks `D` (3) pending.
2. **Stage 2 (pending dependents, popped in ascending index order):**
   - Pop **`B` (1)** *(if still pending from `A`)*: `B` gets `on_signal_update`
     for `A`'s change. If `B` changes again, `D` (3) is already in the pending
     set (no duplicate entry).
   - Pop **`C` (2)**: `C` reads `A`'s new value, updates, refreshes its
     snapshot, and marks `D` (3) pending (still just one entry).
   - Pop **`D` (3)**: `D` runs **once**, after both `B` and `C` have settled,
     reading the fresh snapshots of both parents.

No node is ever visited before an upstream parent that changed in the same
wave, and diamond merges never trigger duplicate downstream recomputations.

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
| Raw, venue-specific update payload *before* local `Feed` state updates | `#[on(market_data(instrument, TRADES))]` or `market_data_update_subscriptions()` + `market_data_update_filter()` | Handler taking `&MarketDataUpdate` or `on_market_data_update` | `AggressorTradeImpulse` |
| Normalized book state *after* local `Feed` updates | `#[on(book(instrument))]` or `book_update_subscriptions()` | Handler taking `&FeedBookUpdate` or `on_book_update`; direct implementations can override `on_multi_level_book_update` | `BookDiff`, `Midpoint`, `BookField` |
| Normalized trade prints | `#[on(trade(instrument))]` or `trade_update_subscriptions()` | Handler taking `&FeedTradeUpdate` or `on_trade_update` | `TradeAttrImpulse`, trade counters |
| Completed candles during [historical candle replay](../core-workflow/candle-replay.md) | `candle_instrument()` | `on_candle` | [`CandleField`](../signals/candle-field.md) |
| Outputs of other Signals | `#[input]` or `dependencies()` and `resolve_dependencies()` | `#[on(change, cleanup)]` or `#[on(change, ignore_cleanup)]`; direct implementations use `on_signal_update` and `on_signal_valid_update` | `Expression`, `LinearCombination`, `Hold`, `EMA` |
| A packet-final value | `#[on(before_end_of_packet)]` or `before_end_of_packet_subscribed()` | Packet-final handler or `on_before_end_of_packet` | `Accumulator` |
| Resetting a one-shot impulse *after* consumers read the packet | `#[on(after_packet(updated))]` or `after_packet_subscribed()` (optionally `after_packet_only_when_updated()`) | Reset handler or `on_after_packet` | `TradeAttrImpulse`, `TradePacketAccumulatorImpulse`, `AggressorTradeImpulse` |
| Reflecting post-read cleanup resets | Input dependencies | `#[on(cleanup)]` or `on_after_packet_signal_changed` | `Expression`, `Cond`, `LinearCombination` |
| Synthetic periodic timer ticks | `time_clock_interval_ns()` | `on_time_clock` and `on_time_clock_cleanup` | `TimeClock` |
| Event timestamp whenever it advances | `#[on(now)]` or `now_subscribed()` | Use `#[input] now: Now` and read `self.now.ns()`, or `ctx.now_ns()` in `on_now_changed` | `ImpliedApy`, `Now` |
| This strategy's own resting orders (live mode only) | `own_resting_order_subscriptions()` | `on_own_resting_orders_update`, reading `ctx.own_resting_orders(instrument)` | `Microprice`, `Midpoint`, and `BookField` with `exclude_own_orders` |

## Market-Data Callbacks

In `monte`, external data arrives in packets. Each packet carries one or more
individual updates (such as a price-level change or a trade print). For each
update in a packet, the engine runs up to two callback waves:

1. **Raw update wave (`on_market_data_update`) — *before* `Feed` mutates.**
   Signals that subscribed to raw updates and match the
   payload's bit in `MarketDataUpdateFilter` (`SNAPSHOT`, `LEVEL`, `ORDER`,
   `TRADE_ORDER`, `PUBLIC_TRADE`, `ACCOUNT_TRADE`, `ORDER_LIFECYCLE`, `TRADES`,
   `ALL`) are visited in topological order, followed by downstream dependency
   propagation. Use this only when you need venue-specific metadata that
   normalized `Feed` updates drop (such as taker order IDs or transaction
   hashes).
2. **`MarketDataEngine` applies the update to the instrument's `Feed`**
   (updating its in-memory order book).
3. **Normalized update wave — *after* `Feed` mutates.**
   Subscribed Signals are visited in topological order with the matching
   callback, followed by downstream dependency propagation:
   - `on_book_update`: single-level or order-level book changes.
   - `on_multi_level_book_update`: full snapshots and multi-level batches
     (defaults to calling `on_book_update` with an aggregate event).
   - `on_trade_update`: normalized trade prints.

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
declare each input with `#[input]`. The graph resolves the inputs at startup.
It calls `change` once per propagation pass for either kind of change.
`EMA` and `BollingerBand` sample once even if both flags are set. During
cleanup, `EMA` ignores resets and `BollingerBand` refreshes its outputs
without taking another sample.

Direct `Signal` implementations declare `dependencies()` and resolve each
`Dependency` in `resolve_dependencies()`. In one visit the graph calls
`on_signal_update` for a value change, then `on_signal_valid_update` for a
validity change. `WeightedEMA` uses `PropagationGate` to avoid sampling twice.

## Packet-Tail Callbacks

Because a single packet can contain multiple updates (and multiple callback
waves), `SignalGraph` provides two batch-level hooks at the end of every
packet. Both walk their subscribed nodes in topological order:

| Phase | When it runs | Purpose | How dependents are notified |
| --- | --- | --- | --- |
| `before_end_of_packet` | Before consumers read the graph | Compute packet totals, as `Accumulator` does | Normal dependency handlers run through each subscriber's index before its callback so it sees settled inputs. |
| `after_packet` | After consumers read the graph | Reset impulses | `cleanup` or `on_after_packet_signal_changed` runs instead of normal dependency handlers. |

- `after_packet(updated)` runs after a write, including equal values and
  unused outputs. Direct implementations can opt into cleanup after a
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

Between packets, `VenueEventLoop` can inject synthetic timer events (driving
`TimeClock` Signals, periodic sampling grids, and time-based decay). A timer
event has no venue payload, but it sweeps the graph in the same topological
order and packet-tail shape:

1. `on_time_clock` visits `TimeClock` nodes matching the fired interval(s) in
   topological order, followed by normal dependency propagation.
2. `on_before_end_of_packet` runs so batch-final Signals can react.
3. External consumers (samplers and strategy Actors) observe the settled values.
4. `on_time_clock_cleanup` resets the fired `TimeClock` nodes; their dependents
   run through normal `on_signal_update` / `on_signal_valid_update`.
5. `on_after_packet` runs as for any packet, propagating resets through
   `on_after_packet_signal_changed`.

- `TimeClock` emits `1.0` on each tick of its interval and resets to `0.0` in
  `on_time_clock_cleanup`. Depend on a `TimeClock` when a Signal should update
  on a fixed time grid (for example, `EMA`'s `clock` input).
- Multiple intervals interleave as described in
  [Clock Ticks](../architecture/packet-lifecycle.md#clock-ticks).
- [Candle replay](../core-workflow/candle-replay.md) resets `TimeClock` and
  advances `PreviousPacket` together after sampling. If a custom Signal needs
  to observe the reset, implement `on_after_packet_signal_changed`. The reset
  does not trigger `on_signal_update` or `on_signal_valid_update`.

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

External consumers—strategy **Actors** (which place/cancel orders) and
**`signal_sampling`** (which writes CSV rows)—sit strictly at the end of the
graph. They read settled Signal values and never feed back into `SignalGraph`.

```mermaid
flowchart TD
    Packet["Incoming Packet (batch of updates)"] --> Now["on_now_changed<br/>(if timestamp advanced)"]
    Now --> Raw["on_market_data_update<br/>(subscribed nodes -> dependents, in topo order)"]
    Raw --> Feed["Feed mutates local state"]
    Feed --> Norm["on_book_update / on_trade_update<br/>(subscribed nodes -> dependents, in topo order)"]
    Norm -->|"more updates in packet"| Raw
    Norm -->|"last update in packet"| EOP["on_before_end_of_packet<br/>(topo order + dependency flush)"]
    EOP --> Consumers["External consumers read settled graph<br/>(Actors & signal_sampling)"]
    Consumers --> After["on_after_packet<br/>(topo order -> on_after_packet_signal_changed)"]
    After --> Next["Next Packet"]
```
