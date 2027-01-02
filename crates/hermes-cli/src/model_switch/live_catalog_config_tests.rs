// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hermes_config::{GatewayConfig, LlmProviderConfig};

use super::*;
use crate::test_env_lock;

#[test]
fn configured_catalog_url_policy_enforces_https_for_remote_providers() {
    assert!(is_safe_configured_catalog_base_url(
        "bf16",
        "https://1.0.0.1/v1"
    ));
    for unsafe_remote in [
        "http://1.1.1.1/v1",
        "http://127.0.0.1:8080/v1",
        "https://127.0.0.1/v1",
        "https://169.254.169.254/v1",
        "https://metadata.google.internal/v1",
        "https://10.0.0.1/v1",
        "ftp://1.0.0.1/v1",
        "not-a-url",
    ] {
        assert!(
            !is_safe_configured_catalog_base_url("bf16", unsafe_remote),
            "bf16 must reject {unsafe_remote}"
        );
    }
    let lan = "http://192.168.1.50:11434/v1";
    assert!(crate::auth_http::validate_http_url(lan, false).is_err());
    assert!(openai_compatible_models_endpoint("bf16", lan).is_err());
    assert!(openai_compatible_models_endpoint("custom-gw", lan).is_err());
}

#[test]
fn configured_catalog_url_policy_allows_only_safe_local_endpoints() {
    for allowed_local in [
        "http://127.0.0.1:11434/v1",
        "https://127.0.0.1:11434/v1",
        "http://localhost:11434/v1",
        "http://localhost.:11434/v1",
        "http://ollama:11434/v1",
        "http://host.docker.internal:11434/v1",
        "http://[::1]:11434/v1",
        "http://[::ffff:127.0.0.1]:11434/v1",
        "http://192.168.1.50:11434/v1",
        "https://192.168.1.50:11434/v1",
        "http://[fd12:3456:789a::1]:11434/v1",
        "http://workstation.local:11434/v1",
        "http://Workstation.LOCAL.:11434/v1",
    ] {
        assert!(
            is_safe_configured_catalog_base_url("ollama-local", allowed_local),
            "ollama-local should accept {allowed_local}"
        );
        let endpoint = openai_compatible_models_endpoint("ollama-local", allowed_local).unwrap();
        assert!(endpoint
            .as_str()
            .ends_with("/v1/models?output_modalities=all"));
    }
}

#[test]
fn configured_catalog_url_policy_blocks_unsafe_local_endpoints() {
    for blocked_local in [
        "http://169.254.169.254/v1",
        "http://[fd00:ec2::254]/v1",
        "https://metadata.google.internal/v1",
        "http://ollama.example:11434/v1",
        "http://host.docker.internal.example:11434/v1",
        "http://localhost..:11434/v1",
        "http://local:11434/v1",
        "ftp://127.0.0.1:11434/v1",
        "ftp://192.168.1.50:11434/v1",
        "http://192.168.1.50:11434/v1 ",
        "http://192.168.1.50:11434/v1?key=bad",
        "http://192.168.1.50:11434/v1#frag",
        "http://name@192.168.1.50/v1",
        "http://0xc0a80132/v1",
        "not-a-url",
    ] {
        assert!(
            !is_safe_configured_catalog_base_url("ollama-local", blocked_local),
            "ollama-local must reject {blocked_local}"
        );
        assert!(openai_compatible_models_endpoint("ollama-local", blocked_local).is_err());
    }
}

#[test]
fn configured_catalog_url_policy_allows_loopback_only_for_custom_providers() {
    assert!(is_safe_configured_catalog_base_url(
        "custom-gw",
        "http://127.0.0.1:8080/v1"
    ));
    assert!(is_safe_configured_catalog_base_url(
        "custom-gw",
        "https://1.1.1.1/v1"
    ));
    for loopback in [
        "http://127.0.0.2:8080/v1",
        "http://127.1:8080/v1",
        "http://localhost.:8080/v1",
        "http://[::ffff:127.0.0.1]:8080/v1",
    ] {
        assert!(is_safe_configured_catalog_base_url("custom-gw", loopback));
        assert!(openai_compatible_models_endpoint("custom-gw", loopback).is_ok());
        for hosted in ["bf16", "huggingface"] {
            assert!(!is_safe_configured_catalog_base_url(hosted, loopback));
            assert!(openai_compatible_models_endpoint(hosted, loopback).is_err());
        }
    }
    for blocked in [
        " http://127.0.0.1:8080/v1",
        "http://1.1.1.1/v1",
        "https://169.254.169.254/v1",
        "http://10.0.0.1/v1",
    ] {
        assert!(!is_safe_configured_catalog_base_url("custom-gw", blocked));
    }
    assert!(openai_compatible_models_endpoint("custom-gw", " http://127.0.0.1:8080/v1").is_err());
}

#[tokio::test]
async fn provider_model_ids_for_config_rejects_unsafe_bf16_override_without_probing() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = test_env_lock::EnvGuard::capture(&["HERMES_HOME", "BF16_API_KEY"]);
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::remove_var("BF16_API_KEY");
    for base_url in [
        "http://127.0.0.1:8080/v1",
        "https://127.0.0.1/v1",
        "https://169.254.169.254/v1",
        "http://1.1.1.1/v1",
    ] {
        let mut cfg = GatewayConfig::default();
        cfg.llm_providers.insert(
            "bf16".into(),
            LlmProviderConfig {
                base_url: Some(base_url.into()),
                api_key: Some("bf16-secret".into()),
                discover_models: true,
                models: vec!["fallback".into()],
                ..Default::default()
            },
        );
        let probed = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&probed);
        let models =
            provider_model_ids_for_config_with_probe("bf16", &cfg, move |_provider, _url, _key| {
                flag.store(true, Ordering::SeqCst);
                async { vec!["should-not-run".to_string()] }
            })
            .await;
        assert!(!probed.load(Ordering::SeqCst), "probed unsafe {base_url}");
        assert_eq!(models, vec!["fallback".to_string()]);
    }
}

#[tokio::test]
async fn provider_model_ids_for_config_passes_canonical_provider_and_merges_curated_bf16() {
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "bf16.ai".into(),
        LlmProviderConfig {
            base_url: Some("https://1.0.0.1/v1".into()),
            api_key: Some("bf16-secret".into()),
            discover_models: true,
            ..Default::default()
        },
    );
    let models = provider_model_ids_for_config_with_probe(
        "bf16.ai",
        &cfg,
        |provider, base_url, api_key| async move {
            assert_eq!(provider, "bf16");
            assert_eq!(base_url, "https://1.0.0.1/v1");
            assert_eq!(api_key.as_deref(), Some("bf16-secret"));
            vec!["bf16/live-router:fast".to_string()]
        },
    )
    .await;
    assert_eq!(
        models.first().map(String::as_str),
        Some("bf16/live-router:fast")
    );
    assert!(models.contains(&"bf16/auto:fast".to_string()));
}

#[tokio::test]
async fn provider_model_ids_for_config_replaces_reka_and_merges_local() {
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "reka".into(),
        LlmProviderConfig {
            base_url: Some("https://1.0.0.1/v1".into()),
            api_key: Some("reka-secret".into()),
            discover_models: true,
            ..Default::default()
        },
    );
    cfg.llm_providers.insert(
        "ollama-local".into(),
        LlmProviderConfig {
            base_url: Some("http://127.0.0.1:11434/v1".into()),
            discover_models: true,
            ..Default::default()
        },
    );
    let reka =
        provider_model_ids_for_config_with_probe("reka", &cfg, |provider, _, _| async move {
            assert_eq!(provider, "reka");
            vec!["reka-live".to_string()]
        })
        .await;
    assert_eq!(reka, vec!["reka-live".to_string()]);
    let ollama = provider_model_ids_for_config_with_probe(
        "ollama-local",
        &cfg,
        |provider, _, _| async move {
            assert_eq!(provider, "ollama-local");
            vec!["custom-local:7b".to_string()]
        },
    )
    .await;
    assert_eq!(ollama.first().map(String::as_str), Some("custom-local:7b"));
    assert!(ollama.contains(&"qwen3:14b".to_string()));
}

#[tokio::test]
async fn provider_model_ids_for_config_probes_custom_loopback_and_nous_api() {
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "custom-gw".into(),
        LlmProviderConfig {
            base_url: Some("http://127.0.0.1:8080/v1".into()),
            discover_models: true,
            ..Default::default()
        },
    );
    cfg.llm_providers.insert(
        "nous".into(),
        LlmProviderConfig {
            base_url: Some("https://1.0.0.1/v1".into()),
            api_key: Some("nous-secret".into()),
            discover_models: true,
            ..Default::default()
        },
    );
    let custom =
        provider_model_ids_for_config_with_probe("custom-gw", &cfg, |provider, _, _| async move {
            assert_eq!(provider, "custom-gw");
            vec!["gw-model".to_string()]
        })
        .await;
    assert_eq!(custom, vec!["gw-model".to_string()]);
    let models = provider_model_ids_for_config_with_probe(
        "nous-api",
        &cfg,
        |provider, base_url, api_key| async move {
            assert_eq!(provider, "nous");
            assert_eq!(base_url, "https://1.0.0.1/v1");
            assert_eq!(api_key.as_deref(), Some("nous-secret"));
            vec!["nous-live-model".to_string()]
        },
    )
    .await;
    assert_eq!(models.first().map(String::as_str), Some("nous-live-model"));
}

#[tokio::test]
async fn padded_nous_inference_base_url_stays_untrimmed_and_fails_validation() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = test_env_lock::EnvGuard::capture(&[
        "HOME",
        "HERMES_AUTH_FILE",
        "HERMES_NOUS_OAUTH_FILE",
        "NOUS_API_KEY",
        "NOUS_INFERENCE_BASE_URL",
    ]);
    std::env::set_var("HOME", tmp.path());
    std::env::set_var("HERMES_AUTH_FILE", tmp.path().join("missing-auth.json"));
    std::env::set_var(
        "HERMES_NOUS_OAUTH_FILE",
        tmp.path().join("missing-oauth.json"),
    );
    std::env::set_var("NOUS_API_KEY", "nous-test-key");
    std::env::set_var("NOUS_INFERENCE_BASE_URL", " https://127.0.0.1/v1 ");

    let (base_url, token) = resolve_nous_catalog_endpoint_and_token().await.unwrap();
    assert_eq!(base_url, " https://127.0.0.1/v1 ");
    assert_eq!(token, "nous-test-key");
    assert!(validated_catalog_endpoint(&base_url, &[]).is_err());
}

#[test]
fn local_provider_defaults_and_api_keys_obey_env_rules() {
    let _guard = test_env_lock::lock();
    let _env = test_env_lock::EnvGuard::capture(&[
        "OLLAMA_BASE_URL",
        "OLLAMA_LOCAL_API_KEY",
        "OLLAMA_API_KEY",
        "VLLM_API_KEY",
    ]);
    assert_eq!(
        local_provider_default_base_url("ollama-local"),
        Some("http://127.0.0.1:11434/v1")
    );
    assert_eq!(local_provider_default_base_url("unknown"), None);
    std::env::remove_var("OLLAMA_BASE_URL");
    assert_eq!(
        local_provider_resolved_base_url("ollama-local").as_deref(),
        Some("http://127.0.0.1:11434/v1")
    );

    std::env::set_var("OLLAMA_LOCAL_API_KEY", " local-key ");
    std::env::set_var("OLLAMA_API_KEY", "fallback-key");
    assert_eq!(
        local_provider_api_key("ollama-local").as_deref(),
        Some("local-key")
    );
    std::env::set_var("OLLAMA_LOCAL_API_KEY", "  ");
    assert_eq!(
        local_provider_api_key("ollama-local").as_deref(),
        Some("fallback-key")
    );
    std::env::set_var("VLLM_API_KEY", "vllm-key");
    assert_eq!(local_provider_api_key("vllm").as_deref(), Some("vllm-key"));
}

#[test]
fn huggingface_catalog_limit_uses_default_and_clamps_bounds() {
    let _guard = test_env_lock::lock();
    let _env = test_env_lock::EnvGuard::capture(&["HERMES_HF_CATALOG_LIMIT"]);
    std::env::remove_var("HERMES_HF_CATALOG_LIMIT");
    assert_eq!(huggingface_catalog_limit(), 120);
    std::env::set_var("HERMES_HF_CATALOG_LIMIT", "not-a-num");
    assert_eq!(huggingface_catalog_limit(), 120);
    std::env::set_var("HERMES_HF_CATALOG_LIMIT", "3");
    assert_eq!(huggingface_catalog_limit(), 10);
    std::env::set_var("HERMES_HF_CATALOG_LIMIT", "999");
    assert_eq!(huggingface_catalog_limit(), 500);
    std::env::set_var("HERMES_HF_CATALOG_LIMIT", "42");
    assert_eq!(huggingface_catalog_limit(), 42);
}

#[tokio::test]
async fn nous_catalog_prefers_valid_runtime_jwt_credentials_when_present() {
    use base64::Engine;
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let auth_path = tmp.path().join("auth.json");
    let enc = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let jwt = format!(
        "{}.{}.sig",
        enc.encode(r#"{"alg":"none"}"#),
        enc.encode(r#"{"exp":4102444800,"scope":"inference:invoke"}"#)
    );
    let payload = serde_json::json!({
        "version": 1,
        "providers": { "nous": {
            "portal_base_url": "https://portal.nousresearch.com",
            "inference_base_url": NOUS_DEFAULT_INFERENCE_BASE_URL,
            "client_id": "hermes-cli",
            "token_type": "Bearer",
            "access_token": jwt,
            "scope": "inference:invoke",
            "obtained_at": "2027-01-01T00:00:00Z"
        }}
    });
    tokio::fs::write(&auth_path, payload.to_string())
        .await
        .expect("write auth store");
    let _env = test_env_lock::EnvGuard::capture(&[
        "HOME",
        "HERMES_HOME",
        "HERMES_AUTH_FILE",
        "HERMES_NOUS_OAUTH_FILE",
        "NOUS_API_KEY",
    ]);
    std::env::set_var("HOME", tmp.path());
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::set_var("HERMES_AUTH_FILE", &auth_path);
    std::env::remove_var("HERMES_NOUS_OAUTH_FILE");
    std::env::set_var("NOUS_API_KEY", "ignored-env-key");
    let (base_url, token) = resolve_nous_catalog_endpoint_and_token().await.unwrap();
    assert_eq!(
        (base_url.as_str(), token),
        (NOUS_DEFAULT_INFERENCE_BASE_URL, jwt)
    );
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn local_server_strategy_falls_back_to_curated_on_non_utf8_base_url() {
    #[cfg(unix)]
    let invalid = {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(vec![0xff])
    };
    #[cfg(windows)]
    let invalid = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[0xd800])
    };

    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = test_env_lock::EnvGuard::capture(&["HERMES_HOME", "OLLAMA_BASE_URL"]);
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::set_var("OLLAMA_BASE_URL", invalid);
    let client = ModelsDevClient::new(
        "http://127.0.0.1:9/unreachable",
        tmp.path().join("models-dev.json"),
    );
    let models = provider_model_ids_with_client("ollama-local", &client).await;
    assert_eq!(
        models,
        super::super::provider_curated_models("ollama-local")
    );
}
