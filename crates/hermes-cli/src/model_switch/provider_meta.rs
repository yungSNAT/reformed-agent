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

pub(super) const LOCAL_SERVERS: &[LocalServerMeta] = &[
    LocalServerMeta {
        slug: "ollama-local",
        default_base_url: "http://127.0.0.1:11434/v1",
        base_url_env: "OLLAMA_BASE_URL",
        api_key_envs: &["OLLAMA_LOCAL_API_KEY", "OLLAMA_API_KEY"],
    },
    LocalServerMeta {
        slug: "llama-cpp",
        default_base_url: "http://127.0.0.1:8080/v1",
        base_url_env: "LLAMA_CPP_BASE_URL",
        api_key_envs: &["LLAMA_CPP_API_KEY"],
    },
    LocalServerMeta {
        slug: "vllm",
        default_base_url: "http://127.0.0.1:8000/v1",
        base_url_env: "VLLM_BASE_URL",
        api_key_envs: &["VLLM_API_KEY"],
    },
    LocalServerMeta {
        slug: "mlx",
        default_base_url: "http://127.0.0.1:8080/v1",
        base_url_env: "MLX_BASE_URL",
        api_key_envs: &["MLX_API_KEY"],
    },
    LocalServerMeta {
        slug: "apple-ane",
        default_base_url: "http://127.0.0.1:8081/v1",
        base_url_env: "APPLE_ANE_BASE_URL",
        api_key_envs: &["APPLE_ANE_API_KEY"],
    },
    LocalServerMeta {
        slug: "sglang",
        default_base_url: "http://127.0.0.1:30000/v1",
        base_url_env: "SGLANG_BASE_URL",
        api_key_envs: &["SGLANG_API_KEY"],
    },
    LocalServerMeta {
        slug: "tgi",
        default_base_url: "http://127.0.0.1:8082/v1",
        base_url_env: "TGI_BASE_URL",
        api_key_envs: &["TGI_API_KEY"],
    },
    LocalServerMeta {
        slug: "lmstudio",
        default_base_url: "http://127.0.0.1:1234/v1",
        base_url_env: "LMSTUDIO_BASE_URL",
        api_key_envs: &["LMSTUDIO_API_KEY"],
    },
    LocalServerMeta {
        slug: "lmdeploy",
        default_base_url: "http://127.0.0.1:23333/v1",
        base_url_env: "LMDEPLOY_BASE_URL",
        api_key_envs: &["LMDEPLOY_API_KEY"],
    },
    LocalServerMeta {
        slug: "localai",
        default_base_url: "http://127.0.0.1:8080/v1",
        base_url_env: "LOCALAI_BASE_URL",
        api_key_envs: &["LOCALAI_API_KEY"],
    },
    LocalServerMeta {
        slug: "koboldcpp",
        default_base_url: "http://127.0.0.1:5001/v1",
        base_url_env: "KOBOLDCPP_BASE_URL",
        api_key_envs: &["KOBOLDCPP_API_KEY"],
    },
    LocalServerMeta {
        slug: "text-generation-webui",
        default_base_url: "http://127.0.0.1:5000/v1",
        base_url_env: "TEXT_GENERATION_WEBUI_BASE_URL",
        api_key_envs: &["TEXT_GENERATION_WEBUI_API_KEY"],
    },
    LocalServerMeta {
        slug: "tabbyapi",
        default_base_url: "http://127.0.0.1:5000/v1",
        base_url_env: "TABBYAPI_BASE_URL",
        api_key_envs: &["TABBYAPI_API_KEY"],
    },
];

/// Direct OpenAI-compatible provider catalogue endpoints. Upstream's CoreWeave
/// profile declares no base URL variable.
pub(super) const DIRECT_CATALOGS: &[DirectCatalogMeta] = &[
    DirectCatalogMeta {
        slug: "gmi",
        base_url_env: Some("GMI_BASE_URL"),
        default_base_url: "https://api.gmi-serving.com/v1",
        api_key_envs: &["GMI_API_KEY"],
    },
    DirectCatalogMeta {
        slug: "arcee",
        base_url_env: Some("ARCEE_BASE_URL"),
        default_base_url: "https://api.arcee.ai/api/v1",
        api_key_envs: &["ARCEEAI_API_KEY", "ARCEE_API_KEY"],
    },
    DirectCatalogMeta {
        slug: "deepinfra",
        base_url_env: Some("DEEPINFRA_BASE_URL"),
        default_base_url: "https://api.deepinfra.com/v1/openai",
        api_key_envs: &["DEEPINFRA_API_KEY"],
    },
    DirectCatalogMeta {
        slug: "upstage",
        base_url_env: Some("UPSTAGE_BASE_URL"),
        default_base_url: "https://api.upstage.ai/v1",
        api_key_envs: &["UPSTAGE_API_KEY"],
    },
    DirectCatalogMeta {
        slug: "coreweave",
        base_url_env: None,
        default_base_url: "https://api.inference.wandb.ai/v1",
        api_key_envs: &["COREWEAVE_API_KEY"],
    },
    DirectCatalogMeta {
        slug: "together",
        base_url_env: Some("TOGETHER_BASE_URL"),
        default_base_url: "https://api.together.ai/v1",
        api_key_envs: &["TOGETHER_API_KEY"],
    },
    DirectCatalogMeta {
        slug: "reka",
        base_url_env: Some("REKA_BASE_URL"),
        default_base_url: "https://api.reka.ai/v1",
        api_key_envs: &["REKA_API_KEY"],
    },
    DirectCatalogMeta {
        slug: "bf16",
        base_url_env: Some("BF16_BASE_URL"),
        default_base_url: "https://api.bf16.ai/v1",
        api_key_envs: &["BF16_API_KEY"],
    },
    DirectCatalogMeta {
        slug: "trustedrouter",
        base_url_env: Some("TRUSTEDROUTER_BASE_URL"),
        default_base_url: hermes_agent::provider_profiles::TRUSTEDROUTER_BASE_URL,
        api_key_envs: &["TRUSTEDROUTER_API_KEY"],
    },
    DirectCatalogMeta {
        slug: "xiaomi",
        base_url_env: Some("XIAOMI_BASE_URL"),
        default_base_url: "https://api.xiaomimimo.com/v1",
        api_key_envs: &["XIAOMI_API_KEY"],
    },
    DirectCatalogMeta {
        slug: "tencent-tokenhub",
        base_url_env: Some("TOKENHUB_BASE_URL"),
        default_base_url: "https://tokenhub.tencentmaas.com/v1",
        api_key_envs: &["TOKENHUB_API_KEY"],
    },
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
