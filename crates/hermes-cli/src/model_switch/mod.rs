// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashSet;

use hermes_config::{GatewayConfig, LlmProviderConfig, StaleAuxiliaryAssignment};
use hermes_core::AgentError;
use hermes_intelligence::models_dev::{default_client, ModelsDevClient};

use crate::providers::{canonical_provider_id, provider_capability_for};

mod catalog_cache;
mod curated_models;
mod descriptions;
mod live_catalog;
mod live_catalog_filter;
mod provider_meta;
mod strategy;

pub use catalog_cache::{
    cached_provider_catalog_status, clear_provider_catalog_cache, CatalogCacheStatus,
    ProviderCatalogEntry,
};
pub use curated_models::{GEMINI_SETUP_DEFAULT_MODEL, VERTEX_SETUP_DEFAULT_MODEL};
pub use descriptions::provider_picker_description;
pub(crate) use live_catalog::local_base_url_refusal;

use catalog_cache::{load_provider_catalog_cache, persist_provider_catalog_cache};
use curated_models::CURATED_PROVIDER_MODELS;
use live_catalog::{fetch_openai_compatible_live_models, is_safe_configured_catalog_base_url};
use provider_meta::{catalog_strategy, CatalogStrategy};
use strategy::compute_provider_catalog;

#[cfg(test)]
use catalog_cache::{provider_catalog_cache_path, provider_catalog_signature_path};
#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
use catalog_cache::{
    sign_cache_payload, ProviderCatalogCacheRecord, PROVIDER_CATALOG_CACHE_VERSION,
};
#[cfg(test)]
use live_catalog::{
    openai_compatible_catalog_credentials, openai_compatible_models_url,
    resolve_huggingface_catalog_endpoint_and_token, resolve_nous_catalog_endpoint_and_token,
};
#[cfg(test)]
use provider_meta::{DIRECT_CATALOGS, LOCAL_SERVERS, NOUS_DEFAULT_INFERENCE_BASE_URL};

pub const MOA_PROVIDER: &str = "moa";
pub const MOA_DEFAULT_PRESET: &str = "default";

fn catalog_provider_slug(provider: &str) -> String {
    let canonical = canonical_provider_id(provider);
    if canonical == "nous-api" {
        "nous".to_string()
    } else {
        canonical
    }
}

pub fn normalize_provider_model_for_providers<S: AsRef<str>>(
    input: &str,
    configured_providers: &[S],
    explicit_provider: Option<&str>,
) -> Result<String, AgentError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(AgentError::Config("Model cannot be empty".to_string()));
    }
    if trimmed.eq_ignore_ascii_case("list") || trimmed.eq_ignore_ascii_case("ls") {
        return Err(AgentError::Config(
            "`reformed model list` is not a model setter. Run `reformed model` to list providers."
                .to_string(),
        ));
    }
    let has_provider_prefix = hermes_core::providers::split_qualified_provider_model(
        trimmed,
        configured_providers,
        explicit_provider,
    )
    .is_some();
    let canonical_provider = canonical_provider_id(trimmed);
    if !has_provider_prefix
        && curated_provider_slugs().iter().any(|provider| {
            provider.eq_ignore_ascii_case(trimmed)
                || provider.eq_ignore_ascii_case(canonical_provider.as_str())
        })
    {
        return Err(AgentError::Config(format!(
            "`{trimmed}` is a provider, not a model. Use `{canonical_provider}:<model-id>`."
        )));
    }
    Ok(if has_provider_prefix {
        trimmed.to_string()
    } else {
        format!("openai:{trimmed}")
    })
}

pub fn normalize_provider_model(input: &str) -> Result<String, AgentError> {
    normalize_provider_model_for_providers(input, &[] as &[&str], None)
}

pub fn provider_slug_from_provider_model(provider_model: &str) -> &str {
    provider_model
        .split_once(':')
        .map(|(provider, _)| provider.trim())
        .filter(|provider| !provider.is_empty())
        .unwrap_or("openai")
}

pub fn format_stale_auxiliary_warning(
    main_provider: &str,
    stale: &[StaleAuxiliaryAssignment],
) -> Option<String> {
    if stale.is_empty() {
        return None;
    }
    let slots = stale
        .iter()
        .map(|entry| {
            let model = entry.model.trim();
            if model.is_empty() {
                format!("{}={}", entry.task, entry.provider)
            } else {
                format!("{}={}/{}", entry.task, entry.provider, model)
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let plural = if stale.len() == 1 { "" } else { "s" };
    Some(format!(
        "Warning: {} auxiliary task{} ({}) still run on providers other than main '{}'. They will not follow this model switch. Reset with `reformed config set auxiliary.<task>.provider auto`.",
        stale.len(),
        plural,
        slots,
        main_provider
    ))
}

pub fn curated_provider_slugs() -> Vec<&'static str> {
    CURATED_PROVIDER_MODELS
        .iter()
        .map(|(provider, _)| *provider)
        .collect()
}

pub fn is_models_dev_preferred_provider(provider: &str) -> bool {
    provider_capability_for(provider).is_some_and(|cap| cap.models_dev_merged)
}

pub(super) fn push_unique_models<I: IntoIterator<Item = String>>(
    seen: &mut HashSet<String>,
    merged: &mut Vec<String>,
    models: I,
) {
    for model in models {
        if seen.insert(model.to_ascii_lowercase()) {
            merged.push(model);
        }
    }
}

pub(super) fn merge_unique_models<I: IntoIterator<Item = String>>(
    primary: I,
    curated: &[&str],
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    push_unique_models(&mut seen, &mut merged, primary);
    push_unique_models(
        &mut seen,
        &mut merged,
        curated.iter().map(|model| (*model).to_string()),
    );
    merged
}

pub fn merge_with_models_dev(models_dev: &[String], curated: &[&str]) -> Vec<String> {
    merge_unique_models(models_dev.iter().cloned(), curated)
}

pub fn provider_curated_models(provider: &str) -> &'static [&'static str] {
    let normalized = catalog_provider_slug(provider);
    CURATED_PROVIDER_MODELS
        .iter()
        .find(|(slug, _)| slug.eq_ignore_ascii_case(&normalized))
        .map_or(&[], |(_, models)| models)
}

pub(crate) fn configured_llm_provider<'a>(
    config: &'a GatewayConfig,
    provider: &str,
) -> Option<(&'a String, &'a LlmProviderConfig)> {
    let trimmed = provider.trim();
    if trimmed.is_empty() {
        return None;
    }
    config.llm_providers.get_key_value(trimmed).or_else(|| {
        config
            .llm_providers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(trimmed))
    })
}

fn dedup_model_ids(models: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for model in models {
        let trimmed = model.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn resolve_configured_api_key(provider: &LlmProviderConfig) -> Option<String> {
    if let Some(env_name) = provider
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(value) = std::env::var(env_name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            return Some(value);
        }
    }
    let raw = provider.api_key.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(env_name) = raw.strip_prefix("${").and_then(|v| v.strip_suffix('}')) {
        return std::env::var(env_name.trim())
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty());
    }
    Some(raw.to_string())
}

pub fn provider_slugs_for_config(config: &GatewayConfig) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut providers = Vec::new();
    push_unique_models(
        &mut seen,
        &mut providers,
        curated_provider_slugs().into_iter().map(str::to_string),
    );
    let mut configured: Vec<String> = config
        .llm_providers
        .keys()
        .map(|provider| provider.trim().to_string())
        .filter(|provider| !provider.is_empty())
        .collect();
    configured.sort_by_key(|provider| provider.to_ascii_lowercase());
    push_unique_models(&mut seen, &mut providers, configured);
    providers
}

async fn provider_model_ids_for_config_with_probe<F, Fut>(
    provider: &str,
    config: &GatewayConfig,
    probe: F,
) -> Vec<String>
where
    F: FnOnce(String, String, Option<String>) -> Fut,
    Fut: std::future::Future<Output = Vec<String>>,
{
    let catalog_provider = catalog_provider_slug(provider);
    let configured = configured_llm_provider(config, provider)
        .or_else(|| configured_llm_provider(config, &catalog_provider))
        .map(|(_, cfg)| cfg);
    if let Some(provider_cfg) = configured {
        let configured_models = dedup_model_ids(provider_cfg.models.clone());
        if !provider_cfg.discover_models && !configured_models.is_empty() {
            return configured_models;
        }
        if let Some(base_url) = provider_cfg.base_url.as_deref().filter(|v| !v.is_empty()) {
            let api_key = resolve_configured_api_key(provider_cfg);
            let should_probe = provider_cfg.discover_models
                && (api_key.is_some() || configured_models.is_empty())
                && is_safe_configured_catalog_base_url(&catalog_provider, base_url);
            if should_probe {
                let live = probe(catalog_provider.clone(), base_url.to_string(), api_key).await;
                if !live.is_empty() {
                    let curated = provider_curated_models(&catalog_provider);
                    return if curated.is_empty() {
                        live
                    } else {
                        merge_provider_live_models(&catalog_provider, live, curated)
                    };
                }
            }
        }
        if !configured_models.is_empty() {
            return configured_models;
        }
    }
    provider_model_ids(provider).await
}

pub async fn provider_model_ids_for_config(provider: &str, config: &GatewayConfig) -> Vec<String> {
    provider_model_ids_for_config_with_probe(
        provider,
        config,
        |catalog_provider, base_url, api_key| async move {
            fetch_openai_compatible_live_models(&catalog_provider, &base_url, api_key.as_deref())
                .await
        },
    )
    .await
}

pub async fn provider_catalog_entries_for_config(
    config: &GatewayConfig,
) -> Vec<ProviderCatalogEntry> {
    let mut entries = Vec::new();
    for provider in provider_slugs_for_config(config) {
        let models = provider_model_ids_for_config(&provider, config).await;
        if !models.is_empty() {
            let total_models = models.len();
            entries.push(ProviderCatalogEntry {
                provider,
                models,
                total_models,
            });
        }
    }
    entries
}

pub async fn provider_model_ids_with_client(
    provider: &str,
    client: &ModelsDevClient,
) -> Vec<String> {
    let catalog_provider = catalog_provider_slug(provider);
    if !curated_provider_slugs()
        .iter()
        .any(|slug| slug.eq_ignore_ascii_case(&catalog_provider))
    {
        return Vec::new();
    }
    let curated = provider_curated_models(&catalog_provider);
    if catalog_strategy(&catalog_provider) == CatalogStrategy::MoaStatic {
        return curated.iter().map(|model| (*model).to_string()).collect();
    }
    if let Some(cached) = load_provider_catalog_cache(&catalog_provider) {
        if !cached.is_empty() {
            return cached;
        }
    }
    let computed = compute_provider_catalog(&catalog_provider, curated, client).await;
    persist_provider_catalog_cache(&catalog_provider, &computed);
    computed
}

pub async fn provider_model_ids(provider: &str) -> Vec<String> {
    provider_model_ids_with_client(provider, default_client()).await
}

pub async fn provider_catalog_entries(providers: &[&str]) -> Vec<ProviderCatalogEntry> {
    let client = default_client();
    let mut entries = Vec::new();
    for provider in providers {
        let models = provider_model_ids_with_client(provider, client).await;
        if !models.is_empty() {
            let total_models = models.len();
            entries.push(ProviderCatalogEntry {
                provider: (*provider).to_string(),
                models,
                total_models,
            });
        }
    }
    entries
}

/// Upstream's Reka plugin adopts a good listing as its whole model list, so a
/// model Reka or TrustedRouter stops listing is not offered; other providers merge the listing
/// with their curated models.
pub(super) fn merge_provider_live_models(
    provider: &str,
    live: Vec<String>,
    curated: &[&str],
) -> Vec<String> {
    if matches!(provider, "reka" | "trustedrouter") && !live.is_empty() {
        return live;
    }
    merge_live_and_curated_models(live, curated)
}

fn merge_live_and_curated_models(live: Vec<String>, curated: &[&str]) -> Vec<String> {
    merge_unique_models(live, curated)
}

#[cfg(test)]
mod tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "../model_switch_coverage_gen.rs"]
mod coverage_gen_model_switch;
