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
| 1. Use `#[signal]` or implement `Signal` | `crates/signals/src/` |
| 2. Register in `SignalRegistry` & `ValidationRegistry` | `crates/signals/src/lib.rs` & `crates/config/src/validation.rs` |
| 3. Add the Python wrapper (deterministic ID) | `src/monte/signals/` |
| 4. Document parameters & behavior | `docs/signals/<name>.md`, [Signal Library](../signals/README.md), and `apps/docs/.vitepress/config.mts` |
| 5. Add Rust and Python unit tests + 200-row signal sampling test | `crates/signals/`, `tests/test_*signal_sampling*.py` |

Read [Signals](../concepts/signals.md) first. Callback rules:
[Signal Callbacks](../concepts/signal-callbacks.md). Samplers and specs:
[Signal Sampling](signal-sampling.md).

## Contents

- [Setup](#setup)
- [When To Write One](#when-to-write-one)
- [Rust Shape](#rust-shape)
- [Sharing Computation Across Outputs](#sharing-computation-across-outputs)
- [Dependencies](#dependencies)
- [Implementing Signal directly](#implementing-signal-directly)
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

Whatever you write must have deterministic configuration, explicit
dependencies, and clear validity behavior. Its Python wrapper must produce
deterministic IDs from its parameters, so research and production configs
refer to the same component graph.

## Rust Shape

Put `#[signal]` on the struct and `#[signal(name = "...")]` on its impl.
Input fields name config keys. Register the type with
`registry.register_signal::<Double>();`.

```rust
use monte_signals::prelude::*;

#[signal]
struct Double {
    #[input]
    input: Input<f64>,
    #[output]
    doubled: Output<f64>,
}

#[signal(name = "Double")]
impl Double {
    #[on(change, cleanup)]
    fn calculate(&mut self) {
        let value = self.input.get().map(|x| 2.0 * x).filter(|x| x.is_finite());
        self.doubled.set_or_invalidate(value);
    }
}
```

Choose handlers by what should trigger the calculation. Put several kinds on
one method when they call for the same work, as in `Double`.

| `#[on(...)]` | When it runs | Example |
| --- | --- | --- |
| `change` | Once per propagation pass when an input changes value or validity | [Expression](../../crates/signals/src/signals/expression.rs) |
| `cleanup` | An input changes during packet cleanup | [BollingerBand](../../crates/signals/src/signals/bollinger_band.rs) recomputes without sampling again |
| `change, ignore_cleanup` | Ignore input resets during cleanup | [EMA](../../crates/signals/src/signals/ema.rs) |
| `book(instrument)` | After the feed applies a book update; takes `&FeedBookUpdate<'_>` | [BookDiff](../../crates/signals/src/signals/passive_ofi_impulse.rs) |
| `trade(instrument)` | A normalized trade; takes `&FeedTradeUpdate<'_>` | [TradeAttrImpulse](../../crates/signals/src/signals/trade_attr_impulse.rs) |
| `market_data(instrument, TRADES)` | Before the feed applies a matching raw update; takes `&MarketDataUpdate` | [AggressorTradeImpulse](../../crates/signals/src/signals/aggressor_trade_impulse.rs) |
| `now` | The timestamp advances, before feed updates | [ImpliedApy](../../crates/signals/src/signals/implied_apy.rs) |
| `before_end_of_packet` | Once per packet, with settled inputs, before consumers read | [Accumulator](../../crates/signals/src/signals/accumulator.rs) |
| `after_packet(updated)` | After consumers read, if a handler wrote **any** output, even an equal or unrequested one | [TradePacketAccumulatorImpulse](../../crates/signals/src/signals/trade_packet_accumulator_impulse.rs) |
| `after_packet` | After consumers read every packet, even if only private state changed | [PassiveOFI](../../crates/signals/src/signals/passive_ofi_impulse.rs) |

Pair `change` with `cleanup` or `ignore_cleanup`. Cleanup writes do not
schedule another `after_packet(updated)`. Feed handlers take the update
after `&mut self`. `instrument` names an `InstrumentId` field, or an
`Option<InstrumentId>` field for a conditional subscription (`None` skips
it). `TRADES` names a `MarketDataUpdateFilter` constant. Borrow the update
in the handler and publish only what another Signal reads.

`set(x)` makes the output valid. An equal `set` on a valid output changes
nothing. `emit(x)` always notifies, even for repeated equal values.
`invalidate()` marks a valid output invalid but retains the value.
`set_or_invalidate` sets `Some(x)` and invalidates on `None`.

A write to an unrequested output counts for cleanup but stores nothing.
Otherwise the last value stays, and every change counts: an `emit`
followed by an equal `set` still notifies. When the handler returns, each
changed output notifies its readers once.

## Sharing Computation Across Outputs

Give each output its own `#[output]` field. For example,
[`BollingerBand`](../../crates/signals/src/signals/bollinger_band.rs) updates
one mean and variance for `middle`, `upper`, `lower`, and `percent_b`. Each
configured output still has its own Signal ID. Include the field name in
the config as `output`, or use `#[signal(name = "...", output = "attr")]`
to select it with `attr` instead. A single-output Signal needs no selector.
Mark one field `#[output(default)]` to select it when the key is absent.

Entries of the same type with the same config apart from the ID and selector
share a Signal instance. A duplicate selector gets a separate instance.
The shared instance keeps only one entry's `init` result, so keep `init`
independent of the selector and check `is_used()` in the handler instead.
The handler runs once per instance and each changed output wakes its own
dependents. Unrequested outputs store nothing. Use
`self.upper.is_used()` to skip expensive work for them.

Test each output alone and alongside its siblings on the same replay. Check
that values and validity agree and that different keys and graphs have
independent state. [Measure both cases](../checklists/performance-optimization.md)
because sharing can add overhead when only one output is requested.

## Dependencies

Use a Signal parameter when a value can change during replay or live trading.
For example, `EMA.length` accepts a Signal so callers can supply either a
dynamic length or a fixed `Constant(20)`. Use static configuration for choices
fixed when the graph is built, such as `BollingerBand.output`. Validate static
choices at construction and define what happens when a dynamic input becomes
invalid or falls outside its allowed range.

Mark each dependency `#[input]`. Use `Input<f64>` for a number or
`Input<SignalValue>` for a cloned value. `get()` returns `None` for an
invalid input, and numeric reads also reject non-finite values. `active()`
means the number is valid and nonzero. Lists of numbers (`Inputs<f64>`)
and custom values (`Inputs<T>` for `T: CustomValue`) support `get(index)`
and `iter()`. `#[output(initial = 0.0)]` starts valid at zero; `#[output]`
starts invalid.

Use `#[input(optional)] reset: Input<f64>` for a missing or nullable input.
An unconnected input reads as invalid; `is_connected()` distinguishes the
two cases. To read event time, declare `#[input] now: Now` and call
`self.now.ns()`. Add `#[on(now)]` only if a new timestamp should trigger a
calculation.

Unmarked fields hold private state. They start with their `Default` values
unless you supply `#[init]`. For a Signal named `MySignal`, the initializer
has the signature `fn init(config: &SignalConfig) -> Result<MySignalFields, BuildError>`.
`MySignalFields` contains just the unmarked fields. Read static parameters
with helpers such as `required_string_param` and `optional_bool_param` from
`monte_signals::prelude`. Unknown keys are ignored. The initializer runs once
before the graph reads the inputs. See [Expression](../../crates/signals/src/signals/expression.rs)
for validation that also needs the number of inputs.

### Passing a Rust value

Two `#[signal]` Signals can share a value without copying it:

```rust
#[derive(PartialEq)]
struct Touch { bid: f64, ask: f64 }
impl CustomValue for Touch {}

// Producer field: #[output] touch: Output<Touch>
self.touch.set(Touch { bid, ask });
// Reader field: #[input] touch: Input<Touch>
if let Some(touch) = self.touch.get() {
    self.spread.set(touch.ask - touch.bid);
}
```

`get()` returns `Option<&T>` for the duration of the call. The type must be
`'static`. Custom outputs start invalid and cannot specify
`initial`. An equal `set` keeps the stored value; `emit` replaces it and
always notifies. The graph checks both ends of each connection at build
time. Only `Input<T>` and `Inputs<T>` of the same type can read it. Outside the
graph, the snapshot contains the Rust type name as text and the output's
validity. `SignalValue::as_f64()` returns `None`.

## Implementing Signal directly

Use the [`Signal` trait](../../crates/signals/src/lib.rs) for callbacks the
table doesn't cover, such as candles, scalar updates, time clocks, own
orders, or combining input changes with packet finalization. See
[Choosing The Right Callback](../concepts/signal-callbacks.md#choosing-the-right-callback)
and [WeightedEMA](../../crates/signals/src/signals/weighted_ema.rs).

- Write `fn build_<name>_signal(config: &SignalConfig) -> Result<Box<dyn Signal>, BuildError>`.
  Read the ID with `required_id(config)?` and return it from `id()`.
- List every parent in `dependencies()`. Store each as `Dependency::new(id)`
  and call `self.input.resolve(ctx)` for each in `resolve_dependencies()`.
  Read a number with `ctx.valid_finite_number(&self.input)` or a full
  snapshot with `ctx.dependency_snapshot(&self.input)`.
- Override the subscriptions and callbacks you need. Return precise
  [dirty flags](../concepts/signal-callbacks.md#dirty-flags). `snapshot()`
  reads `value()` and `is_valid()` by default. Implement `MutableSignalState`
  to use `set_number_and_validity`.
- Register the constructor with `registry.register`. For shared state across
  outputs, register a `SignalFactory` with `register_factory`. Each graph
  gets its own factory. Advance state once per propagation pass with
  `PropagationGate`, or once per feed update with `ctx.feed_event_id()`.

## Python Wrapper

Add a `Signal` subclass in the domain module under `src/monte/signals/`
(`book.py`, `trade.py`, `market_update.py`, or `component.py` for building
blocks), and export it from `src/monte/signals/__init__.py`:

```python
@dataclass(frozen=True)
class MySignal(Signal):
    def __init__(self, instrument: str, input: Signal, window_s: float) -> None:
        super().__init__(
            name="MySignal",  # exactly the string registered in Rust
            params={"instrument": instrument, "input": input, "window_s": window_s},
        )
```

- `name` becomes the config `type` and the ID prefix; config validation
  rejects an ID whose prefix differs from its type.
- Each `params` key must match a constructor keyword argument:
  `deserialize_signal` rebuilds the wrapper with `MySignal(**params)`.
- Pass Signal inputs as `Signal` objects. They serialize as ID references, and
  the spec includes their definitions automatically.
- Name the instrument parameter `instrument`. Signal sampling infers its
  `feeds` from that key; under any other name, override
  `required_instruments`, or the feed is silently left out of replay.
- The ID is `{name}:{first 16 hex of sha256(sorted params JSON)}`; see
  [Signal Library](../signals/README.md).

## Common Mistakes

- **Confusing inputs with feed subscriptions.** Declare an input to read a
  Signal. Subscribe to a feed to receive its book or trade updates.
- **Leaving a stale output valid.** Decide whether to invalidate or hold the
  previous value when an input becomes invalid.
- **Resetting too early.** Publish packet totals before consumers read them
  and reset impulses afterwards.
- **Counting callbacks instead of measuring elapsed time.** Sampling and
  strategy runs can receive different numbers of clock ticks. Use
  [event time](../concepts/signal-callbacks.md#event-time).
- **Platform `libm` transcendentals.** Calling `f64`/`f32` methods such as
  `exp`, `exp_m1`, `ln`, `powf`, or trig/hyperbolic functions delegates to the
  OS C `libm`, which can round differently between Linux and macOS and break
  cross-platform determinism. Use the pure-Rust `libm` crate (`libm::exp`,
  `libm::expm1`, `libm::log`, `libm::pow`, etc.) instead; `crates/signals/clippy.toml`
  denies the std methods in CI.

## Documenting the Signal

Write `docs/signals/<kebab-case-name>.md` so a researcher can choose the
Signal, reproduce its output and validity from a sequence of events, and use
it in Python without reading Rust. Match the depth to the calculation.
See [Now](../signals/now.md) for a simple source and
[BollingerBand](../signals/bollinger-band.md) for multiple outputs.

- **Overview.** Explain what the Signal measures, when to use it, and how to
  interpret the result. List dependencies, feed subscriptions, and whether
  the output is an impulse.
- **Calculation.** Give the formula or precise algorithm for each output.
  Define variables, units, sign conventions, range, and any rounding or
  clamping that affects the result. For a direct field lookup, name the
  field and explain any conversion.
- **Parameters.** Use a table with the Python name, type, default or required
  status, and constraints. Include units and allowed selectors. Distinguish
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

1. Add the implementation under `crates/signals/src/signals/<name>.rs`, and
   declare it in `crates/signals/src/signals/mod.rs`:
   `mod <name>;` and `pub(crate) use <name>::MySignal;`. For a direct
   implementation, re-export the constructor or factory instead.
2. Register the type name in both `SignalRegistry::with_builtins()`
   (`crates/signals/src/lib.rs`), which builds the Signal, and
   `ValidationRegistry::default()` (`crates/config/src/validation.rs`),
   which validates every signal sampling and strategy config.
   `every_built_in_signal_type_passes_config_validation` fails if they differ.
3. Declare the inputs, handlers and output validity rules.
4. Add a [Python wrapper](#python-wrapper) that emits deterministic config and IDs.
5. [Document the Signal](#documenting-the-signal), link it from the library
   and sidebar, and verify the example and docs build.
6. Add tests (below).

## Testing

- Calculate expected values and validity independently of the implementation.
  Turn the worked example into assertions and include a boundary or recovery
  case. A fixture records what the code produced, even when the code is wrong.
- Test the Python wrapper through its public import. Check that equivalent
  configurations have identical IDs and changing a meaningful parameter
  changes the ID. Round-trip the graph through `deserialize_signal_closure`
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
  - market context columns: `BookField(instrument, "bid", "price", 0)`,
    `BookField(instrument, "bid", "quantity", 0)`,
    `BookField(instrument, "ask", "quantity", 0)`,
    `BookField(instrument, "ask", "price", 0)`,
    `TradeAttrImpulse(instrument, "signed_quantity")`, and
    `TradeAttrImpulse(instrument, "price")`.
- Inspect new fixtures directly and review `git diff tests/fixtures` for
  existing ones. Account for every changed row, column, timestamp, and value.
  Resolve unexplained changes and rerun without regeneration.
- Before changing an existing Signal or venue parser, check its signal
  sampling coverage. If it is missing, add it and commit it before the
  behavior change.

See [Signal Sampling](signal-sampling.md) for samplers and specs.
