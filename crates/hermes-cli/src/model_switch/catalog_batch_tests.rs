// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::time::{Duration, Instant};

use hermes_config::{GatewayConfig, LlmProviderConfig};
use hermes_intelligence::models_dev::ModelsDevClient;
use serde_json::json;
use tokio::net::TcpListener;
use wiremock::matchers::{header, method, path};
use wiremock::{Match, Mock, MockServer, Request, ResponseTemplate};

use super::*;
use crate::test_env_lock;

const ALL_LOCAL_BASE_ENVS: &[&str] = &[
    "OLLAMA_BASE_URL",
    "LLAMA_CPP_BASE_URL",
    "VLLM_BASE_URL",
    "MLX_BASE_URL",
    "APPLE_ANE_BASE_URL",
    "SGLANG_BASE_URL",
    "TGI_BASE_URL",
    "LMSTUDIO_BASE_URL",
    "LMDEPLOY_BASE_URL",
    "LOCALAI_BASE_URL",
    "KOBOLDCPP_BASE_URL",
    "TEXT_GENERATION_WEBUI_BASE_URL",
    "TABBYAPI_BASE_URL",
];

const ALL_LOCAL_KEY_ENVS: &[&str] = &[
    "OLLAMA_LOCAL_API_KEY",
    "OLLAMA_API_KEY",
    "LLAMA_CPP_API_KEY",
    "VLLM_API_KEY",
    "MLX_API_KEY",
    "APPLE_ANE_API_KEY",
    "SGLANG_API_KEY",
    "TGI_API_KEY",
    "LMSTUDIO_API_KEY",
    "LMDEPLOY_API_KEY",
    "LOCALAI_API_KEY",
    "KOBOLDCPP_API_KEY",
    "TEXT_GENERATION_WEBUI_API_KEY",
    "TABBYAPI_API_KEY",
];

struct IsolatedBatchEnv {
    _guard: test_env_lock::EnvGuard,
}

impl IsolatedBatchEnv {
    fn new(home: &std::path::Path) -> Self {
        let mut keys = vec![
            "HOME",
            "HERMES_HOME",
            "HERMES_AUTH_FILE",
            "HERMES_NOUS_OAUTH_FILE",
            "HERMES_PROVENANCE_SIGNING_KEY",
            "HERMES_HF_CATALOG_DISABLE_LIVE",
            "GMI_API_KEY",
            "GMI_BASE_URL",
        ];
        keys.extend_from_slice(ALL_LOCAL_BASE_ENVS);
        keys.extend_from_slice(ALL_LOCAL_KEY_ENVS);
        let guard = test_env_lock::EnvGuard::capture(&keys);
        std::env::set_var("HOME", home);
        std::env::set_var("HERMES_HOME", home);
        std::env::set_var("HERMES_AUTH_FILE", home.join("auth.json"));
        std::env::set_var("HERMES_NOUS_OAUTH_FILE", home.join("nous-oauth.json"));
        std::env::set_var(
            "HERMES_PROVENANCE_SIGNING_KEY",
            "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f",
        );
        std::env::set_var("HERMES_HF_CATALOG_DISABLE_LIVE", "1");
        std::env::remove_var("GMI_API_KEY");
        std::env::remove_var("GMI_BASE_URL");
        for key in ALL_LOCAL_BASE_ENVS {
            std::env::set_var(key, "disabled");
        }
        for key in ALL_LOCAL_KEY_ENVS {
            std::env::remove_var(key);
        }
        Self { _guard: guard }
    }
}

fn seeded_models_dev(home: &std::path::Path, seed: serde_json::Value) -> ModelsDevClient {
    let client = ModelsDevClient::new(
        "http://127.0.0.1:9/unreachable",
        home.join("models-dev.json"),
    );
    client.seed_cache(seed);
    client
}

async fn mount_single_hit_models_server(model_id: &str, delay: Duration) -> MockServer {
    let server = MockServer::start().await;
    let mut reply = ResponseTemplate::new(200).set_body_json(json!({
        "data": [{"id": model_id}]
    }));
    if !delay.is_zero() {
        reply = reply.set_delay(delay);
    }
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(reply)
        .expect(1)
        .mount(&server)
        .await;
    server
}

#[test]
fn loopback_policy_narrows_strict_loopback_and_preserves_remote_timeouts() {
    for raw in [
        "http://127.0.0.1:8080/v1",
        "http://[::1]:8080/v1",
        "http://localhost:11434/v1",
        "http://localhost.:11434/v1",
    ] {
        let ep = openai_compatible_models_endpoint("ollama-local", raw).unwrap();
        let p = live_catalog_http_policy_for_endpoint("ollama-local", &ep);
        assert_eq!(p.connect_timeout, LIVE_CATALOG_LOOPBACK_CONNECT_TIMEOUT);
        assert_eq!(p.total_timeout, LIVE_CATALOG_TOTAL_TIMEOUT);
    }
    for (provider, raw) in [
        ("ollama-local", "http://127.0.0.2:8080/v1"),
        ("ollama-local", "http://192.168.1.50:11434/v1"),
        ("bf16", "https://api.bf16.ai/v1"),
    ] {
        let ep = openai_compatible_models_endpoint(provider, raw).unwrap();
        let p = live_catalog_http_policy_for_endpoint(provider, &ep);
        assert_eq!(p.connect_timeout, LIVE_CATALOG_CONNECT_TIMEOUT);
        assert_eq!(p.total_timeout, LIVE_CATALOG_TOTAL_TIMEOUT);
    }
    let tr_ep =
        openai_compatible_models_endpoint("trustedrouter", "http://127.0.0.1:8080/v1").unwrap();
    let tr = live_catalog_http_policy_for_endpoint("trustedrouter", &tr_ep);
    assert_eq!(tr.connect_timeout, LIVE_CATALOG_LOOPBACK_CONNECT_TIMEOUT);
    assert_eq!(tr.max_response_bytes, TRUSTEDROUTER_CATALOG_MAX_BODY_BYTES);
    for (provider, expected) in [
        ("together", "together"),
        ("reka", "reka"),
        ("trustedrouter", "trustedrouter"),
        ("coreweave", "exact"),
        ("bf16", "exact"),
        ("ollama-local", "default"),
    ] {
        assert_eq!(catalog_probe_profile(provider), expected);
    }
}

#[tokio::test]
async fn batch_deduplicates_duplicate_local_urls_and_preserves_order() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = IsolatedBatchEnv::new(tmp.path());

    let shared_8080 = mount_single_hit_models_server("shared-8080-live", Duration::ZERO).await;
    let shared_5000 = mount_single_hit_models_server("shared-5000-live", Duration::ZERO).await;
    let url_8080 = format!("{}/v1", shared_8080.uri());
    let url_5000 = format!("{}/v1", shared_5000.uri());
    for key in ["LLAMA_CPP_BASE_URL", "MLX_BASE_URL", "LOCALAI_BASE_URL"] {
        std::env::set_var(key, &url_8080);
    }
    for key in ["TEXT_GENERATION_WEBUI_BASE_URL", "TABBYAPI_BASE_URL"] {
        std::env::set_var(key, &url_5000);
    }

    let client = seeded_models_dev(tmp.path(), json!({}));
    let order = [
        "llama-cpp",
        "text-generation-webui",
        "mlx",
        "tabbyapi",
        "localai",
    ];
    let entries = provider_catalog_entries_with_client(&order, &client).await;
    let returned: Vec<&str> = entries.iter().map(|e| e.provider.as_str()).collect();
    let firsts: Vec<Option<&str>> = entries
        .iter()
        .map(|e| e.models.first().map(String::as_str))
        .collect();
    assert_eq!(returned, order);
    assert_eq!(
        firsts,
        [
            Some("shared-8080-live"),
            Some("shared-5000-live"),
            Some("shared-8080-live"),
            Some("shared-5000-live"),
            Some("shared-8080-live"),
        ]
    );
    shared_8080.verify().await;
    shared_5000.verify().await;
}

struct MissingHeader(&'static str);

impl Match for MissingHeader {
    fn matches(&self, request: &Request) -> bool {
        !request.headers.contains_key(self.0)
    }
}

#[tokio::test]
async fn batch_does_not_share_probes_across_different_api_keys() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = IsolatedBatchEnv::new(tmp.path());

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", "Bearer fixture-token-a"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "authed-model"}]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(MissingHeader("authorization"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "anon-model"}]})),
        )
        .expect(1)
        .mount(&server)
        .await;

    let url = format!("{}/v1", server.uri());
    std::env::set_var("LLAMA_CPP_BASE_URL", &url);
    std::env::set_var("LLAMA_CPP_API_KEY", "fixture-token-a");
    std::env::set_var("MLX_BASE_URL", &url);
    std::env::set_var("LOCALAI_BASE_URL", &url);
    std::env::set_var("LOCALAI_API_KEY", "bad\nkey");

    let client = seeded_models_dev(tmp.path(), json!({}));
    let entries =
        provider_catalog_entries_with_client(&["llama-cpp", "mlx", "localai"], &client).await;
    assert_eq!(first_model(&entries, "llama-cpp"), Some("authed-model"));
    assert_eq!(first_model(&entries, "mlx"), Some("anon-model"));
    let localai_first = first_model(&entries, "localai");
    assert_ne!(localai_first, Some("authed-model"));
    assert_ne!(localai_first, Some("anon-model"));
    server.verify().await;
}

#[tokio::test]
async fn batch_primes_models_dev_once_online() {
    let _guard = test_env_lock::lock_async().await;
    let providers = ["opencode-go", "deepseek", "xai", "gemini", "nous"];
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = IsolatedBatchEnv::new(tmp.path());

    let ok_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api.json"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(60))
                .set_body_json(json!({
                    "opencode-go": {"models": {"mdev-opencode": {"tool_call": true}}},
                    "deepseek": {"models": {"mdev-deepseek": {"tool_call": true}}},
                    "xai": {"models": {"mdev-xai": {"tool_call": true}}},
                    "google": {"models": {"mdev-gemini": {"tool_call": true}}},
                    "openrouter": {"models": {"mdev-nous": {"tool_call": true}}}
                })),
        )
        .expect(1)
        .mount(&ok_server)
        .await;

    let client = ModelsDevClient::new(
        format!("{}/api.json", ok_server.uri()),
        tmp.path().join("mdev-ok.json"),
    );
    let entries = provider_catalog_entries_with_client(&providers, &client).await;
    let names: Vec<&str> = entries.iter().map(|e| e.provider.as_str()).collect();
    assert_eq!(names, providers);
    assert!(entries[0].models.iter().any(|m| m == "mdev-opencode"));
    assert!(entries[4].models.iter().any(|m| m == "mdev-nous"));
    ok_server.verify().await;
}

#[tokio::test]
async fn batch_primes_models_dev_once_when_offline_fails() {
    let _guard = test_env_lock::lock_async().await;
    let providers = ["opencode-go", "deepseek", "xai", "gemini", "nous"];
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = IsolatedBatchEnv::new(tmp.path());

    let fail_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api.json"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&fail_server)
        .await;

    let client = ModelsDevClient::new(
        format!("{}/api.json", fail_server.uri()),
        tmp.path().join("mdev-fail.json"),
    );
    let entries = provider_catalog_entries_with_client(&providers, &client).await;
    let names: Vec<&str> = entries.iter().map(|e| e.provider.as_str()).collect();
    assert_eq!(names, providers);
    let expected: Vec<String> = provider_curated_models("deepseek")
        .iter()
        .map(|m| (*m).to_string())
        .collect();
    assert_eq!(entries[1].models, expected);
    fail_server.verify().await;
}

async fn closed_loopback_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

async fn mount_single_hit_raw_server(body: &str) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .expect(1)
        .mount(&server)
        .await;
    server
}

fn config_with_custom_local(base_url: String) -> GatewayConfig {
    let mut cfg = GatewayConfig::default();
    cfg.llm_providers.insert(
        "custom-local".to_string(),
        LlmProviderConfig {
            base_url: Some(base_url),
            discover_models: true,
            ..Default::default()
        },
    );
    cfg
}

fn first_model<'a>(entries: &'a [ProviderCatalogEntry], provider: &str) -> Option<&'a str> {
    entries
        .iter()
        .find(|e| e.provider == provider)?
        .models
        .first()
        .map(String::as_str)
}

#[tokio::test]
async fn config_catalog_probes_concurrently_and_handles_bad_endpoints() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = IsolatedBatchEnv::new(tmp.path());

    let delay = Duration::from_millis(120);
    let shared = mount_single_hit_models_server("shared-cfg-model", delay).await;
    let second = mount_single_hit_models_server("ollama-live-model", delay).await;
    let bad_json = mount_single_hit_raw_server("not valid json").await;
    let closed_port = closed_loopback_port().await;

    let shared_url = format!("{}/v1", shared.uri());
    std::env::set_var("LLAMA_CPP_BASE_URL", &shared_url);
    std::env::set_var("OLLAMA_BASE_URL", format!("{}/v1", second.uri()));
    std::env::set_var("VLLM_BASE_URL", format!("{}/v1", bad_json.uri()));
    std::env::set_var(
        "SGLANG_BASE_URL",
        format!("http://127.0.0.1:{closed_port}/v1"),
    );
    std::env::set_var("GMI_API_KEY", "fixture-gmi-key");
    std::env::set_var("GMI_BASE_URL", "https://1.0.0.1/v1");

    let cfg = config_with_custom_local(shared_url);
    let client = seeded_models_dev(tmp.path(), json!({}));
    let start = Instant::now();
    let entries = provider_catalog_entries_for_config_with_client(&cfg, &client).await;
    assert!(start.elapsed() < Duration::from_secs(2));
    assert_eq!(first_model(&entries, "llama-cpp"), Some("shared-cfg-model"));
    assert_eq!(
        first_model(&entries, "custom-local"),
        Some("shared-cfg-model")
    );
    assert_eq!(
        first_model(&entries, "ollama-local"),
        Some("ollama-live-model")
    );
    assert!(first_model(&entries, "vllm").is_some());
    assert!(first_model(&entries, "sglang").is_some());
    shared.verify().await;
    second.verify().await;
    bad_json.verify().await;
}

#[tokio::test]
async fn batch_preserves_redirect_blocking_and_rejects_invalid_credentials() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let _env = IsolatedBatchEnv::new(tmp.path());

    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_url = format!("http://{}", trap.local_addr().unwrap());
    let redirect_srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", format!("{trap_url}/steal")),
        )
        .expect(1)
        .mount(&redirect_srv)
        .await;

    std::env::set_var("LLAMA_CPP_BASE_URL", format!("{}/v1", redirect_srv.uri()));
    std::env::set_var("MLX_BASE_URL", format!("{}/v1", redirect_srv.uri()));
    let bad_url = format!("http://{}@127.0.0.1:8080/v1", ["user", "pw"].join(":"));
    std::env::set_var("VLLM_BASE_URL", &bad_url);

    let client = seeded_models_dev(tmp.path(), json!({}));
    let entries =
        provider_catalog_entries_with_client(&["llama-cpp", "mlx", "vllm"], &client).await;

    assert_eq!(entries.len(), 3);
    assert!(entries[0].models.iter().any(|m| m == "local-gguf"));
    assert!(entries[1]
        .models
        .iter()
        .any(|m| m == "mlx-community/Qwen3-8B-4bit"));
    assert!(entries[2]
        .models
        .iter()
        .any(|m| m == "NousResearch/Meta-Llama-3-8B-Instruct"));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err()
    );
    redirect_srv.verify().await;

    let bad_key =
        fetch_openai_compatible_live_models("", &redirect_srv.uri(), Some("bad\nkey")).await;
    assert!(bad_key.is_empty());
}
