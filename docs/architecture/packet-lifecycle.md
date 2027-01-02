# Packet Lifecycle

- **A packet runs in three regions:** market updates (Feeds, then Signals),
  end of packet (pre-reset Signals such as `Accumulator` see the packet-final
  state), then after-packet cleanup (impulses reset). A packet completes
  before any clock event observes its state.
- **Actors and samplers act only once Signals settle.** They observe state
  after market-update propagation and again on the pre-reset end-of-packet
  state; nothing acts in after-packet cleanup.
- **Signals run in one fixed order:** dependencies first, unrelated Signals in
  Signal ID order. Only a dependency guarantees that one Signal sees
  another's new value.
- **Replay interleaves clocks by time:** clock events before `t`, then every
  packet at `t`, then clock events at `t`. Live, a clock event fires only once
  no packet is waiting, so it fires late while a backlog drains.
- **Every clock event runs the strategy's time-clock cycle** (PnL mark, feed
  checks); Actors reprice only if their valuation changed.

The canonical reference for callback order inside `VenueEventLoop`,
`MarketDataEngine`, `SignalGraph`, `StrategyEngine`, and signal sampling,
starting from normalized `MarketDataPacket`s. Components:
[System Overview](overview.md#components). The signal author's view:
[Signal Callbacks](../concepts/signal-callbacks.md#the-callback-model).
Terminology: [Glossary](../glossary.md) and
[Trading & Market-Making Primer](../trading-primer.md).

## Contents

- [Who Observes What](#who-observes-what)
- [Signal Order](#signal-order)
- [Event Loop Boundary](#event-loop-boundary)
- [Clock Ticks](#clock-ticks)
- [Packet Boundary](#packet-boundary)
- [Market Update Processing](#market-update-processing)
- [Strategy Consumer](#strategy-consumer)
- [Signal Sampling Consumer](#signal-sampling-consumer)
- [End-Of-Packet](#end-of-packet)
- [After-Packet](#after-packet)

## Who Observes What

```mermaid
flowchart LR
    Pkt[MarketDataPacket] --> MU["1. Market Updates: Feeds & Signals"]
    MU --> Obs1["Actors & market-update samplers"]
    Obs1 --> EOP["2. End of Packet: Pre-reset Signals"]
    EOP --> Obs2["EOP Actors & EOPSignalSamplers"]
    Obs2 --> AP["3. After Packet: Reset impulses"]
```

The lifecycle is split by who may observe which state:

- Market update callbacks update Feeds and signals from updates.
- Strategy actors and market-update samplers observe state after market-update
  signal propagation.
- End-of-packet callbacks let pre-reset signals update from packet-final
  impulse values.
- Strategy EOP actor callbacks and `EOPSignalSampler`s observe that pre-reset
  state.
- After-packet callbacks reset impulses and prepare signals for the next
  packet. Actors do not run and samplers write no rows here.

## Signal Order

Every phase below that says "in topological order" uses one order, fixed at
startup by `topological_order` in `crates/signals/src/lib.rs`.

- **Only Signals are ordered.** Each entry in the config's `signals` list is
  a node. Each input connects an output of another node to that Signal.
  Actors, samplers, and global position projectors read the graph after it
  settles and never feed back into it.
- **Dependencies come first.** A depth-first walk puts every Signal after
  everything it depends on, visiting a Signal's own dependencies in the order
  it declares them. A cycle or a missing dependency is a startup error.
- **Independent Signals run in Signal ID order.** The walk starts from each
  Signal in ID order. IDs have the form `Type:hash` (`Expression:2e96...`,
  `Midpoint:28a5...`), so unrelated Signals run alphabetically by type, then
  by hash.
- **Callbacks follow this order.** For one Signal, startup runs first,
  then `change`, then any separate callback for the current update. A method
  subscribed to both `change` and the update runs once in that pass.

What this means in practice:

- Two Signals subscribed to the same feed get its callback in ID order: a
  `BookField` before a `Midpoint`.
- Within one type, the order is stable but arbitrary. A parameter change
  changes the hash, which can move a Signal relative to its siblings.
- A Signal that must see another's new value in the same callback has to
  depend on it. Relying on sibling order is fragile.

## Event Loop Boundary

`VenueEventLoop` sits directly above the terminal consumers and is shared by
signal sampling, strategy simulation, and live trading. It owns clock
scheduling, not domain behavior.

- Replay: `VenueEventLoop::run_replay` over packets from `HistoricalReplayRun`.
- Live: `VenueEventLoop::process_live_packet` with one packet per call, and
  `process_live_clock` when a clock event is due on the wall clock and no
  packet is waiting.

Clock sources:

- Signal `TimeClock` intervals, parsed from signal configs.
- Optional caller timer clocks. Signal sampling uses timer-clock tokens for
  `ClockSampler`s.

Replay order around a packet at timestamp `t`:

1. All clock events strictly before `t`.
2. All packets at `t` (consecutive same-timestamp packets are grouped).
3. Clock events at exactly `t`.
4. Interleaved in time order with all of the above: the handler's deadlines
   (`EventLoopHandler::next_deadline_ns`), moments the strategy needs a cycle
   with no packet or clock event to run one, such as a paused strategy's
   PnL-mark resume or a simulated order event. A clock event at the same time
   goes first, since its cycle may already resume the strategy. Each deadline
   runs once.

Live differences:

- One packet per call, with no clocks emitted alongside it.
- Clocks fire on the wall clock, one `ClockTick` per call, only once no packet
  is waiting, so a clock event that comes due while packets queue fires after
  them.
- The live runtime runs its deadlines the same way, alongside the cycle a
  released feed hold is owed.

In both, a packet completes before any clock event observes its state.

### Clock Ticks

- Each distinct `TimeClock` interval is one clock on an absolute grid. Clock
  events (`ClockTick`) come on the union of the grids; clocks whose grids meet
  share one event.
- A `ClockTick` names the intervals that fire on it, and only `TimeClock`s
  with one of those intervals are called and pulse.

With a 200 ms and a 300 ms `TimeClock`:

| Clock event (s) | 0.2 | 0.3 | 0.4 | 0.6 | 0.8 | 0.9 | 1.0 | 1.2 |
|---|---|---|---|---|---|---|---|---|
| 200 ms `TimeClock` pulses | ✓ | | ✓ | ✓ | ✓ | | ✓ | ✓ |
| 300 ms `TimeClock` pulses | | ✓ | | ✓ | | ✓ | | ✓ |
| Strategy time-clock cycle (PnL mark, feed checks) | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ | ✓ |

- Every clock event runs the strategy's time-clock cycle, whichever clock
  fired: it marks PnL and checks feeds.
- Actors re-price only when their valuation changed on that clock event. A
  clock no valuation depends on costs that bookkeeping, not quotes or orders.
- A valuation that depends on `Now`, which advances on every clock event,
  re-prices on every clock event.
- Clock events before a simulation's start time only warm up signals and run
  no strategy cycle.

## Packet Boundary

Each packet has three regions:

1. **Market update processing**: `MarketDataEngine::on_packet` or
   `MarketDataEngine::on_update` applies updates to `Feed`s, then runs signal
   callbacks and signal dependency callbacks.
2. **End-of-packet observation**:
   `MarketDataEngine::on_before_end_of_packet` lets pre-reset signals such as
   `Accumulator` observe final packet state. Strategy actors and
   `EOPSignalSampler`s observe this state before impulse reset.
3. **After-packet cleanup**: `MarketDataEngine::on_after_packet` resets
   impulse-style signals and recomputes their dependents. Actors do not run
   here, and signal sampling writes no sampler rows here.

`TimeClock` events have no market-update region. The clock rises to `1.0`,
then region 2 runs as it does for a real packet. After consumers read the
pulse, the clock falls to `0.0`. The graph propagates that change normally
before region 3. For example, `PreviousPacket(TimeClock(...))` captures the
zero before it publishes. A candle close is different: the clock resets in
region 3 with the rest of the bar, so `PreviousPacket` captures the pulse.

## Market Update Processing

For each update, `MarketDataEngine`:

1. Looks up the startup-constructed `Feed` for the update's instrument. A
   packet for an undeclared feed is an error.
2. Advances `now_ns` and runs time subscribers, then delivers the raw update
   to matching market-data subscribers before changing the `Feed`.
3. Applies the update to the `Feed`:
   - scalar updates replace the current scalar value;
   - venue snapshots replace the book;
   - single-level book updates adjust one aggregate level;
   - multi-level book updates adjust all touched aggregate levels before any
     signal callback;
   - order-book updates add, change, or cancel order-granularity entries.
4. For trade updates on venues where public trades lead book updates, applies
   trade impact to the local book before the trade callback. If that changes
   the book, it emits a synthetic book cycle after the trade cycle so
   book-derived signals refresh. Synthetic book cycles are marked on
   `FeedBookUpdate`. See
   [Adjusting Books for Trades](../concepts/market-data.md#adjusting-books-for-trades).
5. Calls the book, multi-level book, trade or scalar handlers for that
   instrument. They see the updated `Feed`.

The graph starts a pass with the callbacks subscribed to the update.
Each published output schedules the `change` callbacks of its readers later
in that same pass. For example, a trade callback that reads twice the latest
trade size sees the current print, even when a separate Signal does the
multiplication. Each callback runs at most once per pass.

Each write that changes a value or its validity wakes readers in the same
pass. An impulse wakes them even if the value repeats. The graph reports
each written output once per pass, by ID.

Output: one or more `MarketDataEngineCycle`s, each carrying the update it
applied (`BookCycleUpdate`, `MultiLevelBookCycleUpdate`,
`TradeCycleUpdate`, or a scalar update: the instrument and payload, without the feed) and the
ordered `SignalNotification`s emitted while processing it. A multi-level book
message is one cycle even when it touches many price levels.

A cycle does not carry the feed because a later step of the same update, such
as a fill's trade after its book change, changes the feed in place. A caller
that needs the book as each cycle left it, as signal sampling does to detect
BBO (best bid and offer) changes, reads it as the cycle is made through
`MarketDataEngine::on_update_observing`. The strategy reads only the
notifications, so it gets no cycles at all.

## Strategy Consumer

The Strategy reads the packet's notifications through
`MarketDataEngine::on_packet_signal_notifications`. Live trading, live simulation
and single-case simulation can evaluate a `LinearCombination` and its
downstream `Expression` Signals once at the end of a multi-update packet
when all consumers need only the final valuation.
A stateful dependent or a PnL mark keeps its inputs eager.
Shadow live, shared replay and Signal sampling still process every update.

The graph runs deferred formulas once on the packet's final inputs. A
valuation that moves away and back does not wake an Actor. If the valuation
becomes invalid, the graph returns `None` when the Actor reads it.
End-of-packet callbacks and cleanup remain separate.

Most consumers read only a few Signals' notifications, so they install a
filter on the graph. Live trading and simulation keep only Actor valuations
and PnL marks, the signal runner keeps only its outputs, and Signal sampling
keeps only the Signals its samplers and lookaheads read. Every Signal is still
computed. A Signal missing from the notifications may have changed: read its
current value from the graph.

After the packet's main updates the Strategy takes these steps.

1. Snapshot signal values.
2. Mark strategy PnL with the configured PnL mark signal.
3. Sync actor resting-order views from `OrderManager`.
4. For Actor decisions, omit valuations that ended the batch where they
   started. Two invalid snapshots count as equal. Keep all notifications
   for PnL marks and cycle reporting.
5. Visit Actors in configured order. Call `on_signal_update` once if any
   input changed or the Actor's book woke it. An invalid fair value makes
   a Quoter cancel instead of submitting orders.
6. Gate returned `OrderIntent`s through strategy mode and risk constraints.
7. Apply accepted intents to `OrderManager`, producing venue-facing
   `OrderRequest`s and post-trade action records.

For `TimeClock` events, `StrategyEngine::on_time_clock` updates the signal
graph, evaluates actors from clock-driven signal changes, then runs the same
EOP actor path used after real packets. In strategy simulation, clock events
before `start_ns` warm up market-data and signal state without sending orders.

## Signal Sampling Consumer

`HistoricalSignalSamplingRun` receives packets and clock events from
`VenueEventLoop`. For each update in a packet it applies the update to the
Engine and immediately passes the returned cycles to
`SignalSamplingProcess::on_market_data_update`, which:

1. Records signal notifications so lookaheads (future target/label values
   recorded for offline research and ML training rows) and impulse samplers see
   dirty signals.
2. Advances matching instrument-scoped event-clock lookaheads
   (`TradeCountLookahead`, `BBOPriceChangeLookahead`,
   `BBOQuantityChangeLookahead`) and `VolumeLookahead`s. A BBO change is read
   from the Feed: each book cycle, including a synthetic one after a trade
   cleans the book, compares the best bid and offer with their values after
   the previous cycle. A multi-level book cycle is checked once, after the
   whole batch.
3. Delivers each cycle to `BookSampler` and `TradeSampler`.
   - Default samplers remember whether any cycle in the packet matched and
     write at end of packet (below).
   - `intra_packet` samplers sample immediately. For aggregate venues that
     publish multi-level book batches, `BookSampler(intra_packet = true)`
     emits at most once per batch, not once per touched level.
4. Delivers each cycle's signal notifications to `ImpulseSampler`.
5. If any market-update sampler fires inside the sampling window, snapshots
   the output signals and appends a row.

These market-update rows are written before pre-reset EOP callbacks, so they
miss changes from `on_before_end_of_packet`.

### Clock events in signal sampling

`ClockSampler`s are timer-clock tokens, so a clock row can be written with no
packet at that timestamp. When the clock event also fires one of the spec's
`TimeClock` intervals, it runs as a synthetic time-clock packet:

1. `MarketDataEngine::on_time_clock` sets the `TimeClock`s whose interval
   fires to `1.0` and propagates dependencies (see
   [Clock Ticks](#clock-ticks)).
2. `MarketDataEngine::on_before_end_of_packet` runs pre-reset signals, so
   `Accumulator(input_signal=TimeClock, snap_signal=TimeClock)` can count the
   clock event.
3. EOP samplers run and append a row if any fired. A `ClockSampler` and an
   EOP sampler firing at the same timestamp share one row, with both sampler
   columns set.
4. `on_after_packet` first resets the fired clocks to `0.0` and runs their
   readers' ordinary `change` handlers. It then cleans up the other impulses.
   Sampling uses both sets of notifications for lookaheads, then clears the
   packet's dirty set. Neither step writes another row.

A `ClockSampler` event that fires no `TimeClock` interval skips that shape:

- It calls `MarketDataEngine::set_now_ns`, which advances the event time
  (`now_ns`, the `Now` signal) and propagates to dependent signals, then
  appends its row, so the sample sees every signal's reaction.
- No EOP or after-packet phase runs, and those changes do not enter the packet
  dirty set that EOP samplers read.

What clock rows see:

- Rows on the clock timestamp see pre-cleanup clock state:
  `Expression(TimeClock)` reads `1.0`, and packet-tail signals updated by the
  clock event have already run.
- Rows between clock events see the post-cleanup `TimeClock` value, while
  rolling packet-tail state stays held.
- When a packet and a clock event share a timestamp, the packet runs first,
  including its EOP and after-packet phases.

## End-Of-Packet

The caller invokes `MarketDataEngine::on_before_end_of_packet` after a
packet's updates are processed, or, for a synthetic time-clock packet, after
`on_time_clock` and before sampling the clock row. Inside `SignalGraph`:

1. Visit `#[on(before_end_of_packet)]` handlers in graph order.
2. Settle each subscriber's inputs before calling it.
3. Propagate its output changes to readers before consumers sample the graph.

This lets signals see packet-final impulse values before cleanup.
`Accumulator` is the main example: it adds an impulse into a rolling total or
resets at the packet boundary.

Consumers:

- **Strategy**:
  `StrategyRuntime::collect_actor_intents_from_end_of_packet_updates`. Actors
  whose edge Signal changed in this phase receive `on_signal_update`, so
  they reprice at the new edge. Other Actors whose valuation changed receive
  `on_end_of_packet_signal_changed`, which the Quoter and Aggressor ignore.
  Returned intents go through the same
  gating and `OrderManager` path as market-update intents.
- **Signal sampling**:
  `SignalSamplingProcess::on_market_data_before_end_of_packet` records dirty
  signals and wakes `SignalLookahead`s; then
  `SignalSamplingProcess::on_end_of_packet` runs:
  - default `BookSampler`s and `TradeSampler`s write one packet-end row for
    packets with matching updates;
  - `EOPSignalSampler`s write rows that see packet-final impulse values and
    signals derived from them.

## After-Packet

After EOP consumers read the packet and any clock fall has propagated,
`on_after_packet` resets the other impulses and advances `PreviousPacket`.
The graph handles these cleanup changes together:

1. Walk signals in topological order.
2. Run the scheduled `#[on(after_packet)]` callbacks. A callback in an
   inactive event scope waits for that scope’s next packet, as does a clock reset.
3. Record value and validity changes.
4. Recompute dependents of changed cleanup signals. `#[on(change, cleanup)]`
   runs the same handler again. A separate `#[on(cleanup)]` can refresh
   outputs without resampling. `ignore_cleanup` skips these changes.

- After consumers have seen the packet's trades, `Trade` resets to
  `0.0`. `TradePacket` invalidates `min_price` and `max_price`
  and resets the other outputs to `0.0`.
- Strategy actors are not called.
- Signal sampling records after-packet notifications for lookahead
  bookkeeping, then clears its per-packet dirty set. It writes no rows.
