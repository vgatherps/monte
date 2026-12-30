#[path = "../../../examples/extension-repo/src/signals.rs"]
mod signals;

fn main() -> anyhow::Result<()> {
    monte_signal_sampling::run_cli(std::env::args().skip(1), &signals::signal_registry())
}
