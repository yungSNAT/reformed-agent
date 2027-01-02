// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use hermes_intelligence::models_dev::ModelsDevClient;
use serde_json::Value;

use crate::test_env_lock;

use super::{
    catalog_strategy, curated_provider_slugs, is_models_dev_preferred_provider,
    merge_with_models_dev, normalize_provider_model, normalize_provider_model_for_providers,
    openai_compatible_catalog_credentials, openai_compatible_models_url, provider_curated_models,
    provider_picker_description, provider_slug_from_provider_model, CatalogStrategy,
    DIRECT_CATALOGS, LOCAL_SERVERS,
};

mod cache;
mod catalog;

pub(super) fn env_guard() -> tokio::sync::MutexGuard<'static, ()> {
    test_env_lock::lock()
}

pub(super) const TEST_PROVENANCE_SIGNING_KEY: &str =
    "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

const EXTRA_CLEARED_ENVS: &[&str] = &[
    "NOUS_API_KEY",
    "NOUS_INFERENCE_BASE_URL",
    "HF_TOKEN",
    "HUGGINGFACE_API_KEY",
    "HF_BASE_URL",
    "HUGGINGFACE_BASE_URL",
];

pub(super) struct ScopedCatalogEnv {
    _guard: test_env_lock::EnvGuard,
}

impl ScopedCatalogEnv {
    pub(super) fn new(home: &std::path::Path) -> Self {
        let mut keys = vec![
            "HOME",
            "HERMES_HOME",
            "HERMES_AUTH_FILE",
            "HERMES_NOUS_OAUTH_FILE",
            "HERMES_PROVENANCE_SIGNING_KEY",
            "HERMES_HF_CATALOG_DISABLE_LIVE",
        ];
        keys.extend(LOCAL_SERVERS.iter().map(|entry| entry.base_url_env));
        keys.extend_from_slice(EXTRA_CLEARED_ENVS);
        for entry in DIRECT_CATALOGS {
            if let Some(base_env) = entry.base_url_env {
                keys.push(base_env);
            }
            keys.extend_from_slice(entry.api_key_envs);
        }
        let guard = test_env_lock::EnvGuard::capture(&keys);
        std::env::set_var("HOME", home);
        std::env::set_var("HERMES_HOME", home);
        std::env::set_var("HERMES_AUTH_FILE", home.join("auth.json"));
        std::env::set_var("HERMES_NOUS_OAUTH_FILE", home.join("nous-oauth.json"));
        std::env::set_var("HERMES_PROVENANCE_SIGNING_KEY", TEST_PROVENANCE_SIGNING_KEY);
        std::env::set_var("HERMES_HF_CATALOG_DISABLE_LIVE", "1");
        for entry in LOCAL_SERVERS {
            std::env::set_var(entry.base_url_env, "disabled");
        }
        for key in EXTRA_CLEARED_ENVS {
            std::env::remove_var(key);
        }
        for entry in DIRECT_CATALOGS {
            if let Some(base_env) = entry.base_url_env {
                std::env::remove_var(base_env);
            }
            for key in entry.api_key_envs {
                std::env::remove_var(key);
            }
        }
        Self { _guard: guard }
    }
}

pub(super) fn seeded_client(seed: Value) -> ModelsDevClient {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system time before epoch")
        .as_nanos();
    let path: PathBuf =
        std::env::temp_dir().join(format!("hermes-cli-model-switch-seeded-{nanos}.json"));
    let client = ModelsDevClient::new("http://127.0.0.1:9/unreachable", path);
    client.seed_cache(seed);
    client
}

#[test]
fn scoped_catalog_env_hides_the_real_home_and_every_direct_provider_key() {
    const KEYS: [&str; 6] = [
        "COREWEAVE_API_KEY",
        "TOGETHER_API_KEY",
        "REKA_API_KEY",
        "BF16_API_KEY",
        "TRUSTEDROUTER_API_KEY",
        "AIAPI_NETWORK_API_KEY",
    ];
    let _guard = env_guard();
    let tmp = tempfile::tempdir().expect("tempdir");
    let _keys = test_env_lock::EnvGuard::capture(&KEYS);
    for key in KEYS {
        std::env::set_var(key, concat!("fixture", "-only"));
    }
    let _env = ScopedCatalogEnv::new(tmp.path());
    assert_eq!(crate::account_home().as_deref(), Some(tmp.path()));
    for provider in curated_provider_slugs() {
        assert_eq!(
            openai_compatible_catalog_credentials(provider),
            None,
            "{provider}"
        );
    }
}

#[test]
fn normalize_provider_model_rejects_list_and_bare_provider_names() {
    assert!(normalize_provider_model("  ").is_err());
    assert!(normalize_provider_model("list").is_err());
    assert!(normalize_provider_model("ls").is_err());
    assert!(normalize_provider_model("nous").is_err());
    assert!(normalize_provider_model("mixture").is_err());
    assert!(normalize_provider_model("mixture-of-agents").is_err());
    assert_eq!(
        normalize_provider_model("nous:openai/gpt-5.5-pro").expect("valid provider model"),
        "nous:openai/gpt-5.5-pro"
    );
    assert_eq!(
        normalize_provider_model("gpt-4o").expect("bare OpenAI model"),
        "openai:gpt-4o"
    );
    assert_eq!(
        normalize_provider_model("bf16/auto:fast").expect("unqualified colon-bearing model"),
        "openai:bf16/auto:fast"
    );
    assert_eq!(
        normalize_provider_model("bf16:bf16/auto:fast").expect("qualified bf16 router"),
        "bf16:bf16/auto:fast"
    );
    assert_eq!(
        normalize_provider_model("bf16.ai:bf16/auto:coding").expect("alias-qualified bf16 router"),
        "bf16.ai:bf16/auto:coding"
    );
    assert_eq!(
        normalize_provider_model_for_providers("custom-gw:bf16/auto:fast", &["custom-gw"], None)
            .expect("configured custom provider"),
        "custom-gw:bf16/auto:fast"
    );
}

#[test]
fn provider_slug_from_provider_model_defaults_bare_to_openai() {
    assert_eq!(
        provider_slug_from_provider_model("openrouter:anthropic/claude-opus-4.8"),
        "openrouter"
    );
    assert_eq!(provider_slug_from_provider_model("gpt-4o"), "openai");
    assert_eq!(provider_slug_from_provider_model(":gpt-4o"), "openai");
}

#[test]
fn format_stale_auxiliary_warning_lists_pinned_slots() {
    let stale = vec![
        hermes_config::StaleAuxiliaryAssignment {
            task: "compression".to_string(),
            provider: "nous".to_string(),
            model: "hermes-4".to_string(),
        },
        hermes_config::StaleAuxiliaryAssignment {
            task: "curator".to_string(),
            provider: "openai".to_string(),
            model: String::new(),
        },
    ];
    let warning =
        super::format_stale_auxiliary_warning("openrouter", &stale).expect("stale warning");
    assert!(warning.contains("Warning: 2 auxiliary tasks"));
    assert!(warning.contains("compression=nous/hermes-4"));
    assert!(warning.contains("curator=openai"));
    assert!(warning.contains("main 'openrouter'"));
    assert!(warning.contains("auxiliary.<task>.provider auto"));
    let singular =
        super::format_stale_auxiliary_warning("openrouter", &stale[..1]).expect("singular warning");
    assert!(singular.contains("Warning: 1 auxiliary task (compression=nous/hermes-4)"));
    assert!(super::format_stale_auxiliary_warning("openrouter", &[]).is_none());
}

#[test]
fn merge_returns_curated_when_models_dev_empty() {
    let curated = ["mimo-v2-pro", "kimi-k2.6"];
    let merged = merge_with_models_dev(&[], &curated);
    assert_eq!(merged, vec!["mimo-v2-pro", "kimi-k2.6"]);
}

#[test]
fn merge_is_models_dev_first_with_case_insensitive_dedup() {
    let models_dev = vec![
        "MiniMax-M2.7".to_string(),
        "mimo-v2.5-pro".to_string(),
        "mimo-v2.5-pro".to_string(),
    ];
    let curated = ["minimax-m2.7", "mimo-v2-pro"];
    let merged = merge_with_models_dev(&models_dev, &curated);
    assert_eq!(
        merged,
        vec![
            "MiniMax-M2.7".to_string(),
            "mimo-v2.5-pro".to_string(),
            "mimo-v2-pro".to_string()
        ]
    );
}

#[test]
fn preferred_provider_set_excludes_openrouter_and_nous() {
    assert!(is_models_dev_preferred_provider("opencode-go"));
    assert!(is_models_dev_preferred_provider("google"));
    assert!(!is_models_dev_preferred_provider("openrouter"));
    assert!(!is_models_dev_preferred_provider("nous"));
}

#[test]
fn deepseek_curated_models_include_v4_variants() {
    let models = provider_curated_models("deepseek");
    assert_eq!(models.first(), Some(&"deepseek-flash"));
    assert!(!models.contains(&"deepseek-chat"));
    assert!(!models.contains(&"deepseek-v3.2"));
    assert!(models.contains(&"deepseek-v4-pro"));
    assert!(models.contains(&"deepseek-v4-flash"));
    assert!(provider_curated_models("openrouter").contains(&"deepseek/deepseek-v4.1-flash-1214"));
    assert!(provider_curated_models("nous").contains(&"deepseek/deepseek-v4.1-flash-1214"));
    assert!(provider_curated_models("nous-api").contains(&"deepseek/deepseek-v4.1-flash-1214"));
}

#[test]
fn local_backend_curated_models_include_ollama_llamacpp_and_vllm() {
    assert!(provider_curated_models("ollama-local").contains(&"qwen3:14b"));
    assert!(provider_curated_models("llama-cpp").contains(&"local-gguf"));
    assert!(provider_curated_models("vllm").contains(&"NousResearch/Meta-Llama-3-8B-Instruct"));
    assert!(provider_curated_models("mlx").contains(&"mlx-community/Qwen3-8B-4bit"));
    assert!(provider_curated_models("apple-ane").contains(&"ane-default"));
    assert!(provider_curated_models("lmstudio").contains(&"local-model"));
    assert!(provider_curated_models("lmdeploy").contains(&"internlm/internlm2_5-7b-chat"));
    assert!(provider_curated_models("localai").contains(&"local-model"));
    assert!(provider_curated_models("koboldcpp").contains(&"koboldcpp"));
    assert!(provider_curated_models("text-generation-webui").contains(&"oobabooga"));
    assert!(provider_curated_models("tabbyapi").contains(&"exllamav2"));
}

#[test]
fn moa_virtual_provider_is_listed_as_static_preset_catalog() {
    assert_eq!(provider_curated_models("moa"), &["default"]);
    assert_eq!(provider_curated_models("mixture-of-agents"), &["default"]);
    assert!(provider_picker_description("moa").contains("virtual provider"));
    assert!(curated_provider_slugs().contains(&"moa"));
}

#[test]
fn provider_curated_models_accepts_aliases() {
    for (alias, canonical) in [
        ("ollama", "ollama-local"),
        ("llama.cpp", "llama-cpp"),
        ("llvm", "vllm"),
        ("lm-studio", "lmstudio"),
        ("oobabooga", "text-generation-webui"),
        ("exllamav2", "tabbyapi"),
        ("vmlx", "mlx"),
    ] {
        assert_eq!(
            provider_curated_models(alias),
            provider_curated_models(canonical),
            "{alias}"
        );
    }
}

#[test]
fn curated_models_cover_openrouter_gmi_direct_minimax_and_gemini() {
    let openrouter = provider_curated_models("openrouter");
    assert!(openrouter.contains(&"openai/gpt-5.5"));
    assert!(openrouter.contains(&"openai/gpt-5.5-pro"));
    assert!(openrouter.contains(&"tencent/hy3-preview"));
    assert!(openrouter.contains(&"nvidia/nemotron-3.5-lightning:free"));
    assert!(!openrouter.contains(&"tencent/hy3-preview:free"));
    assert!(openrouter.contains(&"amazon/ergo-1.0"));
    assert!(provider_curated_models("nous").contains(&"amazon/ergo-1.0"));
    assert!(!provider_curated_models("nous").contains(&"xiaomi/mimo-v2.5-pro"));
    assert_eq!(
        provider_curated_models("gmi"),
        &[
            "zai-org/GLM-5.1-FP8",
            "deepseek-ai/DeepSeek-V3.2",
            "moonshotai/Kimi-K2.5",
            "google/gemini-3.1-flash-lite-preview",
            "anthropic/claude-sonnet-5",
            "anthropic/claude-sonnet-4.6",
            "openai/gpt-5.4",
        ]
    );
    assert_eq!(provider_curated_models("xai")[0], "grok-build-0.1");
    assert!(provider_curated_models("xai").contains(&"grok-4.3"));
    assert!(provider_curated_models("gmicloud").contains(&"deepseek-ai/DeepSeek-V3.2"));
    assert!(provider_curated_models("arcee-ai").contains(&"trinity-mini"));
    assert!(provider_curated_models("mimo").contains(&"mimo-v2.5-pro"));
    assert!(provider_curated_models("tokenhub").contains(&"hy3-preview"));
    assert_eq!(provider_curated_models("zai")[0], "glm-5.2");
}

#[test]
fn minimax_and_gemini_curated_models_match_supported_defaults() {
    assert!(is_models_dev_preferred_provider("minimax"));
    assert!(is_models_dev_preferred_provider("minimax-cn"));
    for provider in ["minimax", "minimax-cn"] {
        let models = provider_curated_models(provider);
        assert_eq!(
            models[..3],
            ["MiniMax-M4", "MiniMax-M3", "MiniMax-M3.1-Flash"]
        );
        assert!(models.contains(&"MiniMax-M2.7"));
        assert!(!models
            .iter()
            .any(|model| model.to_ascii_lowercase().contains("highspeed")));
    }
    for provider in ["gemini", "google"] {
        let models = provider_curated_models(provider);
        assert_eq!(models.first().copied(), Some("gemini-4-neon"));
        assert!(models.contains(&"gemini-helium"));
        assert!(!models.contains(&"gemini-3.1-flash-lite-preview"));
    }
    let vertex = provider_curated_models("vertex");
    assert_eq!(vertex.first().copied(), Some("google/gemini-4-neon"));
    assert!(vertex.contains(&"google/gemini-helium"));
    assert!(!vertex.contains(&"google/gemini-3.1-flash-lite-preview"));
    assert!(!vertex.contains(&"google/gemini-3-flash-preview"));
    for provider in ["gemini", "google-gemini-cli"] {
        let models = provider_curated_models(provider);
        assert!(models.contains(&"gemini-3.5-flash"));
        assert!(!models.contains(&"gemini-3-flash-preview"));
    }
}

#[test]
fn provider_picker_descriptions_and_catalog_strategies_resolve_consistently() {
    assert!(provider_picker_description("nous").contains("300+ models"));
    assert!(provider_picker_description("nous-api").contains("direct API key"));
    assert!(provider_picker_description("openrouter").contains("Pay-per-use API aggregator"));
    assert!(provider_picker_description("google-gemini-cli").contains("Code Assist OAuth flow"));
    assert_eq!(
        provider_picker_description("gemini-oauth"),
        provider_picker_description("google-gemini-cli")
    );
    assert_eq!(
        provider_picker_description("aws-bedrock"),
        provider_picker_description("bedrock")
    );
    assert!(provider_picker_description("xai").contains("Grok"));
    assert!(provider_picker_description("qwen-oauth").contains("Reuses local Qwen CLI login"));
    assert_eq!(provider_picker_description("   "), "Provider catalog entry");
    assert_eq!(
        provider_picker_description("unknown-provider-xyz"),
        "Provider catalog entry"
    );
    assert_eq!(
        openai_compatible_models_url("", "https://gateway.example.com/custom/v1/"),
        "https://gateway.example.com/custom/v1/models?output_modalities=all"
    );
    assert_eq!(catalog_strategy("moa"), CatalogStrategy::MoaStatic);
    assert_eq!(catalog_strategy("bedrock"), CatalogStrategy::BedrockRegion);
    assert_eq!(catalog_strategy("nous"), CatalogStrategy::NousPortal);
    assert_eq!(
        catalog_strategy("huggingface"),
        CatalogStrategy::HuggingFace
    );
    assert_eq!(catalog_strategy("gmi"), CatalogStrategy::OpenAiCompatible);
    assert_eq!(
        catalog_strategy("ollama-local"),
        CatalogStrategy::LocalServer
    );
    assert_eq!(catalog_strategy("opencode-go"), CatalogStrategy::ModelsDev);
    assert_eq!(catalog_strategy("openrouter"), CatalogStrategy::CuratedOnly);
}

#[test]
fn catalogue_plugin_descriptions_match_contract() {
    for (provider, description) in [
        (
            "coreweave",
            "CoreWeave Inference (OpenAI-compatible serverless inference)",
        ),
        ("together", "Together AI (Chat models on Together AI)"),
        (
            "reka",
            "Reka (OpenAI-compatible API for open-weight models)",
        ),
        (
            "bf16",
            "bf16.ai (Uncensored open-weight models, 1M context)",
        ),
        (
            "trustedrouter",
            "TrustedRouter (OpenAI-compatible gateway to many providers)",
        ),
        (
            "aiapi-network",
            "AI API (aiapi.network) (OpenAI-compatible API, models from several labs)",
        ),
    ] {
        assert_eq!(provider_picker_description(provider), description);
    }
}
