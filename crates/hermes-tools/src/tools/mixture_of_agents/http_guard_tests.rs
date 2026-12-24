use crate::backends::browser::http_guard_tests::{
    chunked_http_reply, raw_http_reply, spawn_counting_sink, spawn_raw_http_server,
};

use super::tests::{EnvGuard, ENV_LOCK};
use super::*;

#[test]
fn moa_config_validates_base_url_and_applies_sampling_defaults() {
    let (base_url, loopback) =
        http_ops::resolve_validated_base_url_with(&json!({"base_url": "   "}), |_| None)
            .expect("blank base_url uses default");
    assert_eq!(base_url, DEFAULT_MOA_BASE_URL);
    assert!(!loopback.is_loopback);

    let local_cfg = MoaRuntimeConfig::from_params(&json!({
        "base_url": "http://localhost:8080/v1/"
    }))
    .expect("localhost config");
    assert_eq!(local_cfg.base_url, "http://localhost:8080/v1");
    assert!(local_cfg.loopback.is_loopback);
    assert_eq!(local_cfg.loopback.localhost_port, Some(8080));

    let user = "moa_user";
    let pass = "moa_pass";
    let with_creds = format!("https://{user}:{pass}@api.example.com/v1");
    for bad in [
        "http://api.example.com/v1",
        "ftp://127.0.0.1:8080/v1",
        "http://2130706433:8080/v1",
        "https://api.example.com/v1?x=1",
        "https://api.example.com/v1#frag",
        "https://api.example.com/\r\n",
        with_creds.as_str(),
    ] {
        let err = MoaRuntimeConfig::from_params(&json!({"base_url": bad}))
            .expect_err("invalid base_url must fail");
        assert!(
            matches!(err, ToolError::InvalidParams(ref msg) if msg.contains("Invalid base_url")),
            "unexpected error for {bad}: {err:?}"
        );
    }
    let env_err = http_ops::resolve_validated_base_url_with(&json!({}), |key| {
        (key == "HERMES_MOA_BASE_URL").then(|| "http://api.example.com/v1\r\n".to_string())
    })
    .expect_err("env base_url control chars and http rejected");
    assert!(matches!(env_err, ToolError::InvalidParams(_)));
}

#[tokio::test]
async fn moa_blocks_redirects_without_forwarding_bearer_token() {
    let (sink_addr, sink) = spawn_counting_sink().await;
    let redirect = raw_http_reply(
        "302 Found",
        &format!("Location: http://{sink_addr}/steal\r\n"),
        b"moved",
    );
    let (addr, server) = spawn_raw_http_server(vec![redirect]).await;
    let base = format!("http://{addr}");
    let client = build_http_client(http_ops::moa_client_builder(
        LoopbackTarget {
            is_loopback: true,
            localhost_port: None,
        },
        Duration::from_secs(5),
    ))
    .expect("moa client");
    let err = http_ops::send_chat_completion(
        &client,
        http_ops::ChatCompletionArgs {
            base_url: &base,
            api_key: "fixture-moa-secret",
            model: "ref-a",
            messages: vec![json!({"role": "user", "content": "hi"})],
            temperature: 0.5,
            max_tokens: 64,
        },
    )
    .await
    .expect_err("302 redirect rejected");
    assert!(err.contains("API error (302"), "{err}");
    assert_eq!(server.await.expect("server join"), 1);
    assert_eq!(
        sink.await.expect("sink join"),
        0,
        "redirect sink must not be hit"
    );
}

fn moa_args<'a>(base_url: &'a str) -> http_ops::ChatCompletionArgs<'a> {
    http_ops::ChatCompletionArgs {
        base_url,
        api_key: "fixture-key",
        model: "ref-a",
        messages: vec![json!({"role": "user", "content": "q"})],
        temperature: 0.5,
        max_tokens: 32,
    }
}

#[tokio::test]
async fn moa_bounds_oversized_content_length_and_chunked_responses() {
    let (addr, server) = spawn_raw_http_server(vec![
        raw_http_reply("200 OK", "Content-Type: application/json\r\n", &[b' '; 64]),
        chunked_http_reply(
            "200 OK",
            &[b"{\"choices\":", b"[{\"message\":{\"content\":\"hi\"}}]}"],
        ),
    ])
    .await;
    let base = format!("http://localhost:{}", addr.port());
    let client = build_http_client(http_ops::moa_client_builder(
        LoopbackTarget {
            is_loopback: true,
            localhost_port: Some(addr.port()),
        },
        Duration::from_secs(5),
    ))
    .expect("moa localhost client");

    let cl_err = http_ops::send_chat_completion_with_limits(&client, moa_args(&base), 32, 16)
        .await
        .expect_err("oversized content-length");
    assert!(cl_err.contains("exceeded 32-byte limit"), "{cl_err}");

    let chunk_err = http_ops::send_chat_completion_with_limits(&client, moa_args(&base), 32, 16)
        .await
        .expect_err("oversized chunked body");
    assert!(chunk_err.contains("exceeded 32-byte limit"), "{chunk_err}");
    assert_eq!(server.await.expect("server join"), 2);
}

#[tokio::test]
async fn moa_rejects_invalid_json_missing_content_and_truncates_errors() {
    let (addr, server) = spawn_raw_http_server(vec![
        raw_http_reply("200 OK", "Content-Type: application/json\r\n", b"not-json"),
        raw_http_reply("200 OK", "Content-Type: application/json\r\n", b"{}"),
        raw_http_reply("500 Internal Server Error", "", b"0123456789abcdefOVERFLOW"),
    ])
    .await;
    let base = format!("http://{addr}");
    let client = build_http_client(http_ops::moa_client_builder(
        LoopbackTarget {
            is_loopback: true,
            localhost_port: None,
        },
        Duration::from_secs(5),
    ))
    .expect("moa ipv4 client");

    let parse_err = http_ops::send_chat_completion_with_limits(&client, moa_args(&base), 64, 16)
        .await
        .expect_err("invalid json");
    assert!(parse_err.contains("failed to parse"), "{parse_err}");

    let missing_err = http_ops::send_chat_completion_with_limits(&client, moa_args(&base), 64, 16)
        .await
        .expect_err("missing content");
    assert!(missing_err.contains("message.content"), "{missing_err}");

    let clipped_err = http_ops::send_chat_completion_with_limits(&client, moa_args(&base), 64, 16)
        .await
        .expect_err("clipped 500 error");
    assert!(clipped_err.contains("...[truncated]"), "{clipped_err}");
    assert_eq!(server.await.expect("server join"), 3);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let closed_base = format!("http://{}", listener.local_addr().expect("addr"));
    drop(listener);
    let conn_err =
        http_ops::send_chat_completion_with_limits(&client, moa_args(&closed_base), 64, 16)
            .await
            .expect_err("closed port fails");
    assert!(conn_err.starts_with("request failed:"), "{conn_err}");
}

#[tokio::test]
async fn moa_execute_reports_insufficient_references_and_aggregator_failure() {
    let _env_lock = ENV_LOCK.lock().await;
    let _key = EnvGuard::set("HERMES_MOA_API_KEY", "fixture-key");
    let ok_ref = br#"{"choices":[{"message":{"content":"ref answer"}}]}"#;
    let (addr, server) = spawn_raw_http_server(vec![
        raw_http_reply("500 Internal Server Error", "", b"ref down"),
        raw_http_reply("200 OK", "Content-Type: application/json\r\n", ok_ref),
        raw_http_reply("502 Bad Gateway", "", b"agg down"),
    ])
    .await;
    let handler = MixtureOfAgentsHandler;
    let params = json!({
        "prompt": "test failures",
        "reference_models": ["ref-a"],
        "aggregator_model": "agg",
        "base_url": format!("http://localhost:{}", addr.port()),
        "min_successful_references": 1,
        "max_retries": 1,
        "timeout_secs": 5
    });

    let insuff: Value =
        serde_json::from_str(&handler.execute(params.clone()).await.expect("insuff json"))
            .expect("parse insuff");
    assert_eq!(insuff["success"], false);
    assert!(insuff["error"]
        .as_str()
        .expect("err str")
        .contains("Insufficient successful"));

    let agg_fail: Value =
        serde_json::from_str(&handler.execute(params).await.expect("agg fail json"))
            .expect("parse agg fail");
    assert_eq!(agg_fail["success"], false);
    assert!(agg_fail["error"]
        .as_str()
        .expect("err str")
        .contains("Aggregator model failed"));
    assert_eq!(server.await.expect("server join"), 3);
}
