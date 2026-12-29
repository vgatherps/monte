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

// serde_json::Map orders keys, including the ones in nested settings.
fn node_id(ty: &str, params: &Map<String, Value>) -> Result<SignalId, ConfigError> {
    let hash = Sha256::digest(serde_json::to_vec(params)?);
    let suffix = u64::from_be_bytes(hash[..8].try_into().unwrap());
    Ok(SignalId::from(format!("{ty}:{suffix:016x}")))
}

/// Replace saved entries in place and return the references for their readers.
pub fn upgrade_signals(signals: &mut Vec<SignalConfig>) -> Result<SignalAliases, ConfigError> {
    let mut aliases = SignalAliases::default();
    upgrade_legacy(signals, &mut aliases)?;
    Ok(aliases)
}

fn upgrade_legacy(signals: &mut Vec<SignalConfig>, aliases: &mut SignalAliases) -> Result<(), ConfigError> {
    let saved = signals.extract_if(.., |s| matches!(s.signal_type.as_deref(),
        Some("BlockchainAttr")
    )).collect::<Vec<_>>();
    if saved.is_empty() { return Ok(()); }
    let mut ids: HashSet<_> = signals.iter().chain(&saved).filter_map(|s| s.id.clone()).collect();
    let mut nodes = HashMap::new();
    for s in signals.iter() {
        if let (Some(ty), Some(id)) = (&s.signal_type, &s.id)
            && matches!(ty.as_str(),
                "Blockchain")
        {
            nodes.insert((ty.clone(), s.params.clone()), id.clone());
        }
    }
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
        let key = "attr";
        let Some(Value::String(output)) = params.remove(key) else { return Err(invalid(key)) };
        let output = output.as_str();
        let (ty, output) = match (name, output) {
            ("BlockchainAttr", "BlockNumber") => ("Blockchain", "block_number"),
            ("BlockchainAttr", "TransactionIndex") => ("Blockchain", "transaction_index"),
            ("BlockchainAttr", "LogIndex") => ("Blockchain", "log_index"),
            ("BlockchainAttr", "TransactionHash") => ("Blockchain", "transaction_hash"),
            _ => return Err(invalid(key)),
        };
        let reference = format!("{}.{output}", share(ty, params)?);
        aliases.0.insert(id.to_string(), reference.into());
    }
    // Extensions can choose their own names for scalar and list inputs.
    for signal in signals.iter_mut() {
        if signal.signal_type.as_deref() == Some("ExternalScalar") { continue; }
        for value in signal.params.values_mut() {
            aliases.rewrite(value);
        }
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
