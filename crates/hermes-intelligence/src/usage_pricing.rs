// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Usage pricing — per-model pricing data, cost calculation, and formatting.
//!
//! Ported from `agent/usage_pricing.py`.

use serde::{Deserialize, Serialize};

mod catalog;
pub use catalog::{anthropic_pricing_for_prompt, ANTHROPIC_STANDARD_CACHE_RATIOS};

const GOOGLE_PROVIDER_ALIASES: &[&str] = &[
    "google",
    "gemini",
    "vertex",
    "google-gemini",
    "google-ai-studio",
    "google-vertex",
    "vertex-ai",
];

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// Canonical usage breakdown from a single API call.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CanonicalUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub request_count: u64,
}

impl CanonicalUsage {
    pub fn prompt_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    pub fn total_tokens(&self) -> u64 {
        self.prompt_tokens().saturating_add(self.output_tokens)
    }
}

/// Billing routing information.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BillingRoute {
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub billing_mode: BillingMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BillingMode {
    OfficialDocsSnapshot,
    ProviderModelsApi,
    SubscriptionIncluded,
    Unknown,
}

/// Per-model pricing entry (costs per 1M tokens).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricingEntry {
    pub input_cost_per_million: Option<f64>,
    pub output_cost_per_million: Option<f64>,
    pub cache_read_cost_per_million: Option<f64>,
    pub cache_write_cost_per_million: Option<f64>,
    pub request_cost: Option<f64>,
    pub source: CostSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CostSource {
    OfficialDocsSnapshot,
    ProviderModelsApi,
    UserOverride,
    None,
}

/// Result of a cost estimation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostResult {
    pub amount_usd: Option<f64>,
    pub status: CostStatus,
    pub source: CostSource,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CostStatus {
    Actual,
    Estimated,
    Included,
    Unknown,
}

// ---------------------------------------------------------------------------
// Core functions
// ---------------------------------------------------------------------------

fn infer_provider_from_model_prefix(model: &str) -> Option<(&'static str, &str)> {
    let (prefix, rest) = model.split_once('/')?;
    match prefix.to_ascii_lowercase().as_str() {
        "anthropic" => Some(("anthropic", rest)),
        "openai" => Some(("openai", rest)),
        "google" => Some(("google", rest)),
        _ => None,
    }
}

fn snapshot_provider_for(provider_name: &str, base_url: Option<&str>) -> Option<&'static str> {
    if provider_name == "anthropic" {
        return Some("anthropic");
    }
    if matches!(provider_name, "openai" | "openai-api") {
        return Some("openai");
    }
    if GOOGLE_PROVIDER_ALIASES.contains(&provider_name)
        || crate::anthropic_adapter::is_google_gemini_endpoint(base_url)
    {
        return Some("google");
    }
    None
}

fn resolve_snapshot_or_unknown_route(
    provider_name: String,
    model: String,
    base: String,
    raw_base_url: Option<&str>,
) -> BillingRoute {
    let (effective_provider, effective_model) = if provider_name.is_empty() && base.is_empty() {
        match infer_provider_from_model_prefix(&model) {
            Some((inferred, rest)) => (inferred.to_string(), rest.to_string()),
            None => (provider_name, model),
        }
    } else {
        (provider_name, model)
    };
    let bare = effective_model
        .rsplit_once('/')
        .map_or(effective_model.as_str(), |(_, tail)| tail)
        .to_string();
    if let Some(snapshot_provider) = snapshot_provider_for(&effective_provider, raw_base_url) {
        return BillingRoute {
            provider: snapshot_provider.into(),
            model: bare,
            base_url: base,
            billing_mode: BillingMode::OfficialDocsSnapshot,
        };
    }
    BillingRoute {
        provider: if effective_provider.is_empty() {
            "unknown".into()
        } else {
            effective_provider
        },
        model: bare,
        base_url: base,
        billing_mode: BillingMode::Unknown,
    }
}

/// Resolve billing route from model/provider/base_url.
pub fn resolve_billing_route(
    model_name: &str,
    provider: Option<&str>,
    base_url: Option<&str>,
) -> BillingRoute {
    let provider_name = provider.unwrap_or("").trim().to_lowercase();
    let base = base_url.unwrap_or("").trim().to_lowercase();
    let model = model_name.trim().to_string();

    if provider_name == "openai-codex" {
        return BillingRoute {
            provider: "openai-codex".into(),
            model,
            base_url: base,
            billing_mode: BillingMode::SubscriptionIncluded,
        };
    }
    if provider_name == "openrouter"
        || crate::anthropic_adapter::base_url_matches_domain(base_url, "openrouter.ai")
    {
        return BillingRoute {
            provider: "openrouter".into(),
            model,
            base_url: base,
            billing_mode: BillingMode::ProviderModelsApi,
        };
    }

    resolve_snapshot_or_unknown_route(provider_name, model, base, base_url)
}

/// Look up pricing for a model.
pub fn get_pricing_entry(
    model_name: &str,
    provider: Option<&str>,
    base_url: Option<&str>,
) -> Option<PricingEntry> {
    let route = resolve_billing_route(model_name, provider, base_url);

    if route.billing_mode == BillingMode::SubscriptionIncluded {
        return Some(PricingEntry {
            input_cost_per_million: Some(0.0),
            output_cost_per_million: Some(0.0),
            cache_read_cost_per_million: Some(0.0),
            cache_write_cost_per_million: Some(0.0),
            request_cost: None,
            source: CostSource::None,
        });
    }

    if route.provider == "anthropic" {
        return anthropic_pricing_for_prompt(&route.model, 0);
    }

    catalog::lookup_official_pricing(&route.provider, &route.model)
}

/// Calculate cost for given usage.
pub fn calculate_cost(
    model_name: &str,
    usage: &CanonicalUsage,
    provider: Option<&str>,
    base_url: Option<&str>,
) -> CostResult {
    let route = resolve_billing_route(model_name, provider, base_url);

    if route.billing_mode == BillingMode::SubscriptionIncluded {
        return CostResult {
            amount_usd: Some(0.0),
            status: CostStatus::Included,
            source: CostSource::None,
            label: "included".into(),
        };
    }

    let entry = if route.provider == "anthropic" {
        anthropic_pricing_for_prompt(&route.model, usage.prompt_tokens())
    } else {
        get_pricing_entry(model_name, provider, base_url)
    };
    let entry = match entry {
        Some(e) => e,
        None => {
            return CostResult {
                amount_usd: None,
                status: CostStatus::Unknown,
                source: CostSource::None,
                label: "n/a".into(),
            }
        }
    };

    calculate_cost_for_entry(&entry, usage)
}

fn calculate_cost_for_entry(entry: &PricingEntry, usage: &CanonicalUsage) -> CostResult {
    let million = 1_000_000.0_f64;
    let mut amount = 0.0_f64;

    if let Some(input_cost) = entry.input_cost_per_million {
        amount += (usage.input_tokens as f64) * input_cost / million;
    }
    if let Some(output_cost) = entry.output_cost_per_million {
        amount += (usage.output_tokens as f64) * output_cost / million;
    }
    if usage.cache_read_tokens > 0 && entry.cache_read_cost_per_million.is_none() {
        return CostResult {
            amount_usd: None,
            status: CostStatus::Unknown,
            source: CostSource::None,
            label: "n/a".into(),
        };
    }
    if usage.cache_write_tokens > 0 && entry.cache_write_cost_per_million.is_none() {
        return CostResult {
            amount_usd: None,
            status: CostStatus::Unknown,
            source: CostSource::None,
            label: "n/a".into(),
        };
    }
    if let Some(cache_read_cost) = entry.cache_read_cost_per_million {
        amount += (usage.cache_read_tokens as f64) * cache_read_cost / million;
    }
    if let Some(cache_write_cost) = entry.cache_write_cost_per_million {
        amount += (usage.cache_write_tokens as f64) * cache_write_cost / million;
    }
    if let Some(request_cost) = entry.request_cost {
        amount += (usage.request_count as f64) * request_cost;
    }

    CostResult {
        amount_usd: Some(amount),
        status: CostStatus::Estimated,
        source: entry.source.clone(),
        label: format_cost(amount),
    }
}

/// Format a cost in USD for human display.
pub fn format_cost(usd: f64) -> String {
    if usd == 0.0 {
        "included".to_string()
    } else if usd < 0.01 {
        format!("~${:.4}", usd)
    } else {
        format!("~${:.2}", usd)
    }
}

/// Check whether we have pricing data for a model+route.
pub fn has_known_pricing(model_name: &str, provider: Option<&str>, base_url: Option<&str>) -> bool {
    let route = resolve_billing_route(model_name, provider, base_url);
    if route.billing_mode == BillingMode::SubscriptionIncluded {
        return true;
    }
    get_pricing_entry(model_name, provider, base_url).is_some()
}

/// Backward-compatible thin wrapper returning input/output pricing.
pub fn get_pricing(model_name: &str, provider: Option<&str>, base_url: Option<&str>) -> (f64, f64) {
    match get_pricing_entry(model_name, provider, base_url) {
        Some(entry) => (
            entry.input_cost_per_million.unwrap_or(0.0),
            entry.output_cost_per_million.unwrap_or(0.0),
        ),
        None => (0.0, 0.0),
    }
}

/// Format a token count compactly (e.g. 1.5K, 2.3M).
pub fn format_token_count_compact(value: u64) -> String {
    if value < 1_000 {
        return value.to_string();
    }
    if value >= 1_000_000_000 {
        return format!("{:.1}B", value as f64 / 1_000_000_000.0);
    }
    if value >= 1_000_000 {
        return format!("{:.1}M", value as f64 / 1_000_000.0);
    }
    let scaled = value as f64 / 1_000.0;
    if scaled < 10.0 {
        format!("{:.2}K", scaled)
    } else if scaled < 100.0 {
        format!("{:.1}K", scaled)
    } else {
        format!("{:.0}K", scaled)
    }
}

/// Format a duration compactly.
pub fn format_duration_compact(seconds: f64) -> String {
    if seconds < 60.0 {
        format!("{:.0}s", seconds)
    } else if seconds < 3600.0 {
        format!("{:.0}m", seconds / 60.0)
    } else if seconds < 86400.0 {
        let hours = (seconds / 3600.0) as u32;
        let remaining_min = ((seconds % 3600.0) / 60.0) as u32;
        if remaining_min > 0 {
            format!("{}h {}m", hours, remaining_min)
        } else {
            format!("{}h", hours)
        }
    } else {
        format!("{:.1}d", seconds / 86400.0)
    }
}

// ---------------------------------------------------------------------------
// Normalize raw API usage
// ---------------------------------------------------------------------------

/// Normalize raw API response usage into canonical token buckets.
pub fn normalize_usage(
    raw_usage: &serde_json::Value,
    provider: Option<&str>,
    api_mode: Option<&str>,
) -> CanonicalUsage {
    let provider_name = provider.unwrap_or("").trim().to_lowercase();
    let mode = api_mode.unwrap_or("").trim().to_lowercase();

    let get_u64 = |obj: &serde_json::Value, key: &str| -> u64 {
        obj.get(key).and_then(|v| v.as_u64()).unwrap_or(0)
    };

    if mode == "anthropic_messages" || provider_name == "anthropic" {
        let input_tokens = get_u64(raw_usage, "input_tokens");
        let output_tokens = get_u64(raw_usage, "output_tokens");
        let cache_read = get_u64(raw_usage, "cache_read_input_tokens");
        let cache_write = get_u64(raw_usage, "cache_creation_input_tokens");
        return CanonicalUsage {
            input_tokens,
            output_tokens,
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
            reasoning_tokens: 0,
            request_count: 1,
        };
    }

    if mode == "codex_responses" {
        let input_total = get_u64(raw_usage, "input_tokens");
        let output_tokens = get_u64(raw_usage, "output_tokens");
        let details = raw_usage.get("input_tokens_details");
        let cache_read = details
            .and_then(|d| d.get("cached_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let cache_write = details
            .and_then(|d| d.get("cache_creation_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        return CanonicalUsage {
            input_tokens: input_total
                .saturating_sub(cache_read)
                .saturating_sub(cache_write),
            output_tokens,
            cache_read_tokens: cache_read,
            cache_write_tokens: cache_write,
            reasoning_tokens: 0,
            request_count: 1,
        };
    }

    // OpenAI Chat Completions (default)
    let prompt_total = get_u64(raw_usage, "prompt_tokens");
    let completion_tokens = get_u64(raw_usage, "completion_tokens");
    let details = raw_usage.get("prompt_tokens_details");
    let mut cache_read = details
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if cache_read == 0 {
        cache_read = get_u64(raw_usage, "cache_read_input_tokens");
    }
    let mut cache_write = details
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if cache_write == 0 {
        cache_write = get_u64(raw_usage, "cache_creation_input_tokens");
    }

    let reasoning_tokens = raw_usage
        .get("output_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    CanonicalUsage {
        input_tokens: prompt_total
            .saturating_sub(cache_read)
            .saturating_sub(cache_write),
        output_tokens: completion_tokens,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        reasoning_tokens,
        request_count: 1,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
