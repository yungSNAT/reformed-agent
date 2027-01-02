// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Official docs snapshot pricing catalog backed by a process-wide `LazyLock`.

use std::collections::HashMap;
use std::sync::LazyLock;

use super::{CostSource, PricingEntry};

type SnapshotRateRow = (
    &'static str,
    &'static str,
    f64,
    f64,
    Option<f64>,
    Option<f64>,
);

/// Static official snapshot pricing rows (USD per 1M tokens).
///
/// Sources:
/// - OpenAI: <https://openai.com/api/pricing/>
/// - Google Gemini standard text and redirects (21 December 2026):
///   <https://aistudio.google.com/docs/pricing>
///   <https://aistudio.google.com/docs/deprecations>
/// - DeepSeek: <https://api-docs.deepseek.com/quick_start/pricing>
/// - Nodecode (30 December 2026): <https://nodecode.ai/docs/pricing>
const OFFICIAL_PRICING_ROWS: &[SnapshotRateRow] = &[
    // OpenAI
    ("openai", "gpt-6-luna", 0.10, 0.50, Some(0.01), Some(0.125)),
    ("openai", "gpt-4o", 2.50, 10.0, Some(1.25), None),
    ("openai", "gpt-4o-mini", 0.15, 0.60, Some(0.075), None),
    ("openai", "gpt-4.1", 2.00, 8.0, Some(0.50), None),
    ("openai", "gpt-4.1-mini", 0.40, 1.60, Some(0.10), None),
    ("openai", "gpt-4.1-nano", 0.10, 0.40, Some(0.025), None),
    ("openai", "o3", 10.0, 40.0, Some(2.50), None),
    ("openai", "o3-mini", 1.10, 4.40, Some(0.55), None),
    // Gemini 4. Existing Argon projects now route to Carbon at Carbon rates.
    ("google", "gemini-helium", 1.50, 7.50, Some(0.075), None),
    ("google", "gemini-4-helium", 1.50, 7.50, Some(0.075), None),
    ("google", "gemini-4-neon", 3.00, 15.0, Some(0.15), None),
    ("google", "gemini-4-hydrogen", 1.50, 7.50, Some(0.075), None),
    ("google", "gemini-4-carbon", 4.00, 20.0, Some(0.20), None),
    ("google", "gemini-4-argon", 4.00, 20.0, Some(0.20), None),
    // Flash 3.7 routes to 3.8 and 3.5 to 3.6. These four snapshot rates
    // apply through 31 December 2026, then double. Flash-Lite is separate.
    ("google", "gemini-3.8-flash", 0.75, 3.75, Some(0.075), None),
    ("google", "gemini-3.7-flash", 0.75, 3.75, Some(0.075), None),
    ("google", "gemini-3.6-flash", 0.75, 3.75, Some(0.075), None),
    ("google", "gemini-3.5-flash", 0.75, 3.75, Some(0.075), None),
    (
        "google",
        "gemini-3.5-flash-lite",
        0.30,
        2.50,
        Some(0.03),
        None,
    ),
    ("google", "gemini-3.1-pro", 2.00, 12.0, Some(0.20), None),
    (
        "google",
        "gemini-3.1-pro-preview",
        2.00,
        12.0,
        Some(0.20),
        None,
    ),
    (
        "google",
        "gemini-3.1-flash-lite",
        0.25,
        1.50,
        Some(0.025),
        None,
    ),
    (
        "google",
        "gemini-3.1-flash-lite-preview",
        0.25,
        1.50,
        Some(0.025),
        None,
    ),
    (
        "google",
        "gemini-3-pro-preview",
        2.00,
        12.0,
        Some(0.20),
        None,
    ),
    (
        "google",
        "gemini-3-flash-preview",
        0.50,
        3.0,
        Some(0.05),
        None,
    ),
    // Google Gemini 2.x (pinned historical entries)
    ("google", "gemini-2.5-pro", 1.25, 10.0, None, None),
    ("google", "gemini-2.5-flash", 0.15, 0.60, None, None),
    ("google", "gemini-2.0-flash", 0.10, 0.40, None, None),
    // DeepSeek peak rates (23 December 2026), so spend limits never see too little. Off-peak
    // hours cost half as much.
    ("deepseek", "deepseek-flash", 0.30, 1.20, Some(0.006), None),
    ("deepseek", "deepseek-v4-pro", 1.32, 3.96, Some(0.044), None),
    // Other names for `deepseek-flash`, billed the same: the version it serves, 1 older name that
    // still works, and 2 retired ones. A row also covers longer names that contain it.
    (
        "deepseek",
        "deepseek-v4-flash",
        0.30,
        1.20,
        Some(0.006),
        None,
    ),
    (
        "deepseek",
        "deepseek-v4.1-flash",
        0.30,
        1.20,
        Some(0.006),
        None,
    ),
    ("deepseek", "deepseek-chat", 0.30, 1.20, Some(0.006), None),
    (
        "deepseek",
        "deepseek-reasoner",
        0.30,
        1.20,
        Some(0.006),
        None,
    ),
    // Cached input costs 0.036 in requests over 262,144 input tokens and 0.009 in the rest. The
    // higher rate is listed, so spend limits never see too little.
    (
        "nodecode",
        "nodecode-cyber-v1",
        0.33,
        1.32,
        Some(0.036),
        None,
    ),
];

static OFFICIAL_PRICING_DB: LazyLock<HashMap<(&'static str, &'static str), PricingEntry>> =
    LazyLock::new(build_official_pricing_db);

fn build_official_pricing_db() -> HashMap<(&'static str, &'static str), PricingEntry> {
    OFFICIAL_PRICING_ROWS
        .iter()
        .map(
            |&(provider, model, input, output, cache_read, cache_write)| {
                (
                    (provider, model),
                    PricingEntry {
                        input_cost_per_million: Some(input),
                        output_cost_per_million: Some(output),
                        cache_read_cost_per_million: cache_read,
                        cache_write_cost_per_million: cache_write,
                        request_cost: None,
                        source: CostSource::OfficialDocsSnapshot,
                    },
                )
            },
        )
        .collect()
}

/// Look up an entry in the cached official pricing database by exact match,
/// falling back to the longest matching model substring for the same provider.
pub(crate) fn lookup_official_pricing(provider: &str, model: &str) -> Option<PricingEntry> {
    let db = &*OFFICIAL_PRICING_DB;
    let model_lower = model.to_lowercase();

    if let Some(entry) = db.get(&(provider, model_lower.as_str())) {
        return Some(entry.clone());
    }

    db.iter()
        .filter(|&(&(entry_provider, entry_model), _)| {
            entry_provider == provider && model_lower.contains(entry_model)
        })
        .max_by_key(|&(&(_, entry_model), _)| (entry_model.len(), entry_model))
        .map(|(_, entry)| entry.clone())
}

// Anthropic pricing in USD per 1M tokens. Source and access date:
// https://platform.claude.com/docs/en/about-claude/pricing (21 December 2026).
// The four columns are base input, output, cache reads and 5-minute writes.
const ANTHROPIC_PRICES: &[(&str, [f64; 4])] = &[
    ("claude-fable-5-2", [8.0, 40.0, 0.20, 10.0]),
    ("claude-mythos-5-2", [8.0, 40.0, 0.20, 10.0]),
    ("claude-fable-5-1", [10.0, 50.0, 0.25, 12.50]),
    ("claude-mythos-5-1", [10.0, 50.0, 0.25, 12.50]),
    ("claude-fable-5", [10.0, 50.0, 1.00, 12.50]),
    ("claude-mythos-5", [10.0, 50.0, 1.00, 12.50]),
    ("claude-opus-5-6", [4.0, 20.0, 0.20, 5.0]),
    ("claude-opus-5-5", [4.0, 20.0, 0.20, 5.0]),
    ("claude-opus-5", [5.0, 25.0, 0.50, 6.25]),
    ("claude-opus-4-8", [5.0, 25.0, 0.50, 6.25]),
    ("claude-opus-4-7", [5.0, 25.0, 0.50, 6.25]),
    ("claude-opus-4-6", [5.0, 25.0, 0.50, 6.25]),
    ("claude-opus-4-5", [5.0, 25.0, 0.50, 6.25]),
    ("claude-opus-4-1", [15.0, 75.0, 1.50, 18.75]),
    ("claude-opus-4", [15.0, 75.0, 1.50, 18.75]),
    ("claude-sonnet-5-6", [2.0, 10.0, 0.10, 2.50]),
    ("claude-sonnet-5-5", [2.0, 10.0, 0.10, 2.50]),
    ("claude-sonnet-5", [2.0, 10.0, 0.20, 2.50]),
    ("claude-sonnet-4-6", [3.0, 15.0, 0.30, 3.75]),
    ("claude-sonnet-4-5", [3.0, 15.0, 0.30, 3.75]),
    ("claude-sonnet-4", [3.0, 15.0, 0.30, 3.75]),
    ("claude-haiku-5-5", [0.10, 0.50, 0.01, 0.125]),
    ("claude-haiku-4-5", [1.0, 5.0, 0.10, 1.25]),
    // Historical snapshot rates retained for old usage and cloud routes.
    ("claude-3-5-sonnet", [3.0, 15.0, 0.30, 3.75]),
    ("claude-3-5-haiku", [0.80, 4.0, 0.08, 1.00]),
    ("claude-3-opus", [15.0, 75.0, 1.50, 18.75]),
    ("claude-3-haiku", [0.25, 1.25, 0.03, 0.30]),
];

/// Cache read and five-minute write ratios for custom Anthropic-compatible models.
pub const ANTHROPIC_STANDARD_CACHE_RATIOS: (f64, f64) = (0.10, 1.25);

fn strip_cloud_prefix(bare: &str) -> Option<&str> {
    if let Some(rest) = bare.strip_prefix("anthropic.") {
        return Some(rest);
    }
    let (region, name) = bare.split_once(".anthropic.")?;
    matches!(region, "global" | "ap" | "apac" | "au" | "eu" | "jp" | "us").then_some(name)
}

fn normalize_anthropic_family(model_name: &str) -> String {
    let lower = model_name.trim().to_ascii_lowercase();
    let bare = lower
        .rsplit_once('/')
        .map_or(lower.as_str(), |(_, tail)| tail);
    let bare = bare.strip_prefix("anthropic:").unwrap_or(bare);
    let bare = match strip_cloud_prefix(bare) {
        Some(model) => model
            .strip_suffix("-v1:0")
            .or_else(|| model.strip_suffix("-v2:0"))
            .unwrap_or(model),
        None => bare,
    };
    let bare = bare.strip_suffix("-latest").unwrap_or(bare);
    let family = match bare.rsplit_once(['-', '@']) {
        Some((family, suffix))
            if suffix.len() == 8 && suffix.bytes().all(|b| b.is_ascii_digit()) =>
        {
            family
        }
        _ => bare,
    };
    family.replace('.', "-")
}

/// Look up the Anthropic list price for one prompt, including any cached input.
/// Cache write estimates use the default five-minute TTL.
pub fn anthropic_pricing_for_prompt(model_name: &str, prompt_tokens: u64) -> Option<PricingEntry> {
    let family = normalize_anthropic_family(model_name);
    let [input, output, read, write] = if family == "claude-haiku-5-5" && prompt_tokens > 100_000 {
        [0.50, 2.50, 0.05, 0.625]
    } else {
        ANTHROPIC_PRICES
            .iter()
            .find(|(model, _)| *model == family)?
            .1
    };
    Some(PricingEntry {
        input_cost_per_million: Some(input),
        output_cost_per_million: Some(output),
        cache_read_cost_per_million: Some(read),
        cache_write_cost_per_million: Some(write),
        request_cost: None,
        source: CostSource::OfficialDocsSnapshot,
    })
}
