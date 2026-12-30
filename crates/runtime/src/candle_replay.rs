//! Stream a local candle series through the shared SignalGraph. The Python
//! wrapper supplies the config on stdin and publishes the CSV on success.

use anyhow::{Context, Result, anyhow, ensure};
use monte_config::SignalConfig;
use monte_core::{Candle, SignalId};
use monte_engine::candles::sample_candle;
use monte_market_data::replay::candles::CandleReader;
use monte_signals::{SignalGraph, SignalRegistry, ValueRef};
use monte_simulator::candles::CandleSimulator;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Write};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    signals: Vec<SignalConfig>,
    outputs: BTreeMap<String, SignalId>,
    simulation: Option<Simulation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Simulation {
    target_position: SignalId,
    slippage_bps: f64,
    taker_fee_bps: f64,
    max_participation: f64,
}

const RESULT_COLUMNS: &str =
    "target_position,fill_quantity,fill_price,fee_quote,slippage_quote,position,quote_pnl";

fn read_config(input: impl io::Read) -> Result<Config> {
    let config: Config = serde_json::from_reader(input)?;
    monte_config::validate_signal_ids(&config.signals)?;
    Ok(config)
}

/// Run candle replay with the same registry for validation and evaluation.
pub fn run_cli(args: impl IntoIterator<Item = OsString>, registry: &SignalRegistry) -> Result<()> {
    let mut args = args.into_iter();
    let path = args.next().context("expected a candle file")?;
    if let Some(extra) = args.next() {
        anyhow::bail!("unexpected argument {extra:?}");
    }
    let config = read_config(io::stdin().lock())?;
    let mut reader = CandleReader::new(BufReader::new(File::open(path)?))?;
    let instrument = reader.series().instrument.clone();
    let interval = reader.series().interval_ns;
    let mut graph = SignalGraph::from_configs(&config.signals, registry)?;
    graph.validate_candle_inputs(&instrument, interval)?;
    let mut outputs = Vec::with_capacity(config.outputs.len());
    for (name, id) in &config.outputs {
        ensure!(
            !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && name != "end_ns"
                && !RESULT_COLUMNS.split(',').any(|column| column == name),
            "invalid or reserved output name {name:?}"
        );
        outputs.push(graph.require_number(id, name)?);
    }
    let mut simulation = if let Some(spec) = config.simulation {
        let simulator = CandleSimulator::new(
            spec.slippage_bps,
            spec.taker_fee_bps,
            spec.max_participation,
        )
        .map_err(|e| anyhow!(e))?;
        Some((graph.require_number(&spec.target_position, "target_position")?, simulator))
    } else {
        None
    };

    let mut out = BufWriter::new(io::stdout().lock());
    write!(out, "end_ns")?;
    for name in config.outputs.keys() {
        write!(out, ",{name}")?;
    }
    if simulation.is_some() {
        write!(out, ",{RESULT_COLUMNS}")?;
    }
    writeln!(out)?;

    while let Some(candle) = reader.next_candle()? {
        sample_candle(&mut graph, &instrument, interval, &candle, |graph| {
            write_row(&mut out, graph, &outputs, simulation.as_mut(), &candle)
        })?;
    }
    out.flush()?;
    Ok(())
}

fn write_row(
    out: &mut impl Write,
    graph: &SignalGraph,
    outputs: &[usize],
    simulation: Option<&mut (usize, CandleSimulator)>,
    candle: &Candle,
) -> Result<()> {
    let end_ns = graph.now_ns();
    write!(out, "{end_ns}")?;
    for &index in outputs {
        write!(out, ",")?;
        if let Some(value) = graph.signal_by_index(index) {
            match value {
                ValueRef::Integer(value) => write!(out, "{value}")?,
                ValueRef::Number(value) if value.is_finite() => write!(out, "{value}")?,
                _ => anyhow::bail!("expected a finite numeric signal at {end_ns}"),
            }
        }
    }
    if let Some((index, simulator)) = simulation {
        let target = graph
            .signal_by_index(*index)
            .map(|value| value.as_f64().context("target_position must be numeric"))
            .transpose()?;
        let result = simulator
            .on_candle(candle, target)
            .map_err(|e| anyhow!("{e} at {end_ns}"))?;
        write!(out, ",")?;
        if let Some(target) = target {
            write!(out, "{target}")?;
        }
        write!(out, ",{},", result.fill_quantity)?;
        if let Some(price) = result.fill_price {
            write!(out, "{price}")?;
        }
        write!(
            out,
            ",{},{},{},{}",
            result.fee_quote, result.slippage_quote, result.position, result.quote_pnl
        )?;
    }
    writeln!(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_misspelled_candle_output_cannot_name_a_constant() {
        let input = r#"{
            "signals": [
                {"id":"Candle:x", "type":"Candle", "instrument":"EX.A"},
                {"id":"Candle:x.clsoe", "type":"Constant", "value":42}
            ],
            "outputs": {"price":"Candle:x.clsoe"}
        }"#;
        let error = read_config(input.as_bytes()).err().expect("invalid signal ID");
        assert!(error.to_string().contains("signals[1].id: signal id must have the form"), "{error}");
    }
}
