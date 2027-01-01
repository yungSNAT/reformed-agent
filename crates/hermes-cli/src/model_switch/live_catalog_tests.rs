// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hermes_config::{GatewayConfig, LlmProviderConfig};
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::test_env_lock;

#[test]
fn catalog_errors_do_not_turn_partial_rows_into_available_models() {
    let mut payload = json!({"error": {"message": "unavailable"}, "data": [{"id": "stale"}]});
    assert!(catalog_model_ids("deepinfra", &payload).is_empty());
    assert!(catalog_model_ids("xindu", &payload).is_empty());
    payload["error"] = serde_json::Value::Null;
    assert_eq!(catalog_model_ids("deepinfra", &payload), ["stale"]);
    payload["data"] = json!([{"id": "Vendor/A"}, {"id": "vendor/a"}, {"id": "Vendor/A"}]);
    assert_eq!(catalog_model_ids("xindu", &payload), ["Vendor/A", "vendor/a"]);
}

#[tokio::test]
async fn xindu_catalog_requires_its_own_key_and_prefers_the_account_listing() {
    let _lock = test_env_lock::lock_async().await;
    let home = tempfile::tempdir().unwrap();
    let _env = test_env_lock::EnvGuard::capture(&["HERMES_HOME", "XINDU_API_KEY", "OPENAI_API_KEY"]);
    std::env::set_var("HERMES_HOME", home.path());
    std::env::set_var("OPENAI_API_KEY", "unrelated");
    std::env::remove_var("XINDU_API_KEY");
    assert_eq!(openai_compatible_catalog_credentials("xindu"), None);
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "xindu".into(),
        LlmProviderConfig {
            base_url: Some("https://1.0.0.1/v1".into()),
            discover_models: true,
            ..Default::default()
        },
    );
    let fallback = provider_model_ids_for_config_with_probe("xindu", &cfg, |_, _, _| async {
        panic!("no key should mean no catalogue request")
    })
    .await;
    assert_eq!(fallback, ["gpt-6.3-astra", "claude-opus-5-6", "gemini-4-argon"]);

    std::env::set_var("XINDU_API_KEY", " dedicated ");
    let (base, key) = openai_compatible_catalog_credentials("xindu").unwrap();
    assert_eq!(key, "dedicated");
    assert_eq!(base, "https://xindu.xyz/v1");
    assert_eq!(openai_compatible_models_url("xindu", &base), "https://xindu.xyz/v1/models");
    cfg.llm_providers.get_mut("xindu").unwrap().api_key = Some(key);
    let live = provider_model_ids_for_config_with_probe("xindu", &cfg, |_, _, token| async move {
        assert_eq!(token.as_deref(), Some("dedicated"));
        vec!["gemini-4-argon".into()]
    })
    .await;
    assert_eq!(live, ["gemini-4-argon"]);
}

#[test]
fn bf16_catalog_credentials_validate_env_overrides() {
    let _lock = test_env_lock::lock();
    let _env = test_env_lock::EnvGuard::capture(&["BF16_API_KEY", "BF16_BASE_URL"]);
    std::env::remove_var("BF16_API_KEY");
    std::env::remove_var("BF16_BASE_URL");

    assert_eq!(openai_compatible_catalog_credentials("bf16"), None);

    std::env::set_var("BF16_API_KEY", " bf16-token ");
    assert_eq!(
        openai_compatible_catalog_credentials("bf16"),
        Some((
            "https://api.bf16.ai/v1".to_string(),
            "bf16-token".to_string()
        ))
    );

    std::env::set_var("BF16_BASE_URL", "https://1.0.0.1/v1");
    assert_eq!(
        openai_compatible_catalog_credentials("bf16"),
        Some(("https://1.0.0.1/v1".to_string(), "bf16-token".to_string()))
    );

    for bad_url in [
        " https://1.0.0.1/v1 ",
        "http://1.1.1.1/v1",
        "https://127.0.0.1/v1",
        "https://169.254.169.254/v1",
        "https://metadata.google.internal/v1",
        "not-a-url",
    ] {
        std::env::set_var("BF16_BASE_URL", bad_url);
        assert_eq!(
            openai_compatible_catalog_credentials("bf16"),
            None,
            "bf16 must reject {bad_url}"
        );
    }
}

#[test]
fn bf16_catalog_request_omits_query_and_preserves_colon_bearing_ids() {
    assert_eq!(
        openai_compatible_models_url("bf16", "https://api.bf16.ai/v1/"),
        "https://api.bf16.ai/v1/models"
    );
    assert_eq!(
        openai_compatible_models_url("deepinfra", "https://1.1.1.1/v1"),
        "https://1.1.1.1/v1/models?output_modalities=all"
    );

    let payload = json!({
        "data": [
            {"id": "bf16/auto"},
            {"id": "bf16/auto:fast"},
            {"id": "bf16/auto:coding"},
            {"id": "bf16/auto:reasoning"},
            {"id": "bf16/auto:fast"}
        ]
    });
    assert_eq!(
        catalog_model_ids("bf16", &payload),
        vec![
            "bf16/auto",
            "bf16/auto:fast",
            "bf16/auto:coding",
            "bf16/auto:reasoning"
        ]
    );
}

#[test]
fn trustedrouter_catalog_credentials_use_its_key_and_address() {
    let _lock = test_env_lock::lock();
    let _env =
        test_env_lock::EnvGuard::capture(&["TRUSTEDROUTER_API_KEY", "TRUSTEDROUTER_BASE_URL"]);
    std::env::remove_var("TRUSTEDROUTER_API_KEY");
    std::env::remove_var("TRUSTEDROUTER_BASE_URL");
    assert_eq!(openai_compatible_catalog_credentials("trustedrouter"), None);

    std::env::set_var("TRUSTEDROUTER_API_KEY", " tr-token ");
    let pair = |url: &str| Some((url.to_string(), "tr-token".to_string()));
    assert_eq!(
        openai_compatible_catalog_credentials("trustedrouter"),
        pair("https://api.trustedrouter.com/v1")
    );
    std::env::set_var("TRUSTEDROUTER_BASE_URL", "https://1.0.0.1/v1");
    assert_eq!(
        openai_compatible_catalog_credentials("trustedrouter"),
        pair("https://1.0.0.1/v1")
    );
}

#[test]
fn trustedrouter_catalog_lists_tool_models_with_the_bundled_ones_first() {
    assert_eq!(
        openai_compatible_models_url("trustedrouter", "https://api.trustedrouter.com/v1"),
        "https://api.trustedrouter.com/v1/models?output_modalities=text"
    );
    let payload = json!({
        "data": [
            {"id": "vendor/listed-first", "supported_parameters": ["max_tokens", "tools"]},
            {"id": "vendor/no-tools", "supported_parameters": ["max_tokens"]},
            {"id": "vendor/undeclared"},
            {"id": "trustedrouter/cheap", "supported_parameters": ["tools"]},
            {"id": "trustedrouter/auto", "supported_parameters": ["tools"]}
        ]
    });
    assert_eq!(
        catalog_model_ids("trustedrouter", &payload),
        [
            "trustedrouter/auto",
            "trustedrouter/cheap",
            "vendor/listed-first",
            "vendor/undeclared"
        ]
    );
}

#[tokio::test]
async fn trustedrouter_catalog_may_be_larger_than_other_listings() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "vendor/listed", "description": "x".repeat(3 * 1024 * 1024)}]
        })))
        .expect(2)
        .mount(&server)
        .await;

    let listed =
        fetch_openai_compatible_live_models("trustedrouter", &server.uri(), Some("fixture")).await;
    assert_eq!(listed, ["vendor/listed"]);
    let refused = fetch_openai_compatible_live_models("bf16", &server.uri(), Some("fixture")).await;
    assert!(refused.is_empty(), "other listings keep the usual limit");
    // 8 MiB, and only for this provider.
    assert_eq!(
        live_catalog_http_policy_for("trustedrouter").max_response_bytes,
        8_388_608
    );
    server.verify().await;
}

#[tokio::test]
async fn catalog_http_client_refuses_redirects() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/redirected", server.uri())),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/redirected"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "redirected-model"}]})),
        )
        .expect(0)
        .mount(&server)
        .await;

    let models =
        fetch_openai_compatible_live_models("bf16", &server.uri(), Some("bf16-secret")).await;
    assert!(models.is_empty(), "3xx redirects must not be followed");
    server.verify().await;
}

#[tokio::test]
async fn catalog_http_client_times_out_on_stalled_endpoint() {
    let mut policy = live_catalog_http_policy();
    assert!(policy.total_timeout <= Duration::from_secs(15));
    assert!(policy.connect_timeout <= policy.total_timeout);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(5))
                .set_body_json(json!({"data": [{"id": "slow-model"}]})),
        )
        .mount(&server)
        .await;

    policy.total_timeout = Duration::from_millis(120);
    policy.connect_timeout = policy.total_timeout;
    let endpoint = openai_compatible_models_endpoint("bf16", &server.uri()).unwrap();
    let models = tokio::time::timeout(
        Duration::from_secs(2),
        fetch_model_catalog_ids_with_policy("bf16", &endpoint, Some("bf16-secret"), &policy),
    )
    .await
    .expect("catalog fetch should respect bounded timeout");
    assert!(models.is_empty(), "stalled catalog should return empty");
}

#[test]
fn configured_catalog_url_policy_enforces_https_and_exempts_local_or_loopback() {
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
    let lan = "http://192.168.1.50:11434/v1";
    assert!(crate::auth_http::validate_http_url(lan, false).is_err());
    assert!(openai_compatible_models_endpoint("bf16", lan).is_err());
    assert!(openai_compatible_models_endpoint("custom-gw", lan).is_err());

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
    let padded = " http://127.0.0.1:8080/v1";
    assert!(!is_safe_configured_catalog_base_url("custom-gw", padded));
    assert!(openai_compatible_models_endpoint("custom-gw", padded).is_err());
    assert!(!is_safe_configured_catalog_base_url(
        "custom-gw",
        "http://1.1.1.1/v1"
    ));
    assert!(!is_safe_configured_catalog_base_url(
        "custom-gw",
        "https://169.254.169.254/v1"
    ));
    assert!(!is_safe_configured_catalog_base_url(
        "custom-gw",
        "http://10.0.0.1/v1"
    ));
}

#[tokio::test]
async fn provider_model_ids_for_config_rejects_unsafe_bf16_override_without_probing() {
    let _lock = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = test_env_lock::EnvGuard::capture(&["HERMES_HOME", "BF16_API_KEY", "BF16_BASE_URL"]);
    std::env::set_var("HERMES_HOME", tmp.path());
    std::env::remove_var("BF16_API_KEY");
    std::env::remove_var("BF16_BASE_URL");

    for bad_url in [
        " https://1.0.0.1/v1 ",
        "http://1.1.1.1/v1",
        "https://127.0.0.1/v1",
        "https://169.254.169.254/v1",
    ] {
        let mut cfg = GatewayConfig::default();
        cfg.llm_providers.insert(
            "bf16".into(),
            LlmProviderConfig {
                base_url: Some(bad_url.into()),
                api_key: Some("bf16-secret".into()),
                discover_models: true,
                ..Default::default()
            },
        );
        let probed = Arc::new(AtomicBool::new(false));
        let probed_flag = Arc::clone(&probed);
        let models =
            provider_model_ids_for_config_with_probe("bf16", &cfg, move |_provider, _url, _key| {
                probed_flag.store(true, Ordering::SeqCst);
                async { vec!["should-not-probe".to_string()] }
            })
            .await;
        assert!(
            !probed.load(Ordering::SeqCst),
            "unsafe override {bad_url} must not be probed"
        );
        assert!(models.contains(&"bf16/auto:fast".to_string()));
    }
}

#[tokio::test]
async fn provider_model_ids_for_config_passes_canonical_provider_and_merges_curated_bf16() {
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "bf16".into(),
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
            vec!["bf16/live-only".to_string()]
        },
    )
    .await;

    assert_eq!(models.first().map(String::as_str), Some("bf16/live-only"));
    assert!(models.contains(&"bf16/auto:fast".to_string()));
    assert!(models.contains(&"bf16/auto:coding".to_string()));
    assert!(models.contains(&"bf16/auto:reasoning".to_string()));
    assert!(models.contains(&"deepseek/deepseek-v4.1-flash-uncensored".to_string()));
}

#[tokio::test]
async fn provider_model_ids_for_config_respects_reka_replace_local_and_custom_loopback() {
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
    cfg.llm_providers.insert(
        "custom-gw".into(),
        LlmProviderConfig {
            base_url: Some("http://127.0.0.1:8080/v1".into()),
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

    let custom =
        provider_model_ids_for_config_with_probe("custom-gw", &cfg, |provider, _, _| async move {
            assert_eq!(provider, "custom-gw");
            vec!["gw-model".to_string()]
        })
        .await;
    assert_eq!(custom, vec!["gw-model".to_string()]);
}

#[tokio::test]
async fn provider_model_ids_for_config_maps_nous_api_to_nous_catalog() {
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "nous".into(),
        LlmProviderConfig {
            base_url: Some("https://1.0.0.1/v1".into()),
            api_key: Some("nous-secret".into()),
            discover_models: true,
            ..Default::default()
        },
    );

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
async fn local_override_models_endpoint_pins_resolved_addrs_and_blocks_metadata() {
    use crate::auth_http::AuthHttpError;
    use std::net::SocketAddr;

    let localhost = local_override_models_endpoint("http://localhost:11434/v1")
        .await
        .unwrap();
    assert!(localhost.pinned_addrs().is_empty());
    assert_eq!(localhost.pinned_localhost_port(), Some(11434));
    let literal = local_override_models_endpoint_with(
        "http://127.0.0.1:11434/v1",
        |_, _| async { panic!("IP literal must not trigger DNS lookup") },
    )
    .await
    .unwrap();
    assert!(literal.pinned_addrs().is_empty());

    assert!(matches!(
        local_override_models_endpoint("http://nonexistent.invalid:11434/v1").await,
        Err(AuthHttpError::InvalidUrl(_))
    ));

    let lan: SocketAddr = "10.0.0.5:11434".parse().unwrap();
    let pinned = local_override_models_endpoint_with(
        "http://lan.example:11434/v1",
        |_host, port| async move {
            assert_eq!(port, 11434);
            Ok(vec![lan])
        },
    )
    .await
    .unwrap();
    assert_eq!(pinned.pinned_addrs(), &[lan]);

    assert!(matches!(
        local_override_models_endpoint_with("http://lan.example:11434/v1", |_, _| async {
            Ok(Vec::new())
        })
        .await,
        Err(AuthHttpError::InvalidUrl(_))
    ));
    let meta: SocketAddr = "169.254.169.254:80".parse().unwrap();
    assert!(matches!(
        local_override_models_endpoint_with("http://lan.example:11434/v1", move |_, _| async move {
            Ok(vec![meta])
        })
        .await,
        Err(AuthHttpError::InvalidUrl(_))
    ));
    assert!(matches!(
        local_override_models_endpoint_with("http://lan.example:11434/v1", |_, _| async {
            Err(std::io::Error::other("dns fail"))
        })
        .await,
        Err(AuthHttpError::InvalidUrl(_))
    ));
}
