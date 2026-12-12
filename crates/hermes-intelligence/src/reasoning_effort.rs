//! Reasoning effort selection for OpenAI-compatible providers.

use serde_json::Value;

/// Hermes's effort ladder, weakest first (upstream `agent/reasoning_effort.py`).
const EFFORT_LADDER: &[&str] = &[
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

/// Upstream `clamp_effort`: a supported or unrecognised level passes through; a
/// recognised level the wire lacks becomes the nearest weaker supported level
/// other than `none`, or the weakest one when nothing is weaker.
pub fn clamp_effort(effort: &str, supported: &[&str]) -> String {
    let requested = effort.trim().to_ascii_lowercase();
    let Some(requested_idx) = EFFORT_LADDER.iter().position(|l| *l == requested) else {
        return requested;
    };
    if supported.contains(&requested.as_str()) {
        return requested;
    }
    let rank = |level: &&str| EFFORT_LADDER.iter().position(|l| l == level);
    let candidates = supported.iter().filter(|level| **level != "none");
    candidates
        .clone()
        .filter(|level| rank(level).is_some_and(|idx| idx < requested_idx))
        .max_by_key(|level| rank(level))
        .or_else(|| candidates.min_by_key(|level| rank(level)))
        .map_or(requested, |level| (*level).to_string())
}

/// Pick the nearest lower enabled effort explicitly accepted for the rejected
/// chat parameter. Preserve the spelling advertised by the server.
pub fn lower_rejected_effort<'a>(
    requested: &str,
    field: &str,
    rejection: &'a Value,
) -> Option<&'a str> {
    if !matches!(field, "reasoning_effort" | "reasoning.effort") {
        return None;
    }
    let rank = EFFORT_LADDER.iter().position(|level| *level == requested)?;
    let lower = EFFORT_LADDER.get(1..rank)?;
    let param = rejection.get("param").filter(|param| !param.is_null());
    if param.is_some_and(|p| p != field) {
        return None;
    }
    let accepted: Vec<&str> = if let Some(list) = rejection.get("supported") {
        // vLLM supplies a typed parameter error and a JSON array.
        if param.is_none() || rejection["code"] != "unsupported_value" {
            return None;
        }
        list.as_array()?
            .iter()
            .map(Value::as_str)
            .collect::<Option<_>>()?
    } else {
        // llama.cpp quotes the rejected value before the accepted levels.
        let message = rejection["message"].as_str()?;
        let (prefix, levels) =
            message.split_once(" is not supported by the chat template, supported levels:")?;
        let refused = prefix.strip_prefix("reasoning_effort ")?;
        if refused.trim_matches(['"', '\'']) != requested {
            return None;
        }
        levels
            .trim_end_matches('.')
            .split(',')
            .map(str::trim)
            .collect()
    };
    let listed = |level: &str| {
        accepted
            .iter()
            .copied()
            .find(|v| v.eq_ignore_ascii_case(level))
    };
    if listed(requested).is_some() {
        return None;
    }
    lower.iter().rev().copied().find_map(listed)
}
