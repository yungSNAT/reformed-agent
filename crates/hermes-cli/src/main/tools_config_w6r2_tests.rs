use super::{provider_listing_line, provider_picker_description};
use hermes_cli::model_switch::{CatalogCacheStatus, ProviderCatalogEntry};
use hermes_cli::providers::ProviderCapability;

fn entry(models: &[&str], total_models: usize) -> ProviderCatalogEntry {
    ProviderCatalogEntry {
        provider: "openrouter".to_string(),
        models: models.iter().map(|m| m.to_string()).collect(),
        total_models,
    }
}

fn capability(oauth: bool, models_dev: bool, managed_tools: bool) -> ProviderCapability {
    ProviderCapability {
        id: "openrouter".to_string(),
        oauth_supported: oauth,
        models_dev_merged: models_dev,
        managed_tools_supported: managed_tools,
    }
}

fn cache(verified: bool, age_secs: Option<u64>) -> Option<CatalogCacheStatus> {
    Some(CatalogCacheStatus { verified, age_secs })
}

fn expected(tail: &str) -> String {
    format!(
        "  {:<18} - {} - {tail}",
        "openrouter",
        provider_picker_description("openrouter")
    )
}

#[test]
fn listing_line_counts_models_beyond_the_preview() {
    let line = provider_listing_line(&entry(&["a", "b"], 5), None, None);
    assert_eq!(line, expected("a, b (+3 more)"));

    let line = provider_listing_line(&entry(&["a", "b"], 2), None, None);
    assert_eq!(line, expected("a, b"));
}

#[test]
fn listing_line_tags_every_capability_in_order() {
    let tag = |cap| provider_listing_line(&entry(&["a"], 1), Some(cap), None);
    assert_eq!(
        tag(capability(true, true, true)),
        expected("a [oauth, models.dev, managed-tools]")
    );
    assert_eq!(
        tag(capability(false, true, false)),
        expected("a [models.dev]")
    );
    assert_eq!(tag(capability(false, false, false)), expected("a"));
}

#[test]
fn listing_line_reports_cache_provenance() {
    let tag = |status| provider_listing_line(&entry(&["a"], 1), None, status);
    assert_eq!(tag(cache(false, Some(5))), expected("a [cache-unverified]"));
    assert_eq!(
        tag(cache(true, Some(59))),
        expected("a [signed-cache:fresh]")
    );
    assert_eq!(tag(cache(true, Some(60))), expected("a [signed-cache]"));
    assert_eq!(tag(cache(true, None)), expected("a [signed-cache]"));
}
