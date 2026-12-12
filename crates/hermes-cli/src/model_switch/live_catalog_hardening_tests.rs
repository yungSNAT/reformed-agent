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
        fetch_openai_compatible_live_models("http://example.com/v1", None)
            .await
            .is_empty()
    );
    assert!(
        fetch_openai_compatible_live_models(" http://127.0.0.1:9/v1", None)
            .await
            .is_empty()
    );
    let server = MockServer::start().await;
    let ep = validated_catalog_endpoint(&server.uri(), &[]).unwrap();
    let policy = live_catalog_http_policy();
    assert!(fetch_model_catalog_ids_with_policy(&ep, Some("   "), &policy)
        .await
        .is_empty());
    assert!(
        fetch_model_catalog_ids_with_policy(&ep, Some("bad\nkey"), &policy)
            .await
            .is_empty()
    );
    let overflow = crate::auth_http::AuthHttpPolicy::new(
        Duration::from_secs(1),
        Duration::MAX,
        1024,
        LIVE_CATALOG_USER_AGENT,
    );
    assert!(fetch_model_catalog_ids_with_policy(&ep, None, &overflow)
        .await
        .is_empty());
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
    assert!(fetch_model_catalog_ids_with_policy(&cap_ep, None, &small)
        .await
        .is_empty());
    server.verify().await;
}

#[tokio::test]
async fn live_nous_catalog_fetches_loopback_and_falls_back_when_unconfigured_or_invalid() {
    let _guard = crate::test_env_lock::lock_async().await;
    let sandbox = tempfile::tempdir().unwrap();
    let _env = crate::test_env_lock::EnvGuard::capture(&[
        "HERMES_HOME",
        "HERMES_AUTH_FILE",
        "HERMES_NOUS_OAUTH_FILE",
        "NOUS_API_KEY",
        "NOUS_INFERENCE_BASE_URL",
    ]);
    std::env::set_var("HERMES_HOME", sandbox.path());
    std::env::set_var(
        "HERMES_AUTH_FILE",
        sandbox.path().join("missing-auth.json"),
    );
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
    server.verify().await;
}

#[tokio::test]
async fn live_catalog_config_readers_preserve_malformed_whitespace() {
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
    let (di_raw, _) = openai_compatible_catalog_credentials("deepinfra").unwrap();
    assert!(validated_catalog_endpoint(&di_raw, &[]).is_err());

    std::env::set_var("HF_BASE_URL", " https://router.huggingface.co/v1\n");
    let (hf_raw, _) = resolve_huggingface_catalog_endpoint_and_token();
    assert!(validated_catalog_endpoint(&hf_raw, &[]).is_err());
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
    let out = fetch_openai_compatible_live_models(&server.uri(), Some("proxy-test-key")).await;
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
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains(MARKER));
    let trap = tokio::time::timeout(Duration::from_secs(2), proxy_srv)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(tokio::time::timeout(Duration::from_millis(50), trap.accept())
        .await
        .is_err());
}
