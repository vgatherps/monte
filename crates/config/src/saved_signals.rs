//! Files saved before named outputs had one entry per output.

use crate::{ConfigError, SignalConfig, StrategyConfig, ValidationError};
use monte_core::SignalId;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, hash_map::Entry};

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
            self.rewrite(input);
        }
    }

    fn rewrite(&self, input: &mut Value) {
        for value in references(input) {
            if let Value::String(id) = value && let Some(reference) = self.0.get(id) {
                *id = reference.to_string();
            }
        }
    }
}

fn references(input: &mut Value) -> &mut [Value] {
    match input {
        Value::Array(items) => items.as_mut_slice(),
        value => std::slice::from_mut(value),
    }
}

// Match _params.number before hashing settings: Python writes a whole-valued
// float as an integer only while it has exact integer precision.
fn normalize_numbers(params: &mut Map<String, Value>, keys: &[&str]) {
    for key in keys {
        if let Some(value) = params.get_mut(*key) && value.is_f64()
            && let Some(n) = value.as_f64() && n.abs() < (1u64 << 53) as f64 && n.fract() == 0.
        {
            *value = Value::from(n as i64);
        }
    }
}

fn expression<const N: usize>(formula: &str, signals: [SignalId; N]) -> Map<String, Value> {
    Map::from_iter([
        ("expression".into(), formula.into()),
        ("signals".into(), Value::Array(signals.into_iter().map(|id| id.to_string().into()).collect())),
    ])
}

// Follow only legacy outputs. Named outputs in a new config must match the
// explicitly chosen node; graph construction never infers a different type.
fn upgrade_copies(signals: &mut [SignalConfig], aliases: &mut SignalAliases) {
    if !signals.iter().any(|s| matches!(s.signal_type.as_deref(), Some("Hold" | "PreviousPacket"))) {
        return;
    }
    let mut readers = HashMap::<&str, Vec<usize>>::new();
    let mut pending = Vec::new();
    for (index, signal) in signals.iter().enumerate() {
        let Some(id) = &signal.id else { continue };
        let attr = || signal.params.get("attr").and_then(Value::as_str);
        let suffix = match signal.signal_type.as_deref() {
            Some("Hold" | "PreviousPacket") => {
                if let Some(input) = signal.params.get("input_signal").and_then(Value::as_str) {
                    readers.entry(input).or_default().push(index);
                }
                continue;
            }
            Some("BlockchainAttr") if attr() == Some("TransactionHash") => "Text",
            Some("AggressorTradeImpulse") if attr() == Some("aggressor_key") => "Text",
            Some("BlockchainAttr" | "MarketDataCounter" | "Now") => "Integer",
            _ => continue,
        };
        pending.push((id.as_str(), suffix));
    }
    let mut versions = Vec::new();
    while let Some((id, suffix)) = pending.pop() {
        if let Some(copies) = readers.remove(id) {
            for index in copies {
                versions.push((index, suffix));
                pending.push((signals[index].id.as_ref().unwrap().as_str(), suffix));
            }
        }
    }
    for (index, suffix) in versions {
        let copy = &mut signals[index];
        let ty = copy.signal_type.as_mut().unwrap();
        ty.push_str(suffix);
        let id = copy.id.as_mut().unwrap();
        if let Some((_, key)) = id.as_str().split_once(':') {
            let new = SignalId::from(format!("{ty}:{key}"));
            aliases.0.insert(id.to_string(), new.clone());
            *id = new;
        }
    }
}

// Files saved before ToNumber existed name an integer directly. This lists the
// built-in number ports they can use, so signals added later don't belong here.
// A string in an extension's settings need not even be a reference.
fn number_inputs(ty: &str) -> &'static [&'static str] {
    match ty {
        "Accumulator" => &["input_signal", "snap_signal", "reset_signal"],
        "BollingerBands" => &["input", "clock", "length", "num_std", "min_std"],
        "Cond" => &["condition", "signal_if_true", "signal_if_false"],
        "EMA" => &["input", "clock", "length"],
        "EWMoments" => &["x", "y", "clock"],
        "Expression" | "LinearCombination" => &["signals"],
        "Hold" => &["input_signal", "update_signal"],
        "HoldInteger" | "HoldText" => &["update_signal"],
        "ImpliedApy" | "RealizedApy" | "TimeLag" => &["input"],
        "PreviousPacket" => &["input_signal"],
        "RollingWindow" => &["input", "clock"],
        "RunningStats" => &["input_signal", "sample_signal"],
        "TreeEnsemble" => &["signals", "clock"],
        "VolumeClockedEMA" => &["input", "weight", "half_life"],
        "WeightedEMA" => &["input", "weight", "clock", "length"],
        _ => &[],
    }
}

// Convert only edges to number inputs, after the saved output names and
// concrete Hold and PreviousPacket types have been resolved.
fn convert_integers(signals: &mut Vec<SignalConfig>) -> Result<(), ConfigError> {
    let mut columns = HashMap::<String, Option<SignalId>>::new();
    for signal in signals.iter() {
        let Some(id) = &signal.id else { continue };
        let outputs: &[&str] = match signal.signal_type.as_deref() {
            Some("Now" | "HoldInteger" | "PreviousPacketInteger") => {
                columns.insert(id.to_string(), None);
                continue;
            }
            Some("MarketDataCounts") => &["packets", "updates"],
            Some("Blockchain") => &["block_number", "transaction_index", "log_index"],
            _ => continue,
        };
        for output in outputs { columns.insert(format!("{id}.{output}"), None); }
    }
    if columns.is_empty() { return Ok(()); }
    for signal in signals.iter() {
        if signal.signal_type.as_deref() == Some("ToNumber")
            && let Some(input) = signal.params.get("input").and_then(Value::as_str)
            && let Some(number) = columns.get_mut(input)
        {
            *number = signal.id.clone();
        }
    }
    let mut additions = Vec::new();
    for signal in signals.iter_mut() {
        let Some(ty) = &signal.signal_type else { continue };
        for key in number_inputs(ty) {
            let Some(input) = signal.params.get_mut(*key) else { continue };
            for item in references(input) {
                let Value::String(id) = item else { continue };
                let Some(number) = columns.get_mut(id) else { continue };
                let converted = match number {
                    Some(existing) => existing,
                    None => {
                        let params = Map::from_iter([("input".into(), id.clone().into())]);
                        let node = node_id("ToNumber", &params)?;
                        additions.push(SignalConfig {
                            id: Some(node.clone()), signal_type: Some("ToNumber".into()), params,
                        });
                        number.insert(node)
                    }
                };
                *id = converted.to_string();
            }
        }
    }
    signals.extend(additions);
    Ok(())
}

// serde_json::Map orders keys, including the ones in nested settings.
fn node_id(ty: &str, params: &Map<String, Value>) -> Result<SignalId, ConfigError> {
    let hash = Sha256::digest(serde_json::to_vec(params)?);
    let suffix = u64::from_be_bytes(hash[..8].try_into().unwrap());
    Ok(SignalId::from(format!("{ty}:{suffix:016x}")))
}

// A window's ID includes its input IDs. A saved file need not put those
// inputs first. Visit them before hashing the window or moments, retaining
// cycles for the graph's usual cycle check.
fn order_statistic_inputs(saved: &mut [SignalConfig]) {
    let keys = |signal: &SignalConfig| -> &[&str] {
        match signal.signal_type.as_deref() {
            Some("RollingRank") => &["input", "clock"],
            Some("EWCovariance") => &["x", "y", "clock"],
            _ => &[],
        }
    };
    if !saved.iter().any(|s| !keys(s).is_empty()) { return; }
    let mut pending: HashMap<_, _> = saved.iter().enumerate()
        .filter_map(|(i, s)| Some((s.id.as_ref()?.as_str(), i))).collect();
    let mut positions = vec![usize::MAX; saved.len()];
    let mut stack = Vec::new();
    let mut next = 0;
    for start in 0..saved.len() {
        if positions[start] != usize::MAX { continue; }
        stack.push(start);
        while let Some(&i) = stack.last() {
            let signal = &saved[i];
            if let Some(id) = &signal.id { pending.remove(id.as_str()); }
            if let Some(parent) = keys(signal).iter().find_map(|k| pending.remove(signal.params.get(*k)?.as_str()?)) {
                stack.push(parent);
            } else {
                stack.pop();
                positions[i] = next;
                next += 1;
            }
        }
    }
    for i in 0..saved.len() {
        while positions[i] != i {
            let dest = positions[i];
            saved.swap(i, dest);
            positions.swap(i, dest);
        }
    }
}

/// Replace saved entries in place and return the references for their readers.
pub fn upgrade_signals(signals: &mut Vec<SignalConfig>) -> Result<SignalAliases, ConfigError> {
    let mut aliases = SignalAliases::default();
    upgrade_copies(signals, &mut aliases);
    upgrade_legacy(signals, &mut aliases)?;
    convert_integers(signals)?;
    Ok(aliases)
}

fn upgrade_legacy(signals: &mut Vec<SignalConfig>, aliases: &mut SignalAliases) -> Result<(), ConfigError> {
    let mut saved = signals.extract_if(.., |s| matches!(s.signal_type.as_deref(),
        Some("TradeAttrImpulse" | "TradePacketAccumulatorImpulse" | "AggressorTradeImpulse" | "BollingerBand"
            | "BookField" | "PriceForSize" | "PriceForNotional" | "PriceForRestingQuantity"
            | "CandleField" | "BlockchainAttr" | "PassiveOFIImpulse" | "MarketDataCounter" | "TradeImpactImpulse"
            | "Aggregate" | "RollingRank" | "EWCovariance" | "BookActivityImpulse")
    )).collect::<Vec<_>>();
    if saved.is_empty() && aliases.0.is_empty() { return Ok(()); }
    let mut ids: HashSet<_> = signals.iter().chain(&saved).filter_map(|s| s.id.clone()).collect();
    // Only an upgraded copy can acquire an existing bare ID. Compare settings
    // after rewriting inputs, since either copy may itself read a saved entry.
    let mut overlaps = HashMap::new();
    if ids.len() < signals.len() + saved.len() {
        for id in aliases.0.values() { overlaps.insert(id.clone(), None); }
    }
    let mut nodes = HashMap::new();
    for s in signals.iter() {
        if let (Some(ty), Some(id)) = (&s.signal_type, &s.id)
            && matches!(ty.as_str(),
                "Trade" | "TradePacket" | "AggressorTrade" |
                "BollingerBands" | "Candle" | "Blockchain" |
                "BookLevelPrice" | "BookLevelQuantity" | "BookCurveNearPrice" | "BookCurveFarPrice" |
                "SidePriceForSize" | "SidePriceForNotional" | "SidePriceForRestingQuantity" | "Expression" | "LinearCombination" |
                "BookDiff" | "OFIAdd" | "OFICancel" | "BookActivity" | "AmountBase" | "AmountNotional" | "AmountNormalized" |
                "RollingWindow" | "WindowRank" | "WindowQ25" | "WindowMedian" | "WindowQ75" | "WindowLatest" |
                "EWMoments" | "EWCov" | "EWBeta" | "EWCorr" | "EWResidual" |
                "OFINet" | "MarketDataCounts" | "SignedPowerNotionalImpulse" | "TradeImpactBpsImpulse" | "RunningStats")
        {
            nodes.insert((ty.clone(), s.params.clone()), id.clone());
        }
    }
    order_statistic_inputs(&mut saved);
    for SignalConfig { id, signal_type, mut params } in saved {
        let invalid = |key| ConfigError::Validation(vec![ValidationError::new("signals", format!("invalid {key}"))]);
        let id = id.ok_or_else(|| invalid("id"))?;
        let name = signal_type.as_deref().unwrap();
        let mut share = |ty: &str, params: Map<String, Value>| {
            let entry = match nodes.entry((ty.to_owned(), params)) {
                Entry::Occupied(entry) => return Ok(entry.get().clone()),
                Entry::Vacant(entry) => entry,
            };
            // The same reader can occur in several cases with different saved outputs.
            let node = node_id(ty, &entry.key().1)?;
            if !ids.insert(node.clone()) {
                return Err(ConfigError::Validation(vec![ValidationError::new(
                    "signals", format!("conflicting signal id {node}"),
                )]));
            }
            let (kind, settings) = entry.key();
            signals.push(SignalConfig {
                id: Some(node.clone()), signal_type: Some(kind.clone()), params: settings.clone(),
            });
            entry.insert(node.clone());
            Ok(node)
        };
        let reference = if name == "BookField" {
            if !matches!(params.get("side").and_then(Value::as_str), Some("bid" | "ask")) {
                return Err(invalid("side"));
            }
            let field = params.remove("field");
            let Some(Value::String(field)) = field else { return Err(invalid("field")) };
            if params.get("level").and_then(Value::as_u64).ok_or_else(|| invalid("level"))? == 0 {
                params.remove("level");
            }
            if params.get("exclude_own_orders") == Some(&Value::Bool(false)) { params.remove("exclude_own_orders"); }
            let kind = match field.as_str() {
                "price" => "BookLevelPrice",
                "quantity" => "BookLevelQuantity",
                "near_price" | "far_price" if params.contains_key("exclude_own_orders") => return Err(invalid("exclude_own_orders")),
                "near_price" => "BookCurveNearPrice",
                "far_price" => "BookCurveFarPrice",
                _ => return Err(invalid("field")),
            };
            share(kind, params)?.to_string()
        } else if let Some(kind) = name.strip_prefix("PriceFor") {
            if params.get("exclude_own_orders") == Some(&Value::Bool(false)) { params.remove("exclude_own_orders"); }
            normalize_numbers(&mut params, &["target_qty", "target_notional", "max_depth_bps", "max_size"]);
            if kind == "RestingQuantity" {
                if params.get("levels").and_then(Value::as_u64) == Some(1) { params.remove("levels"); }
            } else if params.get("invalid_if_out_of_size") == Some(&Value::Bool(true)) {
                params.remove("invalid_if_out_of_size");
            }
            let metric = params.remove("metric").unwrap_or_else(|| "mean".into());
            let Some(output @ ("bid" | "ask" | "mean")) = metric.as_str() else { return Err(invalid("metric")) };
            let ty = format!("SidePriceFor{kind}");
            if output == "mean" {
                params.insert("side".into(), "bid".into());
                let bid = share(&ty, params.clone())?;
                params.insert("side".into(), "ask".into());
                let ask = share(&ty, params)?;
                share("LinearCombination", Map::from_iter([
                    ("weights".into(), serde_json::json!([0.5, 0.5])),
                    ("signals".into(), serde_json::json!([bid, ask])),
                ]))?.to_string()
            } else {
                params.insert("side".into(), output.into());
                share(&ty, params)?.to_string()
            }
        } else if name == "PassiveOFIImpulse" {
            if let Some(levels) = params.get_mut("levels")
                && levels.is_f64() && let Some(n) = levels.as_f64()
                && n > 0.0 && n.fract() == 0.0 && n < usize::MAX as f64
            {
                *levels = Value::from(n as usize);
            }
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
            let diff = share("BookDiff", params)?;
            let node = share(ty, Map::from_iter([("diff".into(), diff.to_string().into()), ("power".into(), power)]))?;
            format!("{node}{output}")
        } else if name == "BookActivityImpulse" {
            let metric = params.remove("metric").unwrap_or_else(|| "gross_cancel".into());
            let unit = params.remove("unit").unwrap_or_else(|| "normalized".into());
            let kind = match unit.as_str() {
                Some("base") => "AmountBase",
                Some("notional") => "AmountNotional",
                Some("normalized") => "AmountNormalized",
                _ => return Err(invalid("unit")),
            };
            if params.get("levels").and_then(Value::as_u64) == Some(3) { params.remove("levels"); }
            if params.get("passive_only") == Some(&Value::Bool(true)) { params.remove("passive_only"); }
            let activity = share("BookActivity", params)?;
            let mut value = |field: &str| {
                let mut amount = |side: &str| share(kind, Map::from_iter([
                    ("amount".into(), format!("{activity}.{side}").into()),
                ]));
                let inputs = match field {
                    "gross_add" => [amount("bid_add")?, amount("ask_add")?],
                    "gross_cancel" => [amount("bid_cancel")?, amount("ask_cancel")?],
                    "bid_add" | "ask_add" | "bid_cancel" | "ask_cancel" => return amount(field),
                    _ => return Err(invalid("metric")),
                };
                share("LinearCombination", Map::from_iter([
                    ("weights".into(), serde_json::json!([1, 1])),
                    ("signals".into(), serde_json::json!(inputs)),
                ]))
            };
            if metric == "net_liquidity" {
                let inputs = [value("gross_add")?, value("gross_cancel")?];
                share("Expression", expression("s0 - s1", inputs))?.to_string()
            } else {
                value(metric.as_str().ok_or_else(|| invalid("metric"))?)?.to_string()
            }
        } else if name == "RollingRank" {
            let Some(Value::String(output)) = params.remove("output") else { return Err(invalid("output")) };
            if params.get("min_periods").is_some_and(|v| v.is_null() || Some(v) == params.get("window")) {
                params.remove("min_periods");
            }
            aliases.inputs(&mut params, &["input", "clock"]);
            let window = share("RollingWindow", params)?;
            let mut read = |kind| share(kind, Map::from_iter([("window".into(), window.to_string().into())]));
            let value = match output.as_str() {
                "rank" => read("WindowRank")?,
                "q25" => read("WindowQ25")?,
                "median" => read("WindowMedian")?,
                "q75" => read("WindowQ75")?,
                "iqr" | "scaled" => {
                    let center = if output == "scaled" { Some([read("WindowLatest")?, read("WindowMedian")?]) } else { None };
                    let bounds = [read("WindowQ75")?, read("WindowQ25")?];
                    let width = share("Expression", expression("s0 - s1", bounds))?;
                    if let Some([latest, median]) = center {
                        share("Expression", expression("(s0 - s1) / s2", [latest, median, width]))?
                    } else {
                        width
                    }
                }
                _ => return Err(invalid("output")),
            };
            value.to_string()
        } else if name == "EWCovariance" {
            let output = params.remove("output").unwrap_or_else(|| "beta".into());
            let kind = match output.as_str() {
                Some("cov") => "EWCov",
                Some("beta") => "EWBeta",
                Some("corr" | "r2") => "EWCorr",
                Some("residual") => "EWResidual",
                _ => return Err(invalid("output")),
            };
            normalize_numbers(&mut params, &["half_life_s", "min_var", "min_w_sum"]);
            let mut thresholds = Map::new();
            if let Some(n) = params.remove("min_samples") && n.as_u64() != Some(10) {
                thresholds.insert("min_samples".into(), n);
            }
            for (key, default) in [("min_var", 1e-12), ("min_w_sum", 0.)] {
                if let Some(value) = params.remove(key) {
                    let Some(n) = value.as_f64().filter(|n| *n >= 0.) else { return Err(invalid(key)) };
                    if n != default && !(key == "min_var" && kind == "EWCov") {
                        thresholds.insert(key.into(), value);
                    }
                }
            }
            if params.get("half_life_s").and_then(Value::as_f64) == Some(300.) { params.remove("half_life_s"); }
            if params.get("demean") == Some(&Value::Bool(true)) { params.remove("demean"); }
            aliases.inputs(&mut params, &["x", "y", "clock"]);
            let moments = share("EWMoments", params)?;
            thresholds.insert("moments".into(), moments.to_string().into());
            let estimate = share(kind, thresholds)?;
            if output == "r2" {
                share("Expression", expression("s0 * s0", [estimate]))?.to_string()
            } else {
                estimate.to_string()
            }
        } else if name == "TradeImpactImpulse" {
            let metric = params.remove("metric").unwrap_or_else(|| "signed_power_notional".into());
            let ty = match metric.as_str() {
                Some("signed_power_notional") => "SignedPowerNotionalImpulse",
                Some("impact_bps") => "TradeImpactBpsImpulse",
                _ => return Err(invalid("metric")),
            };
            share(ty, params)?.to_string()
        } else {
            let key = match name {
                "BollingerBand" => "output",
                "CandleField" => "field",
                "MarketDataCounter" | "Aggregate" => "mode",
                _ => "attr",
            };
            let Some(Value::String(output)) = params.remove(key) else { return Err(invalid(key)) };
            let output = output.as_str();
            let (ty, output) = match (name, output) {
                ("CandleField", "open" | "high" | "low" | "close" | "volume") => ("Candle", output),
                ("MarketDataCounter", "packets" | "updates") => ("MarketDataCounts", output),
                ("Aggregate", "sum" | "delta" | "min" | "max" | "mean" | "first" | "last" | "count") =>
                    ("RunningStats", output),
                ("BlockchainAttr", "BlockNumber") => ("Blockchain", "block_number"),
                ("BlockchainAttr", "TransactionIndex") => ("Blockchain", "transaction_index"),
                ("BlockchainAttr", "LogIndex") => ("Blockchain", "log_index"),
                ("BlockchainAttr", "TransactionHash") => ("Blockchain", "transaction_hash"),
                ("BollingerBand", "middle" | "upper" | "lower" | "percent_b") => ("BollingerBands", output),
                ("TradeAttrImpulse", "side" | "price" | "quantity" | "signed_quantity") => ("Trade", output),
                ("AggressorTradeImpulse", "side" | "aggressor_key") => ("AggressorTrade", output),
                ("TradePacketAccumulatorImpulse" | "AggressorTradeImpulse",
                    "count" | "quantity" | "signed_quantity" | "average_price" | "notional" |
                    "buy_notional" | "sell_notional" | "min_price" | "max_price") => {
                    let ty = if name == "TradePacketAccumulatorImpulse" { "TradePacket" } else { "AggressorTrade" };
                    (ty, output)
                }
                _ => return Err(invalid(key)),
            };
            format!("{}.{output}", share(ty, params)?)
        };
        aliases.0.insert(id.to_string(), reference.into());
    }
    // Extensions can choose their own names for scalar and list inputs.
    for signal in signals.iter_mut() {
        if signal.signal_type.as_deref() == Some("ExternalScalar") { continue; }
        for value in signal.params.values_mut() {
            aliases.rewrite(value);
        }
    }
    if !overlaps.is_empty() {
        let mut duplicates = Vec::new();
        for (i, signal) in signals.iter().enumerate() {
            let Some(id) = &signal.id else { continue };
            if let Some(first) = overlaps.get_mut(id) {
                let index = *first.get_or_insert(i);
                if index == i { continue; }
                if signals[index] != *signal {
                    return Err(ConfigError::Validation(vec![ValidationError::new(
                        "signals", format!("conflicting signal id {id}"),
                    )]));
                }
                duplicates.push(i);
            }
        }
        for index in duplicates.into_iter().rev() { signals.remove(index); }
    }
    Ok(())
}

impl StrategyConfig {
    pub(crate) fn upgrade_signals(&mut self) -> Result<(), ConfigError> {
        let aliases = upgrade_signals(&mut self.signals)?;
        if !aliases.0.is_empty() {
            let renames = aliases.0.into_iter().map(|(id, new)| (SignalId::from(id), new)).collect();
            // The graph above already has its new input references.
            self.rename_signals(&renames, |_, _| false);
        }
        Ok(())
    }
}
