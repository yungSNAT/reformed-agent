// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashSet;

use hermes_agent::bedrock::{
    curated_bedrock_models_for_region, discover_bedrock_model_ids, has_aws_credentials,
    resolve_bedrock_region,
};
use hermes_intelligence::models_dev::ModelsDevClient;

use super::live_catalog::{
    fetch_local_override_live_models, fetch_nous_live_models, fetch_openai_compatible_live_models,
    huggingface_catalog_limit, huggingface_live_catalog_disabled, local_provider_api_key,
    local_provider_resolved_base_url, openai_compatible_catalog_credentials,
    resolve_huggingface_catalog_endpoint_and_token,
};
use super::provider_meta::{catalog_strategy, CatalogStrategy};
use super::{
    merge_provider_live_models, merge_unique_models, merge_with_models_dev, push_unique_models,
};

async fn fetch_bedrock_catalog_models(curated: &[&str]) -> Vec<String> {
    let region = resolve_bedrock_region();
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    if has_aws_credentials() {
        push_unique_models(
            &mut seen,
            &mut merged,
            discover_bedrock_model_ids(region.as_str()).await,
        );
    }
    push_unique_models(
        &mut seen,
        &mut merged,
        curated_bedrock_models_for_region(region.as_str()),
    );
    push_unique_models(
        &mut seen,
        &mut merged,
        curated.iter().map(|model| (*model).to_string()),
    );
    merged
}

async fn fetch_nous_catalog_models(curated: &[&str], client: &ModelsDevClient) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    push_unique_models(
        &mut seen,
        &mut merged,
        curated.iter().map(|model| (*model).to_string()),
    );
    push_unique_models(&mut seen, &mut merged, fetch_nous_live_models().await);
    client.fetch(false).await;
    push_unique_models(
        &mut seen,
        &mut merged,
        client.list_agentic_models("openrouter"),
    );
    merged
}

async fn fetch_huggingface_catalog_models(
    curated: &[&str],
    client: &ModelsDevClient,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    push_unique_models(
        &mut seen,
        &mut merged,
        curated.iter().map(|model| (*model).to_string()),
    );
    if let Some((base_url, token)) = (!huggingface_live_catalog_disabled())
        .then(resolve_huggingface_catalog_endpoint_and_token)
        .flatten()
    {
        let live =
            fetch_openai_compatible_live_models("huggingface", &base_url, token.as_deref()).await;
        push_unique_models(
            &mut seen,
            &mut merged,
            live.into_iter().take(huggingface_catalog_limit()),
        );
    }
    client.fetch(false).await;
    push_unique_models(
        &mut seen,
        &mut merged,
        client.list_agentic_models("huggingface"),
    );
    merged
}

async fn fetch_local_catalog_models(catalog_provider: &str, curated: &[&str]) -> Vec<String> {
    let Some(base_url) = local_provider_resolved_base_url(catalog_provider) else {
        return curated.iter().map(|model| (*model).to_string()).collect();
    };
    let live = fetch_local_override_live_models(
        catalog_provider,
        &base_url,
        local_provider_api_key(catalog_provider).as_deref(),
    )
    .await;
    merge_unique_models(live, curated)
}

pub(super) async fn compute_provider_catalog(
    catalog_provider: &str,
    curated: &[&str],
    client: &ModelsDevClient,
) -> Vec<String> {
    match catalog_strategy(catalog_provider) {
        CatalogStrategy::MoaStatic | CatalogStrategy::CuratedOnly => {
            curated.iter().map(|model| (*model).to_string()).collect()
        }
        CatalogStrategy::BedrockRegion => fetch_bedrock_catalog_models(curated).await,
        CatalogStrategy::NousPortal => fetch_nous_catalog_models(curated, client).await,
        CatalogStrategy::HuggingFace => fetch_huggingface_catalog_models(curated, client).await,
        CatalogStrategy::OpenAiCompatible => {
            let live = match openai_compatible_catalog_credentials(catalog_provider) {
                Some((base_url, token)) => {
                    fetch_openai_compatible_live_models(catalog_provider, &base_url, Some(&token))
                        .await
                }
                None => Vec::new(),
            };
            merge_provider_live_models(catalog_provider, live, curated)
        }
        CatalogStrategy::LocalServer => fetch_local_catalog_models(catalog_provider, curated).await,
        CatalogStrategy::ModelsDev => {
            client.fetch(false).await;
            let models_dev = client.list_agentic_models(catalog_provider);
            merge_with_models_dev(&models_dev, curated)
        }
    }
}
