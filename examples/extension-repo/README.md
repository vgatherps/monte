# Extension repo template

`SpreadBps("BINANCE.BTCUSDT")` measures the best ask minus the best bid in
basis points of the midpoint. It starts invalid. Each book update sets the
spread or invalidates it if either side is missing, the bid is nonpositive,
or the book is crossed. A bid of 99 and an ask of 101 give 200 bps.

Copy this directory and point the `monte-*` paths in `Cargo.toml` at your
Monte checkout. In [src/signals.rs](src/signals.rs), define your Signal with
`#[signal]` and add it to `signal_registry()`. The binaries in `src/bin/`
use that registry for signal sampling, strategy simulation, and live trading.

Run these commands from the extension repo. Set `PYTHONPATH` to Monte's
`src` directory and the extension's `python` directory:

```sh
export PYTHONPATH=/path/to/monte/src:$PWD/python
cargo test
cargo build --bins
cargo run -q --bin signal_sampling -- --describe-signals |
  python3 -m monte.signals._codegen --module my_signals > target/my_signals.py &&
  mv target/my_signals.py python/my_signals.py
```

Check in `python/my_signals.py`. Regenerate it when the Signal's inputs,
settings, outputs, or description change. Try a round trip:

```sh
python3 -c '
from my_signals import SpreadBps
from monte.signals import deserialize_signal
s = SpreadBps("BINANCE.BTCUSDT")
assert deserialize_signal(s.id, [item.to_json() for item in s.closure()]) == s
'
```

See the [extension repo guide](../../docs/core-workflow/extension-repo.md)
for Python auto-discovery, research runs, and deployment.
