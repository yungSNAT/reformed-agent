// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

#[tokio::test]
async fn live_openai_compatible_catalog_fetches_loopback_with_bearer_and_blocks_redirects() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(query_param("output_modalities", "all"))
        .and(header("authorization", "Bearer catalog-secret-canary"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "live-alpha"}, {"id": "LIVE-ALPHA"}, {"id": "live-beta"}]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let models = fetch_openai_compatible_live_models(
        "",
        &format!("{}/v1", server.uri()),
        Some(" catalog-secret-canary "),
    )
    .await;
    assert_eq!(models, vec!["live-alpha", "live-beta"]);

    let trap = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_url = format!("http://{}", trap.local_addr().unwrap());
    for (route, code) in [("/r307", 307u16), ("/r308", 308u16)] {
        Mock::given(method("GET"))
            .and(path(format!("{route}/models")))
            .respond_with(
                ResponseTemplate::new(code).insert_header("location", format!("{trap_url}/steal")),
            )
            .expect(1)
            .mount(&server)
            .await;
        let out = fetch_openai_compatible_live_models(
            "",
            &format!("{}{route}", server.uri()),
            Some("catalog-secret-canary"),
        )
        .await;
        assert!(out.is_empty());
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err()
    );
    server.verify().await;
}

#[tokio::test]
async fn live_catalog_falls_back_empty_on_invalid_url_bad_key_and_deadline_overflow() {
    assert!(
        fetch_openai_compatible_live_models("", "http://example.com/v1", None)
            .await
            .is_empty()
    );
    assert!(
        fetch_openai_compatible_live_models("", " http://127.0.0.1:9/v1", None)
            .await
            .is_empty()
    );
    let server = MockServer::start().await;
    let ep = validated_catalog_endpoint(&server.uri(), &[]).unwrap();
    let policy = live_catalog_http_policy();
    assert!(
        fetch_model_catalog_ids_with_policy("", &ep, Some("   "), &policy)
            .await
            .is_empty()
    );
    assert!(
        fetch_model_catalog_ids_with_policy("", &ep, Some("bad\nkey"), &policy)
            .await
            .is_empty()
    );
    let overflow = crate::auth_http::AuthHttpPolicy::new(
        Duration::from_secs(1),
        Duration::MAX,
        1024,
        LIVE_CATALOG_USER_AGENT,
    );
    assert!(
        fetch_model_catalog_ids_with_policy("", &ep, None, &overflow)
            .await
            .is_empty()
    );
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].headers.get("authorization").is_none());
}

#[tokio::test]
async fn live_catalog_falls_back_empty_when_body_exceeds_cap() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/cap/models"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data": [{"id": "0123456789abcdef0123456789"}]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let cap_ep = validated_catalog_endpoint(&format!("{}/cap", server.uri()), &[]).unwrap();
    let small = crate::auth_http::AuthHttpPolicy::new(
        Duration::from_secs(3),
        Duration::from_secs(5),
        16,
        LIVE_CATALOG_USER_AGENT,
    );
    assert!(
        fetch_model_catalog_ids_with_policy("", &cap_ep, None, &small)
            .await
            .is_empty()
    );
    server.verify().await;
}

#[tokio::test]
async fn live_nous_catalog_fetches_loopback_and_falls_back_when_unconfigured_or_invalid() {
    let _guard = crate::test_env_lock::lock_async().await;
    let sandbox = tempfile::tempdir().unwrap();
    let _env = crate::test_env_lock::EnvGuard::capture(&[
        "HOME",
        "HERMES_HOME",
        "HERMES_AUTH_FILE",
        "HERMES_NOUS_OAUTH_FILE",
        "NOUS_API_KEY",
        "NOUS_INFERENCE_BASE_URL",
    ]);
    std::env::set_var("HOME", sandbox.path());
    std::env::set_var("HERMES_HOME", sandbox.path());
    std::env::set_var("HERMES_AUTH_FILE", sandbox.path().join("missing-auth.json"));
    std::env::remove_var("HERMES_NOUS_OAUTH_FILE");
    std::env::remove_var("NOUS_API_KEY");
    std::env::remove_var("NOUS_INFERENCE_BASE_URL");

    assert!(fetch_nous_live_models().await.is_empty());

    std::env::set_var("NOUS_API_KEY", "nous-secret-canary");
    std::env::set_var("NOUS_INFERENCE_BASE_URL", "http://example.com/v1");
    assert!(fetch_nous_live_models().await.is_empty());
    std::env::set_var(
        "NOUS_INFERENCE_BASE_URL",
        " https://inference-api.nousresearch.com/v1\n",
    );
    assert!(fetch_nous_live_models().await.is_empty());

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", "Bearer nous-secret-canary"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "nous-live-1"}]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    std::env::set_var("NOUS_INFERENCE_BASE_URL", format!("{}/v1", server.uri()));
    assert_eq!(fetch_nous_live_models().await, vec!["nous-live-1"]);
    // Outside a temporary home the test build stops before any sign-in is read.
    std::env::set_var("HOME", "/");
    assert!(fetch_nous_live_models().await.is_empty());
    server.verify().await;
}

#[tokio::test]
async fn local_override_endpoint_refuses_only_metadata_and_link_local_hosts() {
    for base_url in [
        "http://100.101.102.103:8000/v1",
        "http://0.0.0.0:8000/v1",
        "http://1.1.1.1:8000/v1",
        "http://127.1:8000/v1",
    ] {
        let endpoint = local_override_models_endpoint(base_url).await.unwrap();
        assert!(endpoint
            .as_str()
            .ends_with(":8000/v1/models?output_modalities=all"));
    }
    for base_url in [
        "http://169.254.169.254/v1",
        "http://0xa9fea9fe/v1",
        "http://100.100.100.200/v1",
        "http://metadata.google.internal/v1",
        "http://[fd00:ec2::254]/v1",
        "http://[::ffff:169.254.169.254]/v1",
        "http://[fe80::1]:8000/v1",
    ] {
        assert!(
            local_override_models_endpoint(base_url).await.is_err(),
            "accepted {base_url}"
        );
    }
}

#[tokio::test]
async fn vllm_variable_lists_its_server_and_test_builds_ask_only_this_machine() {
    let _guard = crate::test_env_lock::lock_async().await;
    let _env =
        crate::test_env_lock::EnvGuard::capture(&["HERMES_HOME", "VLLM_BASE_URL", "VLLM_API_KEY"]);
    std::env::remove_var("VLLM_API_KEY");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "served-model"}]})),
        )
        .mount(&server)
        .await;
    // Unix also reaches a loopback server through 0.0.0.0.
    for (host, requests) in [("0.0.0.0", 0), ("127.1", 1)] {
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HERMES_HOME", home.path());
        let port = server.address().port();
        std::env::set_var("VLLM_BASE_URL", format!("http://{host}:{port}/v1"));
        let client = ModelsDevClient::new(
            "http://127.0.0.1:9/unreachable",
            home.path().join("models-dev.json"),
        );
        let models = provider_model_ids_with_client("vllm", &client).await;
        assert_eq!(server.received_requests().await.unwrap().len(), requests);
        assert_eq!(
            models.iter().any(|model| model == "served-model"),
            requests == 1
        );
    }
}

#[tokio::test]
async fn refused_local_base_urls_are_reported_without_credentials() {
    use tracing::instrument::WithSubscriber as _;

    let _guard = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&["VLLM_BASE_URL"]);
    let password = concat!("fixture", "-only");
    let refused = format!("http://user:{password}@gpu-box:8000/v1");
    std::env::set_var("VLLM_BASE_URL", &refused);

    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("catalog.log");
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(std::fs::File::create(&log_path).unwrap())
        .finish();
    let models = fetch_local_override_live_models("vllm", &refused, None)
        .with_subscriber(subscriber)
        .await;
    assert!(models.is_empty());
    let log = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        log.contains("refused the base URL for vllm: invalid endpoint URL: forbidden character"),
        "{log}"
    );
    assert!(!log.contains(password), "{log}");

    let with_url = |base_url: &str| {
        let mut config = GatewayConfig::default();
        config.llm_providers.insert(
            "vllm".into(),
            LlmProviderConfig {
                base_url: Some(base_url.into()),
                ..Default::default()
            },
        );
        config
    };
    let from_variable = "Live model discovery refused VLLM_BASE_URL: \
                         invalid endpoint URL: forbidden character in authority.";
    let from_config = "Live model discovery refused base_url: \
                       invalid endpoint URL: host not allowed for a local provider.";
    for (provider, config, expected) in [
        ("vllm", GatewayConfig::default(), Some(from_variable)),
        ("vllm", with_url(""), Some(from_variable)),
        (
            "vllm",
            with_url("http://gpu-box:8000/v1"),
            Some(from_config),
        ),
        (
            "ollvm",
            with_url("http://gpu-box:8000/v1"),
            Some(from_config),
        ),
        ("vllm", with_url("http://192.168.1.50:8000/v1"), None),
        ("bf16", GatewayConfig::default(), None),
    ] {
        let refusal = local_base_url_refusal(provider, &config).await;
        assert_eq!(refusal.as_deref(), expected, "{provider}");
    }
}

#[tokio::test]
async fn huggingface_live_catalog_obeys_its_disable_switch() {
    let _guard = crate::test_env_lock::lock_async().await;
    let _env = crate::test_env_lock::EnvGuard::capture(&[
        "HERMES_HOME",
        "HERMES_HF_CATALOG_DISABLE_LIVE",
        "HF_BASE_URL",
        "HF_TOKEN",
        "HUGGINGFACE_API_KEY",
    ]);
    std::env::remove_var("HF_TOKEN");
    std::env::remove_var("HUGGINGFACE_API_KEY");
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "live-hf-model"}]})),
        )
        .mount(&server)
        .await;
    std::env::set_var("HF_BASE_URL", format!("{}/v1", server.uri()));

    for (disabled, requests) in [("1", 0), ("0", 1)] {
        // Each pass needs its own home because the listing is cached there.
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("HERMES_HOME", home.path());
        std::env::set_var("HERMES_HF_CATALOG_DISABLE_LIVE", disabled);
        let client = ModelsDevClient::new(
            "http://127.0.0.1:9/unreachable",
            home.path().join("models-dev.json"),
        );
        client.seed_cache(json!({"huggingface": {"models": {}}}));
        let models = provider_model_ids_with_client("huggingface", &client).await;
        assert_eq!(server.received_requests().await.unwrap().len(), requests);
        assert_eq!(
            models.iter().any(|model| model == "live-hf-model"),
            requests == 1
        );
    }
}

#[tokio::test]
async fn live_catalog_config_readers_reject_malformed_whitespace_before_use() {
    let _guard = crate::test_env_lock::lock_async().await;
    let _raw_env = crate::test_env_lock::EnvGuard::capture(&[
        "OLLAMA_BASE_URL",
        "DEEPINFRA_API_KEY",
        "DEEPINFRA_BASE_URL",
        "HF_BASE_URL",
    ]);
    std::env::set_var("OLLAMA_BASE_URL", " http://127.0.0.1:11434/v1\n");
    let ollama_raw = local_provider_resolved_base_url("ollama-local").unwrap();
    assert!(validated_catalog_endpoint(&ollama_raw, &[]).is_err());

    std::env::set_var("DEEPINFRA_API_KEY", "k");
    std::env::set_var("DEEPINFRA_BASE_URL", " https://api.deepinfra.com/v1\n");
    assert_eq!(openai_compatible_catalog_credentials("deepinfra"), None);

    std::env::set_var("HF_BASE_URL", " https://router.huggingface.co/v1\n");
    let (hf_raw, _) = resolve_huggingface_catalog_endpoint_and_token().unwrap();
    assert!(validated_catalog_endpoint(&hf_raw, &[]).is_err());
}

#[cfg(any(unix, windows))]
#[test]
fn non_unicode_catalogue_overrides_never_select_another_host() {
    let _guard = crate::test_env_lock::lock();
    let _vars = crate::test_env_lock::EnvGuard::capture(&[
        "OLLAMA_BASE_URL",
        "DEEPINFRA_API_KEY",
        "DEEPINFRA_BASE_URL",
        "HF_BASE_URL",
        "HUGGINGFACE_BASE_URL",
    ]);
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
    std::env::set_var("DEEPINFRA_API_KEY", "fixture");
    std::env::set_var("HUGGINGFACE_BASE_URL", "https://secondary.example/v1");
    for key in ["OLLAMA_BASE_URL", "DEEPINFRA_BASE_URL", "HF_BASE_URL"] {
        std::env::set_var(key, &invalid);
    }
    assert!(local_provider_resolved_base_url("ollama-local").is_none());
    assert!(openai_compatible_catalog_credentials("deepinfra").is_none());
    assert!(resolve_huggingface_catalog_endpoint_and_token().is_none());
    std::env::set_var("HF_BASE_URL", "");
    assert_eq!(
        resolve_huggingface_catalog_endpoint_and_token().unwrap().0,
        "https://secondary.example/v1"
    );
}

async fn run_live_catalog_proxy_child() {
    let ctl = reqwest::Client::builder()
        .build()
        .unwrap()
        .get("http://127.0.0.1:9/ctl")
        .send()
        .await
        .unwrap();
    assert_eq!(ctl.status(), reqwest::StatusCode::OK);

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(query_param("output_modalities", "all"))
        .and(header("authorization", "Bearer proxy-test-key"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "loop-model"}]})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let out = fetch_openai_compatible_live_models("", &server.uri(), Some("proxy-test-key")).await;
    assert_eq!(out, vec!["loop-model"]);
    server.verify().await;
}

async fn spawn_catalog_proxy_trap(
    hits: Arc<AtomicUsize>,
) -> (String, tokio::task::JoinHandle<TcpListener>) {
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let srv = tokio::spawn(async move {
        let (mut sock, _) = proxy.accept().await.unwrap();
        hits.fetch_add(1, Ordering::SeqCst);
        let mut buf = [0u8; 512];
        let _ = sock.read(&mut buf).await;
        let _ = sock
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
            .await;
        let _ = sock.shutdown().await;
        proxy
    });
    (proxy_url, srv)
}

#[tokio::test]
async fn live_catalog_bypasses_proxy_for_loopback_in_subprocess() {
    const MARKER: &str = "LIVE_CATALOG_PROXY_CHILD_OK";
    if std::env::var_os("HERMES_CLI_CATALOG_PROXY_CHILD").is_some() {
        run_live_catalog_proxy_child().await;
        println!("{MARKER}");
        return;
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let (proxy_url, proxy_srv) = spawn_catalog_proxy_trap(Arc::clone(&hits)).await;
    let exe = std::env::current_exe().unwrap(); // nosemgrep: rust.lang.security.current-exe.current-exe
    let (_, module) = module_path!().split_once("::").unwrap();
    let test_name = format!("{module}::live_catalog_bypasses_proxy_for_loopback_in_subprocess");
    let out = tokio::process::Command::new(&exe)
        .args(["--exact", &test_name, "--nocapture", "--color=never"])
        .env_remove("REQUEST_METHOD")
        .env("HERMES_CLI_CATALOG_PROXY_CHILD", "1")
        .env("HTTP_PROXY", &proxy_url)
        .env("HTTPS_PROXY", &proxy_url)
        .env("ALL_PROXY", &proxy_url)
        .env("NO_PROXY", "")
        .env("no_proxy", "")
        .kill_on_drop(true)
        .output()
        .await
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains(MARKER));
    let trap = tokio::time::timeout(Duration::from_secs(2), proxy_srv)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), trap.accept())
            .await
            .is_err()
    );
}
