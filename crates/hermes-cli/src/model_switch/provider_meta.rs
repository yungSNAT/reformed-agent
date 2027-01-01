// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::{is_models_dev_preferred_provider, MOA_PROVIDER};

pub(super) const NOUS_DEFAULT_INFERENCE_BASE_URL: &str =
    "https://inference-api.nousresearch.com/v1";
pub(super) const HUGGINGFACE_ROUTER_DEFAULT_BASE_URL: &str = "https://router.huggingface.co/v1";

pub(super) struct LocalServerMeta {
    pub slug: &'static str,
    pub default_base_url: &'static str,
    pub base_url_env: &'static str,
    pub api_key_envs: &'static [&'static str],
}

pub(super) struct DirectCatalogMeta {
    pub slug: &'static str,
    pub base_url_env: Option<&'static str>,
    pub default_base_url: &'static str,
    pub api_key_envs: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CatalogStrategy {
    MoaStatic,
    BedrockRegion,
    NousPortal,
    HuggingFace,
    OpenAiCompatible,
    LocalServer,
    ModelsDev,
    CuratedOnly,
}

const fn local(
    slug: &'static str,
    default_base_url: &'static str,
    base_url_env: &'static str,
    api_key_envs: &'static [&'static str],
) -> LocalServerMeta {
    LocalServerMeta {
        slug,
        default_base_url,
        base_url_env,
        api_key_envs,
    }
}

const fn direct(
    slug: &'static str,
    base_url_env: Option<&'static str>,
    default_base_url: &'static str,
    api_key_envs: &'static [&'static str],
) -> DirectCatalogMeta {
    DirectCatalogMeta {
        slug,
        base_url_env,
        default_base_url,
        api_key_envs,
    }
}

pub(super) const LOCAL_SERVERS: &[LocalServerMeta] = &[
    local(
        "ollama-local",
        "http://127.0.0.1:11434/v1",
        "OLLAMA_BASE_URL",
        &["OLLAMA_LOCAL_API_KEY", "OLLAMA_API_KEY"],
    ),
    local(
        "llama-cpp",
        "http://127.0.0.1:8080/v1",
        "LLAMA_CPP_BASE_URL",
        &["LLAMA_CPP_API_KEY"],
    ),
    local(
        "vllm",
        "http://127.0.0.1:8000/v1",
        "VLLM_BASE_URL",
        &["VLLM_API_KEY"],
    ),
    local(
        "mlx",
        "http://127.0.0.1:8080/v1",
        "MLX_BASE_URL",
        &["MLX_API_KEY"],
    ),
    local(
        "apple-ane",
        "http://127.0.0.1:8081/v1",
        "APPLE_ANE_BASE_URL",
        &["APPLE_ANE_API_KEY"],
    ),
    local(
        "sglang",
        "http://127.0.0.1:30000/v1",
        "SGLANG_BASE_URL",
        &["SGLANG_API_KEY"],
    ),
    local(
        "tgi",
        "http://127.0.0.1:8082/v1",
        "TGI_BASE_URL",
        &["TGI_API_KEY"],
    ),
    local(
        "lmstudio",
        "http://127.0.0.1:1234/v1",
        "LMSTUDIO_BASE_URL",
        &["LMSTUDIO_API_KEY"],
    ),
    local(
        "lmdeploy",
        "http://127.0.0.1:23333/v1",
        "LMDEPLOY_BASE_URL",
        &["LMDEPLOY_API_KEY"],
    ),
    local(
        "localai",
        "http://127.0.0.1:8080/v1",
        "LOCALAI_BASE_URL",
        &["LOCALAI_API_KEY"],
    ),
    local(
        "koboldcpp",
        "http://127.0.0.1:5001/v1",
        "KOBOLDCPP_BASE_URL",
        &["KOBOLDCPP_API_KEY"],
    ),
    local(
        "text-generation-webui",
        "http://127.0.0.1:5000/v1",
        "TEXT_GENERATION_WEBUI_BASE_URL",
        &["TEXT_GENERATION_WEBUI_API_KEY"],
    ),
    local(
        "tabbyapi",
        "http://127.0.0.1:5000/v1",
        "TABBYAPI_BASE_URL",
        &["TABBYAPI_API_KEY"],
    ),
];

/// Direct OpenAI-compatible provider catalogue endpoints. Upstream's CoreWeave
/// profile declares no base URL variable.
pub(super) const DIRECT_CATALOGS: &[DirectCatalogMeta] = &[
    direct(
        "gmi",
        Some("GMI_BASE_URL"),
        "https://api.gmi-serving.com/v1",
        &["GMI_API_KEY"],
    ),
    direct(
        "arcee",
        Some("ARCEE_BASE_URL"),
        "https://api.arcee.ai/api/v1",
        &["ARCEEAI_API_KEY", "ARCEE_API_KEY"],
    ),
    direct(
        "deepinfra",
        Some("DEEPINFRA_BASE_URL"),
        "https://api.deepinfra.com/v1/openai",
        &["DEEPINFRA_API_KEY"],
    ),
    direct(
        "upstage",
        Some("UPSTAGE_BASE_URL"),
        "https://api.upstage.ai/v1",
        &["UPSTAGE_API_KEY"],
    ),
    direct(
        "coreweave",
        None,
        "https://api.inference.wandb.ai/v1",
        &["COREWEAVE_API_KEY"],
    ),
    direct(
        "together",
        Some("TOGETHER_BASE_URL"),
        "https://api.together.ai/v1",
        &["TOGETHER_API_KEY"],
    ),
    direct(
        "reka",
        Some("REKA_BASE_URL"),
        "https://api.reka.ai/v1",
        &["REKA_API_KEY"],
    ),
    direct(
        "bf16",
        Some("BF16_BASE_URL"),
        "https://api.bf16.ai/v1",
        &["BF16_API_KEY"],
    ),
    direct(
        "trustedrouter",
        Some("TRUSTEDROUTER_BASE_URL"),
        hermes_agent::provider_profiles::TRUSTEDROUTER_BASE_URL,
        &["TRUSTEDROUTER_API_KEY"],
    ),
    direct(
        "xiaomi",
        Some("XIAOMI_BASE_URL"),
        "https://api.xiaomimimo.com/v1",
        &["XIAOMI_API_KEY"],
    ),
    direct(
        "tencent-tokenhub",
        Some("TOKENHUB_BASE_URL"),
        "https://tokenhub.tencentmaas.com/v1",
        &["TOKENHUB_API_KEY"],
    ),
];

pub(super) fn local_server_meta(provider: &str) -> Option<&'static LocalServerMeta> {
    let key = provider.trim();
    LOCAL_SERVERS
        .iter()
        .find(|entry| entry.slug.eq_ignore_ascii_case(key))
}

pub(super) fn direct_catalog_meta(provider: &str) -> Option<&'static DirectCatalogMeta> {
    DIRECT_CATALOGS.iter().find(|entry| entry.slug == provider)
}

pub(super) fn first_nonempty_env(vars: &[&str]) -> Option<String> {
    vars.iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

pub(super) fn catalog_strategy(catalog_provider: &str) -> CatalogStrategy {
    if catalog_provider == MOA_PROVIDER {
        return CatalogStrategy::MoaStatic;
    }
    match catalog_provider {
        "bedrock" => CatalogStrategy::BedrockRegion,
        "nous" => CatalogStrategy::NousPortal,
        "huggingface" => CatalogStrategy::HuggingFace,
        _ if direct_catalog_meta(catalog_provider).is_some() => CatalogStrategy::OpenAiCompatible,
        _ if local_server_meta(catalog_provider).is_some() => CatalogStrategy::LocalServer,
        _ if is_models_dev_preferred_provider(catalog_provider) => CatalogStrategy::ModelsDev,
        _ => CatalogStrategy::CuratedOnly,
    }
}
