// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

use super::*;

const QWEN_TEST_ENV_VARS: [&str; 4] = [
    "HERMES_QWEN_CLI_AUTH_FILE",
    "HERMES_QWEN_OAUTH_TOKEN_URL",
    "HERMES_QWEN_OAUTH_CLIENT_ID",
    "HERMES_QWEN_BASE_URL",
];

fn clean_qwen_env() -> crate::test_env_lock::EnvGuard {
    let guard = crate::test_env_lock::EnvGuard::capture(&QWEN_TEST_ENV_VARS);
    for key in QWEN_TEST_ENV_VARS {
        std::env::remove_var(key);
    }
    guard
}

fn sample_qwen_tokens(refresh: Option<&str>) -> QwenCliTokens {
    QwenCliTokens {
        access_token: "old-access".to_string(),
        refresh_token: refresh.map(str::to_string), // nosemgrep: codacy.yaml.security.hard-coded-tokens
        token_type: "Bearer".to_string(),
        resource_url: "portal.example.test".to_string(),
        expiry_date: Some(1_000),
    }
}

fn build_userinfo_url(scheme: &str, user: &str, secret: Option<&str>, host: &str) -> String {
    let mut out = format!("{scheme}://{user}");
    if let Some(pw) = secret {
        out.push(':');
        out.push_str(pw);
    }
    out.push('@');
    out.push_str(host);
    out
}

fn http_json_200(body: &str) -> Vec<u8> {
    let len = body.len();
    format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {len}\r\n\
         Connection: close\r\n\r\n\
         {body}"
    )
    .into_bytes()
}

fn parse_expected_http_len(buf: &[u8]) -> Option<usize> {
    let pos = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header_end = pos + 4;
    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let content_len = headers
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    Some(header_end + content_len)
}

async fn read_http_request(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    let mut expected_total = None;
    while buf.len() < 16 * 1024 {
        let Ok(n) = stream.read(&mut tmp).await else {
            break;
        };
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        expected_total = expected_total.or_else(|| parse_expected_http_len(&buf));
        if expected_total.is_some_and(|need| buf.len() >= need) {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn spawn_one_shot_server(
    response: Vec<u8>,
) -> (String, Arc<AtomicUsize>, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let task_hits = Arc::clone(&hits);
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept client");
        task_hits.fetch_add(1, Ordering::SeqCst);
        let req = read_http_request(&mut stream).await;
        let _ = stream.write_all(&response).await;
        let _ = stream.shutdown().await;
        req
    });
    (format!("http://{addr}/token"), hits, handle)
}

async fn spawn_chunked_server(chunks: Vec<Vec<u8>>) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener addr");
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept client");
        let _ = read_http_request(&mut stream).await;
        let head = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
        if stream.write_all(head).await.is_err() {
            return;
        }
        for chunk in chunks {
            let frame_head = format!("{:x}\r\n", chunk.len());
            if stream.write_all(frame_head.as_bytes()).await.is_err()
                || stream.write_all(&chunk).await.is_err()
                || stream.write_all(b"\r\n").await.is_err()
                || stream.flush().await.is_err()
            {
                return;
            }
        }
        let _ = stream.write_all(b"0\r\n\r\n").await;
        let _ = stream.shutdown().await;
    });
    (format!("http://{addr}/token"), handle)
}

fn padded_qwen_token_json(total_bytes: usize, access_token: &str) -> String {
    let prefix = format!(
        r#"{{"access_token":"{access_token}","refresh_token":"new-ref","expires_in":3600,"pad":""#
    );
    let suffix = r#""}"#;
    let pad_len = total_bytes - prefix.len() - suffix.len();
    let body = format!("{prefix}{}{suffix}", "a".repeat(pad_len));
    assert_eq!(body.len(), total_bytes);
    body
}

#[test]
fn validate_qwen_token_url_accepts_https_and_loopback_http() {
    let cases = [
        (QWEN_OAUTH_TOKEN_URL, false),
        ("https://example.com:8443/oauth/token", false),
        ("http://127.0.0.1:8080/token", true),
        ("http://localhost:8080/token", true),
        ("http://localhost.:8080/token", true),
        ("http://[::1]:8080/token", true),
        ("https://127.0.0.1:8443/token", true),
    ];
    for (raw, expected_loopback) in cases {
        let (url, is_loopback) =
            validate_qwen_token_url(raw).unwrap_or_else(|e| panic!("expected ok for {raw}: {e}"));
        assert_eq!(is_loopback, expected_loopback, "{raw}");
        assert!(url.host_str().is_some(), "{raw}");
        if raw.contains("localhost.") {
            assert_eq!(url.host_str(), Some("localhost"));
        }
    }
}

#[test]
fn validate_qwen_token_url_rejects_foreign_http_bad_schemes_and_userinfo() {
    let user_pass = build_userinfo_url("https", "user", Some("pass"), "example.com/token");
    let user_only = build_userinfo_url("https", "user", None, "example.com/token");
    let pass_only = build_userinfo_url("https", "", Some("pass"), "example.com/token");
    let loopback_creds = build_userinfo_url("http", "user", Some("pass"), "127.0.0.1:8080/token");
    let cases = [
        ("http://example.com/token", "https"),
        ("http://0.0.0.0:8080/token", "https"),
        ("http://169.254.169.254/latest/meta-data", "https"),
        ("http://localhost.example.com/token", "https"),
        ("ftp://example.com/token", "http or https"),
        ("file:///etc/passwd", "http or https"),
        ("", "invalid endpoint URL"),
        ("   ", "invalid endpoint URL"),
        ("not-a-url", "invalid endpoint URL"),
        ("https://", "invalid endpoint URL"),
        ("http://:8080/token", "invalid endpoint URL"),
        (user_pass.as_str(), "credentials"),
        (user_only.as_str(), "credentials"),
        (pass_only.as_str(), "credentials"),
        (loopback_creds.as_str(), "credentials"),
    ];
    for (raw, expected_fragment) in cases {
        let Err(err) = validate_qwen_token_url(raw) else {
            panic!("expected error for {raw}");
        };
        assert!(matches!(err, AgentError::Config(_)), "expected Config for {raw}, got {err:?}");
        let msg = err.to_string();
        assert!(
            msg.contains(expected_fragment),
            "expected '{expected_fragment}' in '{msg}' for {raw}"
        );
    }
}

#[test]
fn build_qwen_oauth_client_handles_loopback_and_timeout_bounds() {
    assert!(build_qwen_oauth_client(30.0, false).is_ok());
    assert!(build_qwen_oauth_client(f64::NAN, true).is_ok());
    assert!(build_qwen_oauth_client(-1.0, true).is_ok());
    assert!(build_qwen_oauth_client(500.0, false).is_ok());
}

#[test]
fn parse_refreshed_qwen_tokens_bounds_and_defaults_expiry() {
    let base = sample_qwen_tokens(Some("old-ref"));
    for large in [i64::MAX, i64::MAX / 1_000] {
        let body = format!(r#"{{"access_token":"tok","expires_in":{large}}}"#);
        let parsed = parse_refreshed_qwen_tokens(&body, &base, "old-ref".into())
            .expect("large expires_in must saturate");
        assert_eq!(parsed.expiry_date, Some(i64::MAX), "large={large}");
    }
    for non_positive in [0_i64, -5] {
        let body = format!(r#"{{"access_token":"tok","expires_in":{non_positive}}}"#);
        let before = jiff::Timestamp::now().as_millisecond();
        let parsed = parse_refreshed_qwen_tokens(&body, &base, "old-ref".into())
            .expect("non-positive expires_in clamped to 1s");
        let after = jiff::Timestamp::now().as_millisecond();
        let expiry = parsed.expiry_date.expect("expiry");
        assert!(
            expiry >= before + 1_000 && expiry <= after + 1_000,
            "non_positive={non_positive}, expiry={expiry}, before={before}, after={after}"
        );
    }
    let before = jiff::Timestamp::now().as_millisecond();
    let default_tok = parse_refreshed_qwen_tokens(r#"{"access_token":"tok"}"#, &base, "ref".into())
        .expect("omitted expires_in uses 6h default");
    let after = jiff::Timestamp::now().as_millisecond();
    let six_hours_ms = 6 * 60 * 60 * 1_000;
    let expiry = default_tok.expiry_date.expect("expiry");
    assert!(expiry >= before + six_hours_ms && expiry <= after + six_hours_ms);
    assert!(default_tok.refresh_token.as_deref() == Some("ref"));
    assert_eq!(default_tok.token_type, base.token_type);
    assert_eq!(default_tok.resource_url, base.resource_url);
}

#[tokio::test]
async fn refresh_qwen_rejects_foreign_http_url_before_request() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = clean_qwen_env();
    std::env::set_var("HERMES_QWEN_OAUTH_TOKEN_URL", "http://example.com/token");

    let tokens = sample_qwen_tokens(Some("old-ref"));
    let err = refresh_qwen_cli_tokens(&tokens, 10.0)
        .await
        .expect_err("foreign http must be refused");
    assert!(matches!(err, AgentError::Config(_)), "got {err:?}");
    assert!(err.to_string().contains("https"), "{err}");
}

#[tokio::test]
async fn refresh_qwen_refuses_302_redirect_without_contacting_target() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = clean_qwen_env();
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_file = dir.path().join("oauth_creds.json");
    std::env::set_var("HERMES_QWEN_CLI_AUTH_FILE", &auth_file);

    let target_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind target listener");
    let target_addr = target_listener.local_addr().expect("target addr");
    let target_hits = Arc::new(AtomicUsize::new(0));
    let target_hits_task = Arc::clone(&target_hits);
    let target_task = tokio::spawn(async move {
        if let Ok((_stream, _)) = target_listener.accept().await {
            target_hits_task.fetch_add(1, Ordering::SeqCst);
        }
    });

    let redirect_resp = format!(
        "HTTP/1.1 302 Found\r\n\
         Location: http://{target_addr}/steal\r\n\
         Content-Length: 0\r\n\
         Connection: close\r\n\r\n"
    );
    let (token_url, primary_hits, primary_task) =
        spawn_one_shot_server(redirect_resp.into_bytes()).await;
    std::env::set_var("HERMES_QWEN_OAUTH_TOKEN_URL", &token_url);

    let tokens = sample_qwen_tokens(Some("secret-ref-value"));
    let err = refresh_qwen_cli_tokens(&tokens, 10.0)
        .await
        .expect_err("302 redirect must fail");
    let _ = primary_task.await.expect("primary server task");
    tokio::task::yield_now().await;
    target_task.abort();

    assert!(matches!(err, AgentError::AuthFailed(_)), "got {err:?}");
    let msg = err.to_string();
    assert!(msg.contains("refused redirect") && msg.contains("302"), "{msg}");
    assert_eq!(primary_hits.load(Ordering::SeqCst), 1);
    assert_eq!(target_hits.load(Ordering::SeqCst), 0);
    assert!(!auth_file.exists());
}

#[tokio::test]
async fn refresh_qwen_accepts_valid_json_end_to_end() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = clean_qwen_env();
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_file = dir.path().join("oauth_creds.json");
    std::env::set_var("HERMES_QWEN_CLI_AUTH_FILE", &auth_file);
    std::env::set_var("HERMES_QWEN_OAUTH_CLIENT_ID", "custom-client");

    let body = serde_json::json!({
        "access_token": "fresh-access",
        "refresh_token": "fresh-refresh",
        "token_type": "Bearer",
        "resource_url": "portal.qwen.ai",
        "expires_in": 3600
    })
    .to_string();
    let (token_url, hits, server_task) = spawn_one_shot_server(http_json_200(&body)).await;
    std::env::set_var("HERMES_QWEN_OAUTH_TOKEN_URL", &token_url);

    let tokens = sample_qwen_tokens(Some("old-ref"));
    let before_ms = jiff::Timestamp::now().as_millisecond();
    let refreshed = refresh_qwen_cli_tokens(&tokens, 10.0)
        .await
        .expect("refresh should succeed");
    let after_ms = jiff::Timestamp::now().as_millisecond();
    let raw_req = server_task.await.expect("server task");

    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(raw_req.starts_with("POST /token HTTP/1.1"));
    assert!(raw_req.contains("grant_type=refresh_token"));
    assert!(raw_req.contains("refresh_token=old-ref"));
    assert!(raw_req.contains("client_id=custom-client"));
    assert!(refreshed.access_token == "fresh-access");
    assert!(refreshed.refresh_token.as_deref() == Some("fresh-refresh"));
    let expiry_ms = refreshed.expiry_date.expect("expiry_date");
    assert!(
        expiry_ms >= before_ms + 3_600_000 && expiry_ms <= after_ms + 3_600_000,
        "expiry_ms={expiry_ms}, before={before_ms}, after={after_ms}"
    );
    let persisted = read_qwen_cli_tokens().expect("persisted tokens");
    assert!(persisted.access_token == "fresh-access");
}

#[tokio::test]
async fn refresh_qwen_accepts_exact_max_bytes_and_rejects_max_plus_one() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = clean_qwen_env();
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_file = dir.path().join("oauth_creds.json");
    std::env::set_var("HERMES_QWEN_CLI_AUTH_FILE", &auth_file);

    let exact_body = padded_qwen_token_json(MAX_QWEN_TOKEN_RESPONSE_BYTES, "exact-cap-token");
    let (exact_url, _, exact_task) = spawn_one_shot_server(http_json_200(&exact_body)).await;
    std::env::set_var("HERMES_QWEN_OAUTH_TOKEN_URL", &exact_url);
    let tokens = sample_qwen_tokens(Some("old-ref"));
    let refreshed = refresh_qwen_cli_tokens(&tokens, 10.0)
        .await
        .expect("exact 64 KiB body must succeed");
    let _ = exact_task.await;
    assert!(refreshed.access_token == "exact-cap-token");

    let over_body = padded_qwen_token_json(MAX_QWEN_TOKEN_RESPONSE_BYTES + 1, "over-cap-token");
    let (over_url, _, over_task) = spawn_one_shot_server(http_json_200(&over_body)).await;
    std::env::set_var("HERMES_QWEN_OAUTH_TOKEN_URL", &over_url);
    let err = refresh_qwen_cli_tokens(&tokens, 10.0)
        .await
        .expect_err("64 KiB + 1 body must fail");
    let _ = over_task.await;
    assert!(matches!(err, AgentError::AuthFailed(_)), "got {err:?}");
    assert!(err.to_string().contains("exceeded maximum size"), "{err}");
}

#[tokio::test]
async fn refresh_qwen_handles_chunked_exact_cap_and_rejects_chunked_overflow() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = clean_qwen_env();
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_file = dir.path().join("oauth_creds.json");
    std::env::set_var("HERMES_QWEN_CLI_AUTH_FILE", &auth_file);

    let exact_body = padded_qwen_token_json(MAX_QWEN_TOKEN_RESPONSE_BYTES, "chunked-exact-token");
    let (left, right) = exact_body.as_bytes().split_at(MAX_QWEN_TOKEN_RESPONSE_BYTES / 2);
    let (exact_url, exact_task) = spawn_chunked_server(vec![left.to_vec(), right.to_vec()]).await;
    std::env::set_var("HERMES_QWEN_OAUTH_TOKEN_URL", &exact_url);
    let tokens = sample_qwen_tokens(Some("old-ref"));
    let refreshed = refresh_qwen_cli_tokens(&tokens, 10.0)
        .await
        .expect("chunked exact 64 KiB body must succeed");
    let _ = exact_task.await;
    assert!(refreshed.access_token == "chunked-exact-token");

    let mut overflow_chunks = vec![vec![b'a'; 16 * 1024]; 4];
    overflow_chunks.push(vec![b'b']);
    let (over_url, over_task) = spawn_chunked_server(overflow_chunks).await;
    std::env::set_var("HERMES_QWEN_OAUTH_TOKEN_URL", &over_url);
    let err = refresh_qwen_cli_tokens(&tokens, 10.0)
        .await
        .expect_err("chunked overflow must fail");
    let _ = over_task.await;
    assert!(matches!(err, AgentError::AuthFailed(_)), "got {err:?}");
    assert!(err.to_string().contains("exceeded maximum size"), "{err}");
}

#[tokio::test]
async fn refresh_qwen_rejects_invalid_utf8_and_truncated_stream() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = clean_qwen_env();
    let dir = tempfile::tempdir().expect("tempdir");
    let auth_file = dir.path().join("oauth_creds.json");
    std::env::set_var("HERMES_QWEN_CLI_AUTH_FILE", &auth_file);
    let tokens = sample_qwen_tokens(Some("old-ref"));

    let mut invalid_utf8_resp =
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n".to_vec();
    invalid_utf8_resp.extend_from_slice(&[0xff, 0xfe, 0xfd, 0xfc]);
    let (utf8_url, _, utf8_task) = spawn_one_shot_server(invalid_utf8_resp).await;
    std::env::set_var("HERMES_QWEN_OAUTH_TOKEN_URL", &utf8_url);
    let utf8_err = refresh_qwen_cli_tokens(&tokens, 10.0)
        .await
        .expect_err("invalid UTF-8 must fail");
    let _ = utf8_task.await;
    assert!(matches!(utf8_err, AgentError::AuthFailed(_)), "got {utf8_err:?}");
    assert!(utf8_err.to_string().contains("not valid UTF-8"), "{utf8_err}");

    let truncated_resp =
        b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort".to_vec();
    let (trunc_url, _, trunc_task) = spawn_one_shot_server(truncated_resp).await;
    std::env::set_var(
        "HERMES_QWEN_OAUTH_TOKEN_URL",
        format!("{trunc_url}?secret=SENTINEL_QS"),
    );
    let trunc_err = refresh_qwen_cli_tokens(&tokens, 10.0)
        .await
        .expect_err("truncated stream must fail");
    let _ = trunc_task.await;
    assert!(matches!(trunc_err, AgentError::AuthFailed(_)), "got {trunc_err:?}");
    let trunc_msg = trunc_err.to_string();
    assert!(trunc_msg.contains("Qwen OAuth refresh read failed"), "{trunc_msg}");
    assert!(!trunc_msg.contains("SENTINEL_QS"), "leaked query: {trunc_msg}");
}

#[tokio::test]
async fn refresh_qwen_strips_url_query_from_send_error() {
    let _lock = crate::test_env_lock::lock_async().await;
    let _env = clean_qwen_env();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let closed_addr = listener.local_addr().expect("local addr");
    drop(listener);
    std::env::set_var(
        "HERMES_QWEN_OAUTH_TOKEN_URL",
        format!("http://{closed_addr}/token?secret=SENTINEL_QS"),
    );

    let tokens = sample_qwen_tokens(Some("old-ref"));
    let err = refresh_qwen_cli_tokens(&tokens, 5.0)
        .await
        .expect_err("closed loopback port must fail");
    assert!(matches!(err, AgentError::AuthFailed(_)), "got {err:?}");
    let msg = err.to_string();
    assert!(msg.contains("Qwen OAuth refresh failed:"), "{msg}");
    assert!(!msg.contains("SENTINEL_QS"), "leaked query: {msg}");
}
