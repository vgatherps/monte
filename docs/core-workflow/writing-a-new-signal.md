# Writing A New Signal

This guide walks through implementing a custom Rust Signal in this repository,
exposing it to Python, registering it for validation/deserialization, and
pinning its behavior with a signal sampling test.

> To add private Signals in your own **extension repo** without pushing them
> back into this repository, see [Extension Repo](extension-repo.md) and
> [`examples/extension-repo/`](../../examples/extension-repo/).

### Files you'll touch

| Step | Where |
| --- | --- |
| 1. Use `#[signal]` | `crates/signals/src/` |
| 2. Register in `SignalRegistry` | `crates/signals/src/lib.rs` |
| 3. Generate the Python class | `src/monte/signals/` |
| 4. Document parameters & behavior | `docs/signals/<name>.md`, [Signal Library](../signals/README.md), and `apps/docs/.vitepress/config.mts` |
| 5. Add Rust and Python unit tests + 200-row signal sampling test | `crates/signals/`, `tests/test_*signal_sampling*.py` |

Read [Signals](../concepts/signals.md) first. Callback rules:
[Signal Callbacks](../concepts/signal-callbacks.md). Samplers and specs:
[Signal Sampling](signal-sampling.md).

## Contents

- [Setup](#setup)
- [When To Write One](#when-to-write-one)
- [Measuring Efficiency](#measuring-efficiency)
- [Rust Shape](#rust-shape)
- [Sharing Computation Across Outputs](#sharing-computation-across-outputs)
- [Dependencies](#dependencies)
- [Python Wrapper](#python-wrapper)
- [Common Mistakes](#common-mistakes)
- [Documenting the Signal](#documenting-the-signal)
- [Checklist](#checklist)
- [Testing](#testing)

## Setup

Implementation tests run locally against checked-in data under
`tests/fixtures/market_data/`. To evaluate predictive power, tune parameters,
or select features, follow [Signal Research Best Practices](signal-research-best-practices.md).
Use real recorded data and `MONTE_CARGO_PROFILE=release` for research. Leave
that variable unset for tests.

- Rust 1.95 or newer (`rust-version` in `Cargo.toml`).
- Python 3.10 or newer (CI uses 3.12). The test suite needs only the standard
  library.

```sh
cargo test -p monte-signals          # Rust unit tests while iterating
PYTHONPATH=src python3 -m unittest discover -s tests -p 'test_*signal_sampling*.py'
```

Before a PR, run both full suites; see [Testing](testing.md#suites).

## When To Write One

The Signal infrastructure supports both composing existing building blocks and
writing new Signals in Rust. As a rule of thumb:

1. Compose existing Signals (`Expression`, `LinearCombination`, `Hold`,
   `Accumulator`, and the rest of the [Signal Library](../signals/README.md)) when
   the formula fits naturally.
2. Write a small stateless Rust Signal when an operation is reusable or clearer
   as a named component.
3. Write a stateful Rust Signal when the behavior needs custom packet, book,
   trade, or end-of-packet state or callback timing.

Declare every dependency and say when each output is valid. The same
settings give the same ID.

## Measuring Efficiency

For every new or changed Signal implementation, measure how much work it
adds or saves on a representative signal sampling replay. Choose a fixture
that exercises the relevant callbacks and runs past any warm-up.

1. **Before coding**, measure the existing implementation. For a new Signal,
   replay the same inputs with its dependencies in place and the new Signal
   omitted. Keep the sampler independent of the new Signal so both runs
   sample the same events.
2. **After implementation**, repeat on the same data, time window, sampler,
   and build settings. Follow the
   [offline measurement steps](../checklists/performance-optimization.md)
   with three separate release runs for each version, as described in
   [Profiling](profiling.md).

   - Count instructions with Callgrind without `--features profiling` and
     use `callgrind_annotate` to identify expensive functions.
   - Measure wall time outside Callgrind without `--features profiling`
     so the timing excludes the cost of collecting counters.
   - Collect the profile breakdown in a separate run with
     `--features profiling` and the built-in counters enabled.

3. **Report in the PR** the fixture, baseline, commands, and before-and-after
   replay totals for Callgrind instructions and wall time. Include the
   profile breakdown and the Signal's update count for each version.
   Count one update per callback invocation on that Signal, including early
   returns. A new Signal has zero updates in the baseline.

   Sum the callback counts for that Signal in the `signals` profile. If a
handler isn't covered, add a temporary counter at entry for the profiling
run. For example, count each call to a `#[on(now)]` handler.

4. **Report the change in instructions per Signal update and nanoseconds
   per Signal update.** Subtract the baseline replay totals from the new
   totals, then divide each difference by the new Signal update count.
   For example, 2 million extra instructions and 3 ms of extra wall time
   over 10,000 updates add 200 instructions and 300 ns per update.
   If the new count is zero, use a fixture that exercises the Signal or
   explain why the change eliminates all callbacks and report the totals
   alone.

   These estimates include changes in dispatch, downstream work, and output.
   Explain the main costs, any change in callback frequency, and whether
   callbacks repeat work unnecessarily.

## Rust Shape

Keep state in a plain struct. Derive `Io` on a second struct for the inputs
and outputs a handler can use during one call. Input names are config keys.
Register the state type with `registry.register_signal::<Double>();`.

```rust
use monte_signals::prelude::*;

#[derive(Default)]
struct Double;

#[derive(Io)]
struct DoubleIo<'a> {
    input: Input<'a, f64>,
    doubled: Output<'a, f64>,
}

#[signal(name = "Double")]
impl Double {
    #[on(change, cleanup)]
    fn calculate(&mut self, io: DoubleIo<'_>) {
        io.doubled.write_or_invalidate(io.input.get().map(|x| 2.0 * x));
    }
}
```

Choose handlers by what should trigger the calculation. Put several kinds on
one method when they call for the same work, as in `Double`.

| `#[on(...)]` | When it runs | Example |
| --- | --- | --- |
| `startup` | Once when the graph starts | `Trade` starts at zero |
| `change` | Once per propagation pass when an input changes value or validity | [Expression](../../crates/signals/src/signals/expression.rs) |
| `cleanup` | An input changes during packet cleanup | [BollingerBands](../../crates/signals/src/signals/bollinger_band.rs) recomputes without sampling again |
| `change, ignore_cleanup` | Ignore input resets during cleanup | [VolumeClockedEMA](../../crates/signals/src/signals/volume_clocked_ema.rs) |
| `book(instrument)` | After the feed applies a book update; takes `&FeedBookUpdate<'_>` | Read the best bid and ask |
| `multi_book(instrument)` | Takes `&FeedMultiLevelBookUpdate<'_>` on batches and snapshots. Alone it ignores single levels; without it `book` gets a summary. | Use the same field as `book`. |
| `own_orders(instrument, [bids, asks])` | This strategy's resting orders change; takes `&OwnOrdersUpdate` | [Microprice](../../crates/signals/src/signals/microprice.rs) |
| `scalar(instrument)` | A keyed value or invalidation; takes `&FeedScalarUpdate<'_>` | [ExternalScalar](../../crates/signals/src/signals/external_scalar.rs) |
| `candle(instrument)` | At candle close in historical replay; takes `&Candle` | [Candle](../../crates/signals/src/signals/candle_field.rs) |
| `clock(interval_ns)` | Each tick of this positive `u64` nanosecond interval | [TimeClock](../../crates/signals/src/signals/time_clock.rs) |
| `clock_reset` | Once after consumers read a `clock` tick, before other pulses reset. Readers see a normal change except at candle close. | [TimeClock](../../crates/signals/src/signals/time_clock.rs) |
| `trade(instrument)` | A normalized trade; takes `&FeedTradeUpdate<'_>` | [Trade](../../crates/signals/src/signals/trade_attr_impulse.rs) |
| `market_data(instrument, MarketDataUpdateFilter::TRADES)` | Before the feed applies a matching raw update; takes `&MarketDataUpdate` | [AggressorTrade](../../crates/signals/src/signals/aggressor_trade_impulse.rs) |
| `now` | The timestamp advances, before feed updates | [ImpliedApy](../../crates/signals/src/signals/implied_apy.rs) |
| `before_end_of_packet` | Once per packet, with settled inputs, before consumers read | [Accumulator](../../crates/signals/src/signals/accumulator.rs) |
| `before_end_of_packet(self.sample_at_packet_end)` | Subscribe only if the condition is true when the graph starts | [RunningStats](../../crates/signals/src/signals/aggregate.rs) |
| `after_packet` | After consumers read, if the signal scheduled it | [Trade](../../crates/signals/src/signals/trade_attr_impulse.rs) |

The event loop schedules the intervals declared by the graph. Use
`after_packet` to reset a pulse after readers see it. Candle replay accepts
only clocks at the candle interval and candles for the file's instrument.
Tick replay and live trading reject candle subscriptions.

A signal that does nothing while its clock is off takes the clock as an
ordinary input and names it as the gate:

```rust
#[on(change, ignore_cleanup, gate = clock)]
fn sample(&mut self, io: EmaIo<'_>) { ... }
```

The graph then skips the call until the clock is valid and nonzero. This matters
when many averages share one slow clock: every book change between ticks would
otherwise call each of them for nothing. The gate is a number input of the
signal, required or optional. An optional clock that is not set means no gate.
Only `startup`, `cleanup` and `ignore_cleanup` can sit beside a gated `change`,
and the gate applies to them too. A gated signal cannot be `pure` or handle
`cleanup` in a separate method.

Leave the gate out if the signal reacts to anything while the clock is off.
`BollingerBands` republishes when `num_std` changes between ticks, and
`RunningStats` must see its `sample_signal` turn off to know when it next turns
on.

Pair `change` with `cleanup` or `ignore_cleanup`. A separate
`change` method runs before `before_end_of_packet`. A method subscribed to
both, like [PreviousPacket](../../crates/signals/src/signals/previous_packet.rs),
runs once even if an input changes during the packet-final pass.
If `change` has its own method, put `startup` and ordinary events such as
`now` on separate methods. Startup runs before `change` and events run after it.

For `#[on(after_packet)]`, add `after: AfterPacket<'a>` and call
`io.after.schedule()` when there is something to publish or clear, even if
a buffered trade did not change an output. For `#[on(clock_reset)]`, add
`reset: ClockReset<'a>` and call `io.reset.schedule()` on the tick.
Several requests still run the callback only once.

If you read past the best bid and ask, declare the depth on `book` or `multi_book`
once, e.g. `#[on(book(instrument, BookReach::levels(5)))]`. The Engine rejects a
feed whose [`max_book_depth_bps`](../concepts/strategies/config.md#max_book_depth_bps)
keeps too little. Without `BookReach`, it assumes you read only the best level.
Dropping deeper levels can then silently change the Signal's value.

Handlers can omit `io` if unused. Feed handlers take the update last.
Use `InstrumentId` for one instrument or `Option<InstrumentId>` to skip `None`.
`market_data` takes any `MarketDataUpdateFilter` expression, such as
`MarketDataUpdateFilter::TRADES.union(MarketDataUpdateFilter::LEVEL)`.
`write(x)` makes the output valid. `invalidate()` marks it invalid.
Both `get()` and `SignalGraph::signal` return `None` for an invalid output.
Both `write` and `write_noeq` invalidate non-finite
numbers. `write_or_invalidate` and `write_or_invalidate_noeq` take an `Option`
and invalidate on `None`. For borrowed text, `write_str` and `write_str_noeq`
reuse the output string’s buffer.

A write consumes the output. Decide what to publish before calling `write`,
`write_noeq` or `invalidate`. Readers run if the value or validity changed, or
if `write_noeq` published a valid value again.

## Sharing Computation Across Outputs

Give each output its own `Output` field. For example,
[`BollingerBands`](../../crates/signals/src/signals/bollinger_band.rs) updates
one mean and variance for `middle`, `upper`, `lower`, and `percent_b`. The
config contains one node. In Python, `bands.upper` and `bands.lower` read
two outputs of that node. Use a single output directly.

The handler runs once per update. Each output keeps its own value and
validity flag and wakes its own readers. Put expensive optional work in a
separate node.

## Dependencies

Use a Signal parameter when a value can change during replay or live trading.
For example, `EMA.length` accepts a Signal so callers can supply either a
dynamic length or a fixed `20`. Use static configuration for choices
fixed when the graph is built, such as `BookLevelPrice.level`. Validate static
choices at construction and define what happens when a dynamic input becomes
invalid or falls outside its allowed range.

`Input<'a, f64>` reads a number. `Input<'a, i128>` keeps integers exact.
`Input<'a, String>` borrows text. A generic calculation can capture an
`Input<'a, T>` with `cloned()` and publish it on an `Output<'a, T>`.
Register each concrete type, for example `register_signal::<Hold<i128>>()`.
Python picks the version from the input: `Hold(Now(), trigger)` uses
`HoldInteger`. Rust ports must match exactly. To read an integer as `f64`,
connect it to `ToNumber` first. Python inserts that conversion for number
inputs and shares it across readers of the same integer.
Use `is_valid()` to check validity or `get()` to read the value, which is
`None` for an invalid input. `active()` means a number is valid and nonzero.
`written()` is true if this round of callbacks wrote the input, even if
it became invalid. `written_valid()` returns the value only for a valid
write in this round. A trade earlier in the packet no longer counts at
packet end. Startup and reset writes count too, so check the value before
counting a pulse. `Inputs<'a, T>` has `get(index)` and `iter()` but neither
write check. Give each input you need to track its own field.

For `f64`, `read_raw()` on `Input` and `iter_raw()` on `Inputs` skip the
validity check and return NaN for invalid inputs. Use them when NaN should
propagate through arithmetic, never to test a clock: NaN is not equal to zero.

Outputs start invalid. To start and reset at zero, use one handler:
`#[on(startup, after_packet)] fn reset(&mut self, io: MyIo<'_>) { io.out.write(0.0); }`.

Use `reset: Option<Input<'a, f64>>` for an optional input. Missing or null
means `io.reset` is `None`. A connected input can still be invalid.
To read event time, declare `now: Now<'a>` and call `io.now.ns()`.
Add `#[on(now)]` only if a new timestamp should trigger a calculation.

Use `pricing: BookPricing<'a>` to share the current feed's depth calculations
between handlers. Call `io.pricing.price_for_size`, `price_for_notional`
or `price_for_resting_quantity` with `event.feed` and the
side to read. See [PriceForSize](../../crates/signals/src/signals/price_for_size.rs).

Use `orders: OwnOrders<'a>` to read this strategy's resting orders with
`io.orders.get(instrument)`. The two depths in `own_orders` tell the graph
how many bid and ask levels to keep after removing those orders. Read them
with `io.orders.level(instrument, side, index)`, best first. An index outside
the declared depth returns `None`. A depth expression of `None` skips the
subscription. Use `[0, 0]` to subscribe without retaining book levels. The
handler gets `event.instrument` and, when available, `event.feed` for a fresh
walk of the book. Each instrument in `own_orders` also needs a `book` handler.
When a packet changes the book too, that handler sees the new orders instead
of a separate order change. `multi_book` alone misses single-level updates.

### Static settings

Declare each setting once in Rust. Derive `Params` on the state itself if
it needs no other fields. The first paragraph on the `impl` becomes the
Python class description. Defaults are Rust values of the field type, including enum variants.
Python leaves settings and optional inputs equal to their defaults out of the
saved graph. Passing a default explicitly gives the same ID as omitting it.

```rust
#[derive(Params)]
struct Scale {
    #[param(default = 1.0, min = 0)]
    factor: f64,
}

/// Multiply an input by a fixed factor.
#[signal(name = "Scale", params = Self)]
impl Scale {
    #[on(change, cleanup)]
    fn calculate(&mut self, io: DoubleIo<'_>) {
        io.doubled.write_or_invalidate(io.input.get().map(|x| self.factor * x));
    }
}
```

For separate state, use `#[init] fn init(params: MyParams) -> Result<Self, BuildError>`.
Add `setup: &Setup` as a second argument to count connected inputs with
`setup.count("signals")` or report an error with `setup.invalid(field, message)`.
Without settings or an initializer the state uses `Default`.

Use `bool`, `String`, `InstrumentId`, `usize`, `u64`, `f64`, `Vec<f64>`, or an enum
with `#[derive(Choice)]`. `Option<T>` accepts null. Use `min` for an inclusive
lower bound, `gt` for a strict lower bound and `lt` for a strict upper bound. Defaults must meet the same limits. The graph
rejects unknown settings, including misspelled input names.

### Passing a Rust value

Two `#[signal]` Signals can share a value without copying it:

```rust
use monte_signals::prelude::*;

#[derive(Default, PartialEq)]
struct Touch { bid: f64, ask: f64 }
impl Value for Touch { const NAME: &'static str = "Touch"; }

#[derive(Io)]
struct QuoteIo<'a> { touch: Output<'a, Touch> }

fn publish(io: QuoteIo<'_>, bid: f64, ask: f64) {
    io.touch.write(Touch { bid, ask });
}

#[derive(Io)]
struct SpreadIo<'a> { touch: Input<'a, Touch>, spread: Output<'a, f64> }

fn calculate(io: SpreadIo<'_>) {
    io.spread.write_or_invalidate(io.touch.get().map(|t| t.ask - t.bid));
}
```

`get()` returns `Option<&T>` for the duration of the call. The type must be
`'static`. Choose a stable `NAME` for diagnostics and the generated Python type.
`write` skips a value equal to the current one, using `PartialEq`.
`write_noeq` skips the comparison. Both methods invalidate the
output if `Value::validate` returns false. The graph checks types at build
time. Only `Input<'a, T>` and `Inputs<'a, T>` of the same type can read the
value. To sample a field or show it in the runner, publish that
field as a separate `f64`, `i128` or `String` output.
The output holds `Touch::default()` from the start and reads as invalid until
the signal writes it. To start from something else, set it in a `startup` handler:
`*io.touch.untriggered_mut() = ...`.

`io.touch.untriggered_mut()` also edits the stored value in place, so its buffers
are reused. Call `io.touch.trigger()` after the edit to wake the readers. If
`Value::validate` returns false, `trigger` invalidates the output instead and
keeps its buffers.

## Python Wrapper
After registering your signal, generate its Python class from the registry.
The class exposes a typed property for each named output. In Python,
`Number`, `Integer`, and `Text` are distinct Signal types. A `NumberInput`
accepts a `Number`, an `Integer`, or a Python `int` or `float`. For example,
`Now()` returns an `Integer`, while `Now() - Hold(Now(), trigger)` returns a
`Number`. The subtraction converts both timestamps with `ToNumber`.
An `Integer` or `Text` input requires a Signal of that exact type.

```bash
cargo run -q -p monte-signal-sampling --bin signal_sampling -- --describe-signals | \
  PYTHONPATH=src python3 -m monte.signals._codegen > target/generated.py &&
  mv target/generated.py src/monte/signals/generated.py
```

`monte.signals` exports generated classes automatically. Extensions run
their own binary and pass `--module <name>` to the generator. The module
imports built-ins and registers only the extension's classes.

## Common Mistakes

- An input reads a Signal. Subscribe to the feed for book and trade updates.
- Invalidate the output on a missing input unless holding the old value is intentional.
- Reset packet totals after consumers read them, not before.
- Use `libm` for functions such as `exp` and `log` so that Linux and macOS agree.

## Documenting the Signal

Write `docs/signals/<kebab-case-name>.md` so a researcher can choose the
Signal, reproduce its output and validity from a sequence of events, and use
it in Python without reading Rust. Match the depth to the calculation.
See [Now](../signals/now.md) for a simple source and
[BollingerBands](../signals/bollinger-band.md) for multiple outputs.

- **Overview.** Explain what the Signal measures, when to use it, and how to
  interpret the result. List dependencies, feed subscriptions, and whether
  the output is an impulse. Explain why each dependency, feed subscription,
  and packet callback is needed, which events trigger computation, and
  which can skip it. Explain when consumers see an impulse, why it resets in
  `#[on(after_packet)]`, and whether readers recompute or keep their state.
- **Calculation.** Give the formula or precise algorithm for each output.
  Define variables, units, sign conventions, range, and any rounding or
  clamping that affects the result. For a direct field lookup, name the
  field and explain any conversion.
- **Parameters.** Use a table with the Python name, type, default or required
  status, and constraints. Include units and allowed values. Distinguish
  rejected configurations from values handled at runtime. If there are no
  parameters, say so.
- **Behavior and validity.** State the initial value and validity, warm-up,
  exact update trigger and timing, and what consumers see between updates.
  Explain invalidation, recovery, retained or discarded history, and resets.
  Cover relevant edge cases such as missing depth or a zero denominator.
- **Worked example.** For nontrivial calculations, walk through numbers a
  reader can check by hand. For example, an [EMA](../signals/ema.md) with
  length 3 starts invalid. A first clocked input of 100 seeds it at 100.
  An input of 104 between ticks leaves it at 100. If still 104 at the next
  tick, the output becomes `0.5 × 104 + 0.5 × 100 = 102`.
- **Python usage.** Include a runnable example with imports and realistic
  arguments. If a `FitSignal` wrapper exists, link to it and explain how its
  fitting parameters map to the Signal.
- **Related Signals.** Link to close alternatives and explain when to choose
  each, where applicable.

Add a row to the [Signal Library](../signals/README.md) and a link in the
appropriate sidebar group in `apps/docs/.vitepress/config.mts`. Run the
Python example with `PYTHONPATH=src`, build with
`npm --prefix apps/docs run build`, and verify that both links reach the page.

## Checklist

Before coding, justify the dependencies, subscriptions, and reset timing
using your example event sequence. [Measure the baseline](#measuring-efficiency).

1. Add the implementation under `crates/signals/src/signals/<name>.rs`, and
   declare it in `crates/signals/src/signals/mod.rs`:
   `mod <name>;` and `pub(crate) use <name>::MySignal;`.
2. Register the type name in `SignalRegistry::with_builtins()`
   (`crates/signals/src/lib.rs`).
3. Declare the inputs, handlers and output validity rules.
4. Regenerate the [Python classes](#python-wrapper) and check the inputs and outputs.
5. [Document the Signal](#documenting-the-signal), link it from the library
   and sidebar, and verify the example and docs build.
6. Add tests (below).

## Testing

- Calculate expected values and validity independently of the implementation.
  Turn the worked example into assertions and include a boundary or recovery
  case. A fixture records what the code produced, even when the code is wrong.
- Test the Python wrapper through its public import. Round-trip the graph
  through `deserialize_signal_closure`
  and check nested dependencies and inferred instruments. Test invalid
  parameters at the layer responsible for rejecting them.
- Rust unit tests for value updates, validity-only changes, and callback
  timing: market-update callbacks, end-of-packet behavior, and after-packet
  cleanup, for whichever phases the Signal uses. Put them in a
  `#[cfg(test)] mod tests` at the bottom of your file, built with
  `crate::test_support::{signal_config, apply_book}` as in `ema.rs`.
- A signal sampling test, `tests/test_<name>_signal_sampling.py`. Start from
  `tests/test_now_signal_sampling.py`:
  - run with `env={"MARKET_DATA_ROOT": FIXTURES / "market_data"}` over a
    window already checked in there.
  - compare the output with `assert_matches_fixture` from
    `tests/signal_sampling_fixture.py`. Normal runs only compare. Set
    `REGENERATE_SIGNAL_FIXTURES=1` on the targeted test command to create or
    intentionally update a fixture. See [Testing](testing.md#regenerating).
  - at least 200 rows, sampled at interesting points in time; assert
    `len(rows) >= 200`.
  - `TradeSampler(instrument, intra_packet=True)` to inspect individual
    trades, or `EOPSignalSampler` for packet-final behavior. An `Expression`
    such as `signal > X` can sample only meaningful changes.
  - market context columns: `BookLevelPrice(instrument, "bid")` and
    `BookLevelQuantity(instrument, "bid")`, and the same for the ask. For
    trades use `Trade(instrument).signed_quantity` and
    `Trade(instrument).price`.
- Inspect new fixtures directly and review `git diff tests/fixtures` for
  existing ones. Account for every changed row, column, timestamp, and value.
  Resolve unexplained changes and rerun without regeneration.
- Before changing an existing Signal or venue parser, check its signal
  sampling coverage. If it is missing, add it and commit it before the
  behavior change.

See [Signal Sampling](signal-sampling.md) for samplers and specs.
