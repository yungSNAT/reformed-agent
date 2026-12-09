//! Authoritative shared model-capability and provider-specific reasoning registry (`V1-2`).
//!
//! Distinguishes canonical model identifiers and aliases, provider availability,
//! context and output limits, provider-family `reasoning_efforts`, modalities,
//! tool capabilities and verified versus unverified metadata. Presence in this
//! registry never implies availability on every provider.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Whether a catalog entry's limits and capabilities have been verified directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataStatus {
    Verified,
    Unverified,
}

/// Input modality supported by a model entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Modality {
    Text,
    Image,
    Audio,
    Pdf,
}

/// Authoritative capability record for one model family/identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelCapabilityEntry {
    pub canonical_id: &'static str,
    pub aliases: &'static [&'static str],
    pub providers: &'static [&'static str],
    pub context_window_tokens: u64,
    pub max_output_tokens: u64,
    pub supported_reasoning_efforts: &'static [&'static str],
    pub modalities: &'static [Modality],
    pub supports_tools: bool,
    pub metadata_status: MetadataStatus,
}

/// Validation error when checking provider-specific `reasoning_efforts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReasoningEffortError {
    UnknownModel {
        model: String,
    },
    UnavailableOnProvider {
        model: String,
        provider: String,
        available_providers: &'static [&'static str],
    },
    UnsupportedEffort {
        model: String,
        effort: String,
        supported: &'static [&'static str],
    },
}

impl fmt::Display for ReasoningEffortError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownModel { model } => {
                write!(f, "model '{model}' is not in the capability registry")
            }
            Self::UnavailableOnProvider {
                model,
                provider,
                available_providers,
            } => write!(
                f,
                "model '{model}' is not available on provider '{provider}' (available on: {})",
                available_providers.join(", ")
            ),
            Self::UnsupportedEffort {
                model,
                effort,
                supported,
            } => write!(
                f,
                "reasoning effort '{effort}' is not supported by '{model}' (supported: {})",
                supported.join(", ")
            ),
        }
    }
}

impl std::error::Error for ReasoningEffortError {}

const GPT_EFFORTS: &[&str] = &["none", "low", "medium", "high", "xhigh"];
const CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "max"];
const GEMINI_EFFORTS: &[&str] = &["minimal", "low", "medium", "high"];
const QWEN_EFFORTS: &[&str] = &["off", "on"];
const TEXT_ONLY: &[Modality] = &[Modality::Text];
const TEXT_IMAGE: &[Modality] = &[Modality::Text, Modality::Image];
const TEXT_IMAGE_PDF: &[Modality] = &[Modality::Text, Modality::Image, Modality::Pdf];
const TEXT_IMAGE_AUDIO_PDF: &[Modality] = &[
    Modality::Text,
    Modality::Image,
    Modality::Audio,
    Modality::Pdf,
];

macro_rules! entry {
    ($id:expr, $al:expr, $prov:expr, $ctx:expr, $out:expr, $eff:expr, $mod:expr, $tools:expr, $st:expr) => {
        ModelCapabilityEntry {
            canonical_id: $id,
            aliases: $al,
            providers: $prov,
            context_window_tokens: $ctx,
            max_output_tokens: $out,
            supported_reasoning_efforts: $eff,
            modalities: $mod,
            supports_tools: $tools,
            metadata_status: $st,
        }
    };
}

/// Shared capability registry across provider routing, config validation, CLI and desktop.
pub const MODEL_CAPABILITIES: &[ModelCapabilityEntry] = &[
    entry!(
        "gpt-5.4",
        &["gpt-5.4-latest"],
        &["openai", "openai-codex", "openrouter"],
        400_000,
        128_000,
        GPT_EFFORTS,
        TEXT_IMAGE_PDF,
        true,
        MetadataStatus::Verified
    ),
    entry!(
        "gpt-5.4-mini",
        &["gpt-5-mini"],
        &["openai", "openai-codex", "openrouter"],
        400_000,
        128_000,
        GPT_EFFORTS,
        TEXT_IMAGE,
        true,
        MetadataStatus::Verified
    ),
    entry!(
        "claude-opus-4-6",
        &["claude-opus-4.6"],
        &["anthropic", "bedrock", "vertex", "openrouter"],
        1_000_000,
        128_000,
        CLAUDE_EFFORTS,
        TEXT_IMAGE_PDF,
        true,
        MetadataStatus::Verified
    ),
    entry!(
        "claude-sonnet-4-6",
        &["claude-sonnet-4.6"],
        &["anthropic", "bedrock", "vertex", "openrouter"],
        1_000_000,
        64_000,
        CLAUDE_EFFORTS,
        TEXT_IMAGE_PDF,
        true,
        MetadataStatus::Verified
    ),
    entry!(
        "gemini-2.5-pro",
        &["gemini-2.5-pro-latest"],
        &["gemini", "vertex", "openrouter"],
        1_048_576,
        65_536,
        GEMINI_EFFORTS,
        TEXT_IMAGE_AUDIO_PDF,
        true,
        MetadataStatus::Verified
    ),
    entry!(
        "qwen3-235b-a22b",
        &["qwen3-235b"],
        &["qwen", "openrouter", "ollama", "vllm"],
        131_072,
        32_768,
        QWEN_EFFORTS,
        TEXT_ONLY,
        true,
        MetadataStatus::Unverified
    ),
];

/// Strips an optional `provider/` prefix and trims whitespace.
fn normalize_model_key(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.rsplit_once('/').map_or(trimmed, |(_, id)| id)
}

/// Looks up a model entry by canonical identifier or alias (case-insensitive).
#[must_use]
pub fn lookup_model_capability(model_id_or_alias: &str) -> Option<&'static ModelCapabilityEntry> {
    let key = normalize_model_key(model_id_or_alias);
    MODEL_CAPABILITIES.iter().find(|e| {
        e.canonical_id.eq_ignore_ascii_case(key)
            || e.aliases.iter().any(|a| a.eq_ignore_ascii_case(key))
    })
}

/// Returns whether `model_id_or_alias` is explicitly listed as available on `provider`.
#[must_use]
pub fn is_model_available_on_provider(model_id_or_alias: &str, provider: &str) -> bool {
    let prov = provider.trim();
    lookup_model_capability(model_id_or_alias)
        .is_some_and(|e| e.providers.iter().any(|p| p.eq_ignore_ascii_case(prov)))
}

/// Validates `effort` against the model's provider-specific supported reasoning scale.
pub fn validate_reasoning_effort(
    model_id_or_alias: &str,
    provider: &str,
    effort: &str,
) -> Result<&'static ModelCapabilityEntry, ReasoningEffortError> {
    let entry = lookup_model_capability(model_id_or_alias).ok_or_else(|| {
        ReasoningEffortError::UnknownModel {
            model: model_id_or_alias.trim().to_string(),
        }
    })?;
    let prov = provider.trim();
    if !entry.providers.iter().any(|p| p.eq_ignore_ascii_case(prov)) {
        return Err(ReasoningEffortError::UnavailableOnProvider {
            model: entry.canonical_id.to_string(),
            provider: prov.to_string(),
            available_providers: entry.providers,
        });
    }
    let eff = effort.trim();
    if !entry
        .supported_reasoning_efforts
        .iter()
        .any(|s| s.eq_ignore_ascii_case(eff))
    {
        return Err(ReasoningEffortError::UnsupportedEffort {
            model: entry.canonical_id.to_string(),
            effort: eff.to_string(),
            supported: entry.supported_reasoning_efforts,
        });
    }
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_canonical_aliases_prefixes_and_provider_availability() {
        let e = lookup_model_capability("anthropic/claude-opus-4.6").expect("alias");
        assert_eq!(e.canonical_id, "claude-opus-4-6");
        assert_eq!(e.metadata_status, MetadataStatus::Verified);
        assert!(is_model_available_on_provider(
            "claude-opus-4-6",
            "anthropic"
        ));
        assert!(!is_model_available_on_provider("claude-opus-4-6", "openai"));
        assert!(!is_model_available_on_provider("nonexistent", "openai"));

        let q = lookup_model_capability("qwen3-235b").expect("qwen alias");
        assert_eq!(q.metadata_status, MetadataStatus::Unverified);
    }

    #[test]
    fn enforces_provider_specific_reasoning_efforts_and_formats_errors() {
        assert!(validate_reasoning_effort("gpt-5.4", "openai", "xhigh").is_ok());
        assert!(validate_reasoning_effort("claude-sonnet-4-6", "anthropic", "max").is_ok());
        assert!(validate_reasoning_effort("gemini-2.5-pro", "gemini", "minimal").is_ok());
        assert!(validate_reasoning_effort("qwen3-235b-a22b", "qwen", "on").is_ok());

        // Cross-family effort rejected (Claude does not accept Gemini's "minimal" or GPT's "xhigh").
        let e_eff = validate_reasoning_effort("claude-opus-4-6", "anthropic", "xhigh")
            .expect_err("xhigh invalid on claude");
        assert!(matches!(
            e_eff,
            ReasoningEffortError::UnsupportedEffort { .. }
        ));
        assert!(e_eff.to_string().contains("supported:"));

        let e_prov = validate_reasoning_effort("gemini-2.5-pro", "openai", "high")
            .expect_err("gemini not on openai");
        assert!(matches!(
            e_prov,
            ReasoningEffortError::UnavailableOnProvider { .. }
        ));
        assert!(e_prov.to_string().contains("available on:"));

        let e_unk = validate_reasoning_effort("unknown-model", "openai", "high")
            .expect_err("unknown model");
        assert!(matches!(e_unk, ReasoningEffortError::UnknownModel { .. }));
        assert!(e_unk.to_string().contains("not in the capability registry"));
    }
}
