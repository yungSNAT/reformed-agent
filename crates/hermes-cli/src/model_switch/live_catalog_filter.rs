// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashSet;

use serde_json::Value;

use super::provider_curated_models;

/// The smallest context window an agent turn is offered.
const MINIMUM_AGENT_CONTEXT: u64 = 64_000;

/// Providers ported from upstream catalogue plugins. Their listings send no
/// query, keep model ids exactly as listed, and Together's carries its
/// plugin's User-Agent.
pub(super) fn is_catalogue_plugin_provider(provider: &str) -> bool {
    matches!(provider, "coreweave" | "together" | "reka" | "bf16")
}

fn keep_catalog_row(provider: &str, row: &Value) -> bool {
    match provider {
        "together" => match row.get("type") {
            None | Some(Value::Null) => true,
            Some(kind) => matches!(kind.as_str(), Some("chat" | "")),
        },
        "reka" => reka_agent_capable(row),
        "trustedrouter" => !declares_no_tool_support(row),
        "nodecode" => nodecode_agent_model(row),
        _ => true,
    }
}

fn record_reka_reasoning(rows: &[Value]) {
    // Requests read each model's declared reasoning levels; reversed, so
    // a repeated id keeps its first row's levels, as upstream.
    for row in rows.iter().rev().filter(|row| reka_agent_capable(row)) {
        if let (Some(id), Some(levels)) = (
            row.get("id").and_then(Value::as_str),
            row.get("reasoning_efforts").and_then(Value::as_array),
        ) {
            let levels: Vec<&str> = levels.iter().filter_map(Value::as_str).collect();
            hermes_agent::provider_profiles::record_reka_reasoning_levels(id, &levels);
        }
    }
}

/// The model ids a `/models` payload (`{"data": [...]}` or a bare array) offers
/// `provider`'s picker, without repeats. Together keeps only chat models (a row
/// without a `type` counts as chat), Reka only models that can run an agent turn,
/// with its preferred models first, TrustedRouter leaves out models that declare
/// no tool support and also puts its bundled models first, and Nodecode keeps only
/// chat models with room for an agent turn. The catalogue plugin providers keep
/// ids exactly as listed; other providers' ids are trimmed and de-duplicated
/// ignoring case. A Reka listing also records each model's declared reasoning
/// levels for its requests.
pub(super) fn catalog_model_ids(provider: &str, payload: &Value) -> Vec<String> {
    let rows = match payload {
        Value::Array(rows) => rows.as_slice(),
        _ => payload
            .get("data")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default(),
    };
    let exact = is_catalogue_plugin_provider(provider);
    let mut models: Vec<String> = rows
        .iter()
        .filter(|row| keep_catalog_row(provider, row))
        .filter_map(|row| row.get("id").and_then(Value::as_str))
        .map(|id| if exact { id } else { id.trim() })
        .filter(|id| !id.is_empty())
        .map(ToString::to_string)
        .collect();
    if provider == "reka" {
        record_reka_reasoning(rows);
    }
    if matches!(provider, "reka" | "trustedrouter") {
        let preferred = provider_curated_models(provider);
        models.sort_by_key(|id| {
            preferred
                .iter()
                .position(|model| *model == id.as_str())
                .unwrap_or(preferred.len())
        });
    }
    let mut seen = HashSet::new();
    models.retain(|model| {
        seen.insert(if exact {
            model.clone()
        } else {
            model.to_ascii_lowercase()
        })
    });
    models
}

/// Whether a row lists its request parameters and `tools` is not one of them. An
/// agent turn always sends tools, so such a model could not run one.
fn declares_no_tool_support(row: &Value) -> bool {
    row.get("supported_parameters")
        .and_then(Value::as_array)
        .is_some_and(|parameters| !parameters.iter().any(|name| name == "tools"))
}

/// Nodecode lists its image model and a small classifier next to its agent model;
/// neither can run an agent turn.
fn nodecode_agent_model(row: &Value) -> bool {
    row.get("kind").and_then(Value::as_str) == Some("chat")
        && row
            .get("context_length")
            .and_then(Value::as_u64)
            .is_some_and(|context| context >= MINIMUM_AGENT_CONTEXT)
}

/// Upstream Reka plugin's `agent_capable`: an exact, well-formed id, not marked
/// unready, text output when outputs are listed, a whole-number context of at
/// least 64,000 tokens and declared tool support. A field the row leaves out
/// counts as undeclared, never as support.
fn reka_agent_capable(row: &Value) -> bool {
    let strings = |field: &str| -> Vec<&str> {
        row.get(field)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    };
    let well_formed_id = row.get("id").and_then(Value::as_str).is_some_and(|id| {
        (1..=128).contains(&id.chars().count())
            && id
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | ':' | '-'))
    });
    let outputs = strings("output_modalities");
    well_formed_id
        && row.get("is_ready") != Some(&Value::Bool(false))
        && (outputs.is_empty() || outputs.contains(&"text"))
        && row
            .get("context_length")
            .and_then(Value::as_u64)
            .is_some_and(|context| context >= MINIMUM_AGENT_CONTEXT)
        && strings("supported_features").contains(&"tools")
}
