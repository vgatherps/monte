//! Files saved before named outputs had one entry per output.

use crate::{ActorConfig, ConfigError, PnlMarkSignalConfig, SignalConfig, StrategyConfig, ValidationError};
use monte_core::SignalId;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};

#[derive(Default, serde::Serialize)]
pub struct SignalAliases(BTreeMap<String, SignalId>);

impl SignalAliases {
    pub fn replace(&self, id: &mut SignalId) {
        if let Some(reference) = self.0.get(id.as_str()) {
            *id = reference.clone();
        }
    }

    pub(crate) fn inputs(&self, params: &mut Map<String, Value>, keys: &[&str]) {
        for key in keys {
            let Some(input) = params.get_mut(*key) else { continue };
            let values = match input {
                Value::Array(values) => values.as_mut_slice(),
                value => std::slice::from_mut(value),
            };
            for value in values {
                if let Value::String(id) = value && let Some(reference) = self.0.get(id) {
                    *id = reference.to_string();
                }
            }
        }
    }
}

/// Replace saved entries in place and return the references for their readers.
pub fn upgrade_signals(signals: &mut Vec<SignalConfig>) -> Result<SignalAliases, ConfigError> {
    let mut aliases = SignalAliases::default();
    let saved = signals.extract_if(.., |s| match s.signal_type.as_deref() {
        Some("TradeAttrImpulse" | "TradePacketAccumulatorImpulse" | "AggressorTradeImpulse") => s.params.contains_key("attr"),
        Some("CandleField" | "BlockchainAttr" | "PassiveOFIImpulse") => true,
        Some("BollingerBand") => s.params.contains_key("output"),
        _ => false,
    }).collect::<Vec<_>>();
    if saved.is_empty() { return Ok(aliases); }
    let mut nodes = HashMap::new();
    for s in signals.iter_mut() {
        if let (Some(ty), Some(id)) = (&s.signal_type, &s.id)
            && matches!(ty.as_str(), "TradeAttrImpulse" | "TradePacketAccumulatorImpulse" | "AggressorTradeImpulse" | "BollingerBand" | "Candle" | "Blockchain" | "BookDiff" | "OFIAdd" | "OFICancel" | "OFINet")
        {
            omit_defaults(ty, &mut s.params);
            nodes.insert((ty.clone(), s.params.clone()), id.clone());
        }
    }
    for SignalConfig { id, signal_type, mut params } in saved {
        let invalid = |key| ConfigError::Validation(vec![ValidationError::new("signals", format!("invalid {key}"))]);
        let id = id.ok_or_else(|| invalid("id"))?;
        let name = signal_type.as_deref().unwrap();
        let mut share = |ty: &str, mut params: Map<String, Value>| {
            omit_defaults(ty, &mut params);
            nodes.entry((ty.to_owned(), params)).or_insert_with_key(|(kind, settings)| {
                let node = if ty == name { id.clone() } else {
                    let suffix = id.as_str().strip_prefix(name).and_then(|s| s.strip_prefix(':')).unwrap_or(id.as_str());
                    SignalId::from(format!("{ty}:{suffix}"))
                };
                signals.push(SignalConfig {
                    id: Some(node.clone()), signal_type: Some(kind.clone()), params: settings.clone(),
                });
                node
            }).clone()
        };
        let reference = if name == "PassiveOFIImpulse" {
            let component = params.remove("component").unwrap_or_else(|| "net".into());
            let (ty, output) = match component.as_str() {
                Some("net") => ("OFINet", ""),
                Some("add") => ("OFIAdd", ".total"),
                Some("queue_add") => ("OFIAdd", ".queue"),
                Some("reprice_add") => ("OFIAdd", ".reprice"),
                Some("cancel") => ("OFICancel", ".total"),
                Some("queue_cancel") => ("OFICancel", ".queue"),
                Some("reprice_cancel") => ("OFICancel", ".reprice"),
                _ => return Err(invalid("component")),
            };
            let power = params.remove("power").unwrap_or_else(|| 1.into());
            let diff = share("BookDiff", params);
            let node = share(ty, Map::from_iter([("diff".into(), diff.to_string().into()), ("power".into(), power)]));
            format!("{node}{output}")
        } else {
            let key = match name { "BollingerBand" => "output", "CandleField" => "field", _ => "attr" };
            let Some(Value::String(output)) = params.remove(key) else { return Err(invalid(key)) };
            let (ty, output) = match name {
                "CandleField" => ("Candle", output.as_str()),
                "BlockchainAttr" => ("Blockchain", match output.as_str() {
                    "BlockNumber" => "block_number",
                    "TransactionIndex" => "transaction_index",
                    "LogIndex" => "log_index",
                    "TransactionHash" => "transaction_hash",
                    _ => return Err(invalid(key)),
                }),
                _ => (name, output.as_str()),
            };
            format!("{}.{output}", share(ty, params))
        };
        aliases.0.insert(id.to_string(), reference.into());
    }
    // Only the input fields of signals in that format can contain references.
    for signal in signals {
        let keys: &[&str] = match signal.signal_type.as_deref().unwrap_or_default() {
            "Accumulator" => &["input_signal", "snap_signal", "reset_signal"],
            "Aggregate" => &["input_signal", "sample_signal"],
            "BollingerBand" => &["input", "clock", "length", "num_std"],
            "Cond" => &["condition", "signal_if_true", "signal_if_false"],
            "EMA" | "WeightedEMA" => &["input", "clock", "length", "weight"],
            "Expression" | "LinearCombination" | "TreeEnsemble" => &["signals", "clock"],
            "Hold" => &["input_signal", "update_signal"],
            "ImpliedApy" | "TimeLag" => &["input"],
            "PreviousPacket" => &["input_signal"],
            "VolumeClockedEMA" => &["input", "weight", "half_life"],
            _ => continue,
        };
        aliases.inputs(&mut signal.params, keys);
    }
    Ok(aliases)
}

// Match the keys of nodes saved by Python, including when old and new
// spellings occur together in the same graph.
fn omit_defaults(ty: &str, params: &mut Map<String, Value>) {
    match ty {
        "BookDiff" => params.retain(|key, value| match key.as_str() {
            "band_bps" => value.as_f64() != Some(15.0),
            "unit" => value != "notional",
            "passive_only" => value != true,
            "decay_bps" | "levels" => !value.is_null(),
            _ => true,
        }),
        "OFIAdd" | "OFICancel" | "OFINet" if params.get("power").and_then(Value::as_f64) == Some(1.0) => {
            params.remove("power");
        }
        _ => {}
    }
}

impl StrategyConfig {
    pub(crate) fn upgrade_signals(&mut self) -> Result<(), ConfigError> {
        let aliases = upgrade_signals(&mut self.signals)?;
        for actor in &mut self.actors {
            let (valuation, bid, ask) = match actor {
                ActorConfig::Quoter(q) => (&mut q.valuation, &mut q.bid_valuation, &mut q.ask_valuation),
                ActorConfig::Aggressor(a) => (&mut a.valuation, &mut a.bid_valuation, &mut a.ask_valuation),
            };
            aliases.replace(valuation);
            for id in bid.iter_mut().chain(ask) { aliases.replace(id); }
        }
        match &mut self.pnl_mark_signal {
            Some(PnlMarkSignalConfig::Single(id)) => aliases.replace(id),
            Some(PnlMarkSignalConfig::ByInstrument(ids)) => ids.values_mut().for_each(|id| aliases.replace(id)),
            None => {}
        }
        Ok(())
    }
}
