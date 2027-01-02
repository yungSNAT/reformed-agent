// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use hermes_config::{GatewayConfig, LlmProviderConfig};
use serde_json::json;

use crate::test_env_lock;

use super::super::{
    curated_provider_slugs, merge_live_and_curated_models, merge_provider_live_models,
    persist_provider_catalog_cache, provider_catalog_cache_path, provider_catalog_entries,
    provider_catalog_entries_for_config, provider_curated_models, provider_model_ids,
    provider_model_ids_for_config, provider_model_ids_with_client, provider_slugs_for_config,
    resolve_configured_api_key, resolve_huggingface_catalog_endpoint_and_token,
    resolve_nous_catalog_endpoint_and_token, ProviderCatalogEntry, NOUS_DEFAULT_INFERENCE_BASE_URL,
};
use super::{env_guard, seeded_client, ScopedCatalogEnv};

#[tokio::test]
async fn nous_catalog_fallback_ignores_stored_inference_url_outside_allowlist() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let auth_path = tmp.path().join("auth.json");
    tokio::fs::write(
        &auth_path,
        json!({
            "version": 1,
            "providers": {
                "nous": {
                    "access_token": "nous-access",
                    "agent_key": "nous-agent-key",
                    "inference_base_url": "https://attacker.example.com/v1"
                }
            }
        })
        .to_string(),
    )
    .await
    .expect("write auth store");
    let _vars = test_env_lock::EnvGuard::capture(&[
        "HOME",
        "HERMES_AUTH_FILE",
        "HERMES_NOUS_OAUTH_FILE",
        "NOUS_API_KEY",
        "NOUS_INFERENCE_BASE_URL",
    ]);
    for name in [
        "HERMES_NOUS_OAUTH_FILE",
        "NOUS_API_KEY",
        "NOUS_INFERENCE_BASE_URL",
    ] {
        std::env::remove_var(name);
    }
    std::env::set_var("HERMES_AUTH_FILE", &auth_path);
    std::env::set_var("HOME", tmp.path());

    assert_eq!(
        resolve_nous_catalog_endpoint_and_token().await,
        Some((
            NOUS_DEFAULT_INFERENCE_BASE_URL.to_string(),
            "nous-agent-key".to_string()
        ))
    );
}

#[tokio::test]
async fn bedrock_provider_models_include_region_aware_curated_fallback_and_aliases() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    let _aws = test_env_lock::EnvGuard::capture(&[
        "AWS_REGION",
        "AWS_BEARER_TOKEN_BEDROCK",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SHARED_CREDENTIALS_FILE",
        "AWS_WEB_IDENTITY_TOKEN_FILE",
    ]);
    std::env::set_var("AWS_REGION", "eu-central-1");
    let client = seeded_client(json!({}));
    let out = provider_model_ids_with_client("aws-bedrock", &client).await;
    assert!(out.iter().any(|model| model.starts_with("eu.anthropic.")));
    assert!(out.iter().any(|model| model.contains("amazon.nova")));

    let tmp_creds = tempfile::tempdir().expect("tempdir");
    let _env_creds = ScopedCatalogEnv::new(tmp_creds.path());
    for key in [
        "AWS_BEARER_TOKEN_BEDROCK",
        "AWS_ACCESS_KEY_ID",
        "AWS_SECRET_ACCESS_KEY",
    ] {
        std::env::remove_var(key);
    }
    std::env::set_var(
        "AWS_SHARED_CREDENTIALS_FILE",
        tmp_creds.path().join("missing-credentials"),
    );
    std::env::set_var("AWS_WEB_IDENTITY_TOKEN_FILE", "1");
    let out_with_creds = provider_model_ids_with_client("bedrock", &client).await;
    assert!(out_with_creds
        .iter()
        .any(|model| model.starts_with("eu.anthropic.")));
}

#[tokio::test]
async fn preferred_provider_merges_models_dev_with_curated() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    let client = seeded_client(json!({
        "opencode-go": {
            "models": {
                "mimo-v2.5-pro": {"tool_call": true},
                "mimo-v2-pro": {"tool_call": true},
                "ignore-non-agentic": {"tool_call": false}
            }
        }
    }));
    let merged = provider_model_ids_with_client("opencode-go", &client).await;
    let mimo25 = merged
        .iter()
        .position(|m| m == "mimo-v2.5-pro")
        .expect("missing mimo-v2.5-pro");
    let mimo2 = merged
        .iter()
        .position(|m| m == "mimo-v2-pro")
        .expect("missing mimo-v2-pro");
    let qwen = merged
        .iter()
        .position(|m| m == "qwen3.6-plus")
        .expect("missing curated fallback qwen3.6-plus");
    assert!(mimo25 < qwen);
    assert!(mimo2 < qwen);
}

#[tokio::test]
async fn preferred_provider_falls_back_and_openrouter_skips_models_dev() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    let client = seeded_client(json!({
        "openrouter": {
            "models": {
                "this-should-not-appear": {"tool_call": true}
            }
        }
    }));
    let opencode = provider_model_ids_with_client("opencode-go", &client).await;
    for model in provider_curated_models("opencode-go") {
        assert!(opencode.iter().any(|m| m == model), "missing {model}");
    }
    let openrouter = provider_model_ids_with_client("openrouter", &client).await;
    assert!(!openrouter.iter().any(|m| m == "this-should-not-appear"));
    assert_eq!(openrouter, provider_curated_models("openrouter"));
}

#[tokio::test]
async fn local_provider_catalog_and_aliases_return_curated_offline() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    let client = seeded_client(json!({}));
    let aliased = provider_model_ids_with_client("ollama", &client).await;
    let canonical = provider_model_ids_with_client("ollama-local", &client).await;
    assert_eq!(aliased, canonical);
    for model in provider_curated_models("ollama-local") {
        assert!(
            canonical.iter().any(|item| item == model),
            "missing {model}"
        );
    }
}

#[tokio::test]
async fn nous_provider_uses_curated_plus_openrouter_agentic_catalog() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    let client = seeded_client(json!({
        "openrouter": {
            "models": {
                "moonshotai/kimi-k2.6": {"tool_call": true},
                "openai/gpt-5.5": {"tool_call": true},
                "anthropic/claude-opus-4.7": {"tool_call": true}
            }
        }
    }));
    let out = provider_model_ids_with_client("nous", &client).await;
    let curated: Vec<String> = provider_curated_models("nous")
        .iter()
        .map(|m| (*m).to_string())
        .collect();
    assert!(out.starts_with(&curated), "nous should keep curated first");
    assert!(out.iter().any(|m| m == "openai/gpt-5.5"));
    assert_eq!(
        provider_model_ids_with_client("nous-api", &client).await,
        out
    );
}

#[tokio::test]
async fn provider_catalog_entries_preserve_totals_and_moa_bypasses_cache() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    let client = seeded_client(json!({
        "opencode-go": {
            "models": {
                "mimo-v2.5-pro": {"tool_call": true},
                "mimo-v2.5": {"tool_call": true},
                "mimo-v2-pro": {"tool_call": true},
                "kimi-k2.6": {"tool_call": true}
            }
        },
        "moa": {"models": {"shadow": {"tool_call": true}}}
    }));
    let models = provider_model_ids_with_client("opencode-go", &client).await;
    let entry = ProviderCatalogEntry {
        provider: "opencode-go".to_string(),
        total_models: models.len(),
        models: models.into_iter().take(2).collect(),
    };
    assert_eq!(entry.models.len(), 2);
    assert!(entry.total_models >= 4);
    assert!(provider_catalog_entries(&["unknown-provider"])
        .await
        .is_empty());
    assert_eq!(
        provider_model_ids_with_client("mixture", &client).await,
        vec!["default".to_string()]
    );
    assert!(
        !tokio::fs::try_exists(provider_catalog_cache_path("moa").unwrap())
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn configured_provider_honors_discover_flag_and_probe_fallback() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path("/v1/models"))
        .respond_with(wiremock::ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "qianfan-coding".to_string(),
        LlmProviderConfig {
            base_url: Some("https://qianfan.baidubce.com/v2/coding".to_string()),
            api_key: Some("sk-test".to_string()),
            models: vec![" kimi-k2.5 ".into(), "glm-5".into(), "KIMI-K2.5".into()],
            discover_models: false,
            ..Default::default()
        },
    );
    cfg.llm_providers.insert(
        "my-gateway".to_string(),
        LlmProviderConfig {
            base_url: Some(format!("{}/v1", server.uri())),
            api_key: Some("sk-test".to_string()),
            models: vec!["fallback-a".into(), "fallback-b".into()],
            ..Default::default()
        },
    );
    assert_eq!(
        provider_model_ids_for_config("QIANFAN-CODING", &cfg).await,
        vec!["kimi-k2.5", "glm-5"]
    );
    assert_eq!(
        provider_model_ids_for_config("my-gateway", &cfg).await,
        vec!["fallback-a", "fallback-b"]
    );
    server.verify().await;
}

#[tokio::test]
async fn config_catalog_entries_include_custom_and_wide_providers_untruncated() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "baidu-coding".to_string(),
        LlmProviderConfig {
            models: vec!["kimi-k2.5".into(), "glm-5".into()],
            discover_models: false,
            ..Default::default()
        },
    );
    let models = (0..60).map(|idx| format!("model-{idx:02}")).collect();
    cfg.llm_providers.insert(
        "wide-provider".to_string(),
        LlmProviderConfig {
            models,
            discover_models: false,
            ..Default::default()
        },
    );
    assert!(provider_slugs_for_config(&cfg)
        .iter()
        .any(|p| p == "baidu-coding"));
    let entries = provider_catalog_entries_for_config(&cfg).await;
    let baidu = entries
        .iter()
        .find(|e| e.provider == "baidu-coding")
        .expect("baidu-coding entry");
    assert_eq!(baidu.models, vec!["kimi-k2.5", "glm-5"]);
    assert_eq!(baidu.total_models, 2);
    let wide = entries
        .iter()
        .find(|e| e.provider == "wide-provider")
        .expect("wide-provider entry");
    assert_eq!(wide.total_models, 60);
    assert_eq!(wide.models.len(), 60);
    assert_eq!(wide.models.first().map(String::as_str), Some("model-00"));
    assert_eq!(wide.models.last().map(String::as_str), Some("model-59"));
}

#[tokio::test]
async fn huggingface_catalog_keeps_curated_then_models_dev_agentic_entries() {
    let _guard = test_env_lock::lock_async().await;
    let _hf = test_env_lock::EnvGuard::capture(&["HERMES_HF_CATALOG_DISABLE_LIVE"]);
    std::env::set_var("HERMES_HF_CATALOG_DISABLE_LIVE", "1");
    let client = seeded_client(json!({
        "huggingface": {
            "models": {
                "meta-llama/Llama-3.3-70B-Instruct": {"tool_call": true},
                "Qwen/Qwen3.5-Coder-30B-A3B-Instruct": {"tool_call": true}
            }
        }
    }));
    let out = provider_model_ids_with_client("huggingface", &client).await;
    assert!(out.starts_with(&[
        "moonshotai/Kimi-K2.5".to_string(),
        "Qwen/Qwen3.5-397B-A17B".to_string(),
        "deepseek-ai/DeepSeek-V3.2".to_string()
    ]));
    assert!(out.iter().any(|m| m == "meta-llama/Llama-3.3-70B-Instruct"));
}

#[test]
fn huggingface_catalog_endpoint_prefers_hf_base_url_and_token() {
    let _guard = env_guard();
    let _vars = test_env_lock::EnvGuard::capture(&["HF_BASE_URL", "HF_TOKEN"]);
    std::env::set_var("HF_BASE_URL", "https://example-hf-router.test/v1");
    std::env::set_var("HF_TOKEN", "hf_test_token");
    let (base_url, token) = resolve_huggingface_catalog_endpoint_and_token().unwrap();
    assert_eq!(base_url, "https://example-hf-router.test/v1");
    assert_eq!(token.as_deref(), Some("hf_test_token"));
}

#[test]
fn configured_empty_api_key_env_falls_back_to_inline_key() {
    let _guard = env_guard();
    let _blank = test_env_lock::EnvGuard::capture(&["TEST_EMPTY_API_KEY_ENV"]);
    std::env::set_var("TEST_EMPTY_API_KEY_ENV", "   ");
    let blank_cfg = LlmProviderConfig {
        api_key_env: Some("TEST_EMPTY_API_KEY_ENV".into()),
        api_key: Some("fallback-key".into()),
        ..Default::default()
    };
    assert_eq!(
        resolve_configured_api_key(&blank_cfg),
        Some("fallback-key".to_string())
    );
}

#[tokio::test]
async fn configured_empty_probe_and_discover_false_skip_remote_queries() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/empty/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
        .mount(&server)
        .await;
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "custom-empty".into(),
        LlmProviderConfig {
            base_url: Some(format!("{}/empty", server.uri())),
            discover_models: true,
            models: vec!["fallback-model".into()],
            api_key: Some("tok".into()),
            ..Default::default()
        },
    );
    cfg.llm_providers.insert(
        "custom-no-probe".into(),
        LlmProviderConfig {
            base_url: Some(format!("{}/empty", server.uri())),
            discover_models: false,
            models: vec![],
            ..Default::default()
        },
    );
    assert_eq!(
        provider_model_ids_for_config("custom-empty", &cfg).await,
        vec!["fallback-model".to_string()]
    );
    let reqs_before = server.received_requests().await.unwrap().len();
    assert!(provider_model_ids_for_config("custom-no-probe", &cfg)
        .await
        .is_empty());
    assert_eq!(server.received_requests().await.unwrap().len(), reqs_before);
}

#[tokio::test]
async fn gmi_live_fallback_bypasses_empty_cache_and_keeps_curated_models() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = ScopedCatalogEnv::new(tmp.path());
    persist_provider_catalog_cache("gmi", &[]);
    let _gmi = test_env_lock::EnvGuard::capture(&["GMI_BASE_URL", "GMI_API_KEY"]);
    std::env::remove_var("GMI_BASE_URL");
    std::env::set_var("GMI_API_KEY", "gmi-secret");
    assert!(provider_model_ids("gmi")
        .await
        .contains(&"zai-org/GLM-5.1-FP8".to_string()));
}

#[tokio::test]
async fn catalogue_plugin_providers_list_bundled_or_cached_models() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _catalog = ScopedCatalogEnv::new(tmp.path());

    assert_eq!(
        provider_model_ids("togetherai").await,
        provider_curated_models("together")
    );
    assert_eq!(
        provider_model_ids("reka-ai").await,
        provider_curated_models("reka")
    );
    assert_eq!(
        provider_model_ids("bf16.ai").await,
        provider_curated_models("bf16")
    );
    assert_eq!(
        provider_model_ids("trusted-router").await,
        provider_curated_models("trustedrouter")
    );
    assert_eq!(
        provider_model_ids("aiapi.network").await,
        ["deepseek-v4.1-flash", "glm-5.3-flash", "gpt-6.1-terra"]
    );
    assert!(provider_curated_models("coreweave").is_empty());
    assert!(curated_provider_slugs().contains(&"coreweave"));
    assert!(provider_model_ids("coreweave").await.is_empty());
    persist_provider_catalog_cache("coreweave", &["cw-listed".to_string()]);
    persist_provider_catalog_cache("fixture-unlisted", &["fixture".to_string()]);
    assert_eq!(provider_model_ids("coreweave").await, ["cw-listed"]);
    assert!(provider_model_ids("fixture-unlisted").await.is_empty());
}

#[test]
fn merge_provider_live_models_replaces_for_reka_and_trustedrouter_only() {
    let live = || vec!["listed".to_string()];
    assert_eq!(
        merge_provider_live_models("reka", live(), &["bundled"]),
        ["listed"]
    );
    assert_eq!(
        merge_provider_live_models("reka", Vec::new(), &["bundled"]),
        ["bundled"]
    );
    assert_eq!(
        merge_provider_live_models("trustedrouter", live(), &["bundled"]),
        ["listed"]
    );
    assert_eq!(
        merge_provider_live_models("together", live(), &["bundled"]),
        ["listed", "bundled"]
    );
    assert_eq!(
        merge_provider_live_models("bf16", live(), &["bundled"]),
        ["listed", "bundled"]
    );
    assert_eq!(
        merge_live_and_curated_models(
            vec![
                "gmi-live-1".into(),
                "GMI-LIVE-1".into(),
                "shared-model".into()
            ],
            &["SHARED-MODEL", "curated-only"]
        ),
        vec!["gmi-live-1", "shared-model", "curated-only"]
    );
}
