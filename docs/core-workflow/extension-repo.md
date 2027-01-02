# Extension Repo

An **extension repo** is a private repository where you define your own Rust
Signals, Python Signal wrappers, fitting scripts, and strategy-building
procedures without modifying or pushing them back into `monte`. It can be the
same repository as your [control repo](../glossary.md#hosts) or a separate one.

An extension repo contains:

1. A standalone Cargo crate depending on `monte`'s crates by path, implementing
   your private Signals against `monte-signals`.
2. A `signal_registry()` function that starts from
   `SignalRegistry::with_builtins()` and registers your private Signals.
3. Thin `signal_sampling`, `strategy_simulation`, and `monte_bot` binary
   wrappers passing that `SignalRegistry` to Monte's library entrypoints.
4. Python wrappers generated from your registry, alongside your fitting
   scripts and strategy builders.

A complete working starter lives in
[`examples/extension-repo/`](../../examples/extension-repo/).

## How Registration And Validation Stay In Sync

Every signal-running entrypoint (`monte_signal_sampling::run_cli`,
`monte_runtime::strategy_simulation::run_cli`, `monte_runtime::candle_replay::run_cli`,
and `monte_runtime::bot::run_cli`)
accepts `&SignalRegistry`. Registering a Signal once on your
`SignalRegistry` enables it for config validation, signal sampling, strategy
simulation, dry-run, shadow-live, and live trading.

The starter's [SpreadBps](../../examples/extension-repo/src/signals.rs) uses
`#[derive(Params)]` to declare one `instrument` and `#[derive(Io)]` to
declare one numeric output. Its `#[on(book(instrument))]` handler reads
the best bid and ask after each book update. It publishes the spread in
basis points of the midpoint, or invalidates the output if either side is
missing, the bid is nonpositive, or the book is crossed.

See [Writing A New Signal](writing-a-new-signal.md) for other handlers,
inputs, and testing rules.

## 1. Set Up Your Extension Repo

Copy [`examples/extension-repo/`](../../examples/extension-repo/) into your
extension repo (beside your `monte` checkout, or inside `$MONTE_CONTROL_REPO`)
and point the `monte-*` path dependencies in `Cargo.toml` at your local `monte`
checkout:

```toml
[package]
name = "my-signals"
version = "0.1.0"
edition = "2024"
rust-version = "1.95"
publish = false

[workspace]

[dependencies]
anyhow = "1"
monte-core = { path = "../monte/crates/core" }
monte-runtime = { path = "../monte/crates/runtime" }
monte-signal-sampling = { path = "../monte/crates/signal_sampling" }
monte-signals = { path = "../monte/crates/signals" }
tikv-jemallocator = "0.6"

[dev-dependencies]
monte-feed = { path = "../monte/crates/feed" }
```

Write each Signal with `#[signal]` and register its state type in
`src/signals.rs` alongside `SpreadBps`:

```rust
use monte_signals::prelude::*;

pub fn signal_registry() -> SignalRegistry {
    let mut registry = SignalRegistry::with_builtins();
    registry.register_signal::<SpreadBps>();
    registry
}
```

Then wrap the three binaries in `src/bin/`, passing `ExtensionBuildInfo` so
each binary's startup line records both Monte's commit and your extension
repo's commit (`<binary> git_commit=<monte> ext=<crate>@<ext> exe=<path>`):

- `src/bin/signal_sampling.rs`: calls
  `monte_signal_sampling::run_cli_with_extension(env::args().skip(1), &my_signals::signal_registry(), my_signals::EXTENSION_BUILD_INFO)`
- `src/bin/strategy_simulation.rs`: calls
  `monte_runtime::strategy_simulation::run_cli_with_extension(env::args().skip(1), &my_signals::signal_registry(), my_signals::EXTENSION_BUILD_INFO)`
- `src/bin/monte_bot.rs`: calls
  `monte_runtime::bot::run_cli_with_extension(env::args().skip(1), &my_signals::signal_registry(), my_signals::EXTENSION_BUILD_INFO)`

For [candle replay](candle-replay.md), an optional `src/bin/candle_replay.rs`
calls `monte_runtime::candle_replay::run_cli(env::args_os().skip(1), &my_signals::signal_registry())`.
Only Signals that can run on completed candles are available.

`monte_runtime::MONTE_GIT_COMMIT` and `monte_signal_sampling::MONTE_GIT_COMMIT`
also expose Monte's stamped commit directly, so your `build.rs` only needs to
stamp your extension repo's own commit (see `examples/extension-repo/build.rs`).
`live_viewer` and the market-data recorders do not evaluate configured Signals,
so they do not need wrappers.

## 2. Generate the Python classes

From the extension repo, build and test the binaries, then generate the
Python module from your registry:

```sh
export PYTHONPATH=/path/to/monte/src:$PWD/python
cargo test
cargo build --bins
cargo run -q --bin signal_sampling -- --describe-signals |
  python3 -m monte.signals._codegen --module my_signals > target/my_signals.py &&
  mv target/my_signals.py python/my_signals.py
```

`--module my_signals` skips built-ins and registers each private class
with `@register_signal_type`. Check in `python/my_signals.py` and regenerate
it when a Signal's inputs, settings, outputs, or description change.

If you write a class by hand, declare which settings refer to other Signals.
For an input named `source`, add `_inputs = ("source",)` to the class.
For a Signal with no inputs, add `_inputs = ()`. If you register a function,
set its `_inputs` attribute before calling `register_signal_type`. The loader
and signal viewer use these names to follow dependencies in saved graphs.

```python
from my_signals import SpreadBps

spread = SpreadBps("BINANCE.BTCUSDT")
```

If a tool loads a config without importing `my_signals` itself, set
`MONTE_SIGNAL_MODULES=my_signals`. `deserialize_signal` and
`deserialize_signal_closure` import the listed modules before looking up
Signal types.

## 3. Run Signal Sampling And Strategy Simulations

Point Monte's Python wrappers at your extension repo's manifest or prebuilt
binaries:

| Environment variable | Effect |
| --- | --- |
| `MONTE_CARGO_MANIFEST_PATH` | Path to your extension repo's `Cargo.toml`. Python auto-builds and runs your `signal_sampling`, `strategy_simulation`, and `candle_replay` binaries (honoring `MONTE_CARGO_PROFILE`). |
| `MONTE_SIGNAL_SAMPLING_BINARY` | Path to a prebuilt `signal_sampling` binary (overrides auto-build). |
| `MONTE_STRATEGY_SIMULATION_BINARY` | Path to a prebuilt `strategy_simulation` binary (overrides auto-build). |
| `MONTE_CANDLE_REPLAY_BINARY` | Path to a prebuilt `candle_replay` binary. Set this if your extension manifest omits that binary and you want to replay candles. |
| `MONTE_SIGNAL_MODULES` | Comma-separated Python modules to auto-import for `deserialize_signal`. |

Example:

```sh
export MONTE_CARGO_MANIFEST_PATH=/path/to/my-extension-repo/Cargo.toml
export MONTE_CARGO_PROFILE=release
export MONTE_SIGNAL_MODULES=my_signals
export PYTHONPATH=/path/to/monte/src:/path/to/my-extension-repo/python
```

Your `monte` checkout stays completely clean (`git status` is untouched).

## 4. Build And Ship Releases

`scripts/deployment/build-release.sh` accepts `--extension-manifest PATH` (or
reads `MONTE_CARGO_MANIFEST_PATH`):

```sh
sudo -u monte -H /srv/monte/scripts/deployment/build-release.sh \
    --pull \
    --extension-manifest /srv/my-extension-repo/Cargo.toml
```

It builds the stock workspace binaries first, then builds your extension repo's
binaries and atomically installs them into `target/release/` (and into the
staged bundle when `--stage DIR` is passed), replacing `monte_bot`,
`signal_sampling`, and `strategy_simulation`.

For `scripts/deployment/hosts.py` and `scripts/deployment/ship-release.py`,
set `"extension_manifest"` in your build host's JSON config (or pass
`--extension-manifest` to `ship-release.py`). Only the build host needs the
extension repo checked out; target hosts receive the compiled binaries in the
release bundle.
