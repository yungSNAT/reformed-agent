// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::http_guard::{
    build_minimax_client, finalize_minimax_client, redact_secret, validate_minimax_base_url,
};
use super::*;

#[path = "response_tests.rs"]
mod responses;

async fn async_tempdir() -> tempfile::TempDir {
    tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .expect("join tempdir")
        .expect("create tempdir")
}

fn backend_with_key(api_key: &str, url: &str) -> MiniMaxTtsBackend {
    let client = Client::builder();
    let settings = MiniMaxVoiceSettings::default();
    MiniMaxTtsBackend::with_config(client, api_key, url, DEFAULT_MINIMAX_MODEL, settings)
}

fn loopback_backend(base: &str) -> MiniMaxTtsBackend {
    backend_with_key("loopback-only", &format!("{base}/v1/t2a_v2"))
}

fn backend_from_env(api_key: &str, base_url: &str, proxy: Option<&str>) -> MiniMaxTtsBackend {
    let mut vars = vec![
        ("MINIMAX_API_KEY", Some(Path::new(api_key))),
        ("MINIMAX_BASE_URL", Some(Path::new(base_url))),
        ("MINIMAX_MODEL", Some(Path::new(DEFAULT_MINIMAX_MODEL))),
    ];
    if let Some(proxy_url) = proxy {
        vars.extend([
            ("HTTP_PROXY", Some(Path::new(proxy_url))),
            ("http_proxy", Some(Path::new(proxy_url))),
            ("NO_PROXY", Some(Path::new(""))),
            ("no_proxy", Some(Path::new(""))),
        ]);
    }
    crate::test_env::with_env(&vars, MiniMaxTtsBackend::from_env)
}

fn ok_audio_reply(hex: &str) -> ResponseTemplate {
    let body = json!({"base_resp": {"status_code": 0}, "data": {"audio": hex}});
    ResponseTemplate::new(200).set_body_json(body)
}

async fn start_mock_post(tmpl: ResponseTemplate, expected: u64, auth: Option<&str>) -> MockServer {
    let server = MockServer::start().await;
    let mut mock = Mock::given(method("POST")).and(path("/v1/t2a_v2"));
    if let Some(expected_auth) = auth {
        mock = mock.and(header("authorization", expected_auth));
    }
    mock.respond_with(tmpl)
        .expect(expected)
        .mount(&server)
        .await;
    server
}

fn loopback_addr(addr: SocketAddr) -> MiniMaxTtsBackend {
    loopback_backend(&format!("http://{addr}"))
}

async fn synth_err(backend: &MiniMaxTtsBackend, text: &str, out: Option<&str>) -> String {
    match backend.synthesize(text, None, None, out, None).await {
        Err(ToolError::ExecutionFailed(msg)) => msg,
        other => panic!("expected ExecutionFailed, got {other:?}"),
    }
}

async fn assert_synthesizes_bytes(
    backend: &MiniMaxTtsBackend,
    voice: Option<&str>,
    expected: &[u8],
) -> (PathBuf, String) {
    let dir = async_tempdir().await;
    let output = dir.path().join("speech.mp3");
    let out_str = output.to_str().expect("utf8 output path");
    let raw = backend
        .synthesize("hello", voice, None, Some(out_str), None)
        .await
        .expect("synthesis succeeds");
    let written = tokio::fs::read(&output).await.expect("read audio");
    assert_eq!(written, expected);
    (output, raw)
}

async fn read_full_request(stream: &mut TcpStream) -> String {
    let mut req = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = req.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&req[..end]).to_ascii_lowercase();
            let len = head
                .split_once("content-length: ")
                .and_then(|(_, rest)| rest.lines().next())
                .and_then(|line| line.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if req.len() >= end + 4 + len {
                return String::from_utf8_lossy(&req).into_owned();
            }
        }
        let read = stream.read(&mut chunk).await.expect("read request");
        assert_ne!(read, 0, "client closed before sending full request");
        req.extend_from_slice(&chunk[..read]);
    }
}

async fn spawn_raw_http_reply(
    reply: Vec<u8>,
    shutdown: bool,
) -> (SocketAddr, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let req = read_full_request(&mut stream).await;
        stream.write_all(&reply).await.expect("write reply");
        stream.flush().await.expect("flush reply");
        if shutdown {
            stream.shutdown().await.expect("shutdown write");
        }
        let mut sink = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut sink)).await;
        req
    });
    (addr, handle)
}

async fn spawn_zero_hit_trap() -> (SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind trap");
    let addr = listener.local_addr().expect("trap addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_ref = Arc::clone(&hits);
    let task = tokio::spawn(async move {
        let wait = tokio::time::timeout(Duration::from_millis(120), listener.accept());
        if wait.await.is_ok() {
            hits_ref.fetch_add(1, Ordering::SeqCst);
        }
    });
    (addr, hits, task)
}

#[test]
fn validate_base_url_accepts_https_and_canonical_loopback_http() {
    let valid = [
        (DEFAULT_MINIMAX_BASE_URL, false),
        ("https://api.minimaxi.com/v1/t2a_v2?GroupId=123", false),
        ("https://127.0.0.1:8443/v1/t2a_v2", true),
        ("https://[::1]:8443/v1/t2a_v2", true),
        ("https://localhost:8443/v1/t2a_v2", true),
        ("http://127.0.0.1:8080/v1/t2a_v2", true),
        ("http://[::1]:8080/v1/t2a_v2", true),
        ("HTTP://LOCALHOST:8080/v1/t2a_v2", true),
    ];
    for (url, expected_loopback) in valid {
        let ep = validate_minimax_base_url(url).expect("expected valid URL");
        assert_eq!(ep.is_loopback, expected_loopback, "{url}");
    }
}

#[test]
fn validate_base_url_rejects_remote_http_userinfo_and_malformed_inputs() {
    let creds = format!("{}://a{}b{}api.minimax.io/v1/t2a_v2", "https", ':', '@');
    let loop_creds = format!("{}://a{}b{}127.0.0.1:8080/v1/t2a_v2", "http", ':', '@');
    let rejected = [
        "",
        "http://api.minimax.io/v1/t2a_v2",
        "http://192.168.1.5:8080/v1/t2a_v2",
        "http://127.0.0.2:8080/v1/t2a_v2",
        "http://2130706433:8080/v1/t2a_v2",
        "http://[0:0:0:0:0:0:0:1]:8080/v1/t2a_v2",
        "http://[::ffff:127.0.0.1]:8080/v1/t2a_v2",
        "http://sub.localhost:8080/v1/t2a_v2",
        "http://%6cocalhost:8080/v1/t2a_v2",
        "https://api.minimax.io/v1/t2a_v2\t",
        creds.as_str(),
        loop_creds.as_str(),
        "https://@api.minimax.io/v1/t2a_v2",
        "https:///v1/t2a_v2",
        "https://api.minimax.io/v1/t2a_v2#frag",
        "https://api.minimax.io\\v1/t2a_v2",
        "https://api.minimax.io/v1/t2a_v2\r\nX: 1",
        "https://api.minimax.io/v1/t2a v2",
        "ftp://api.minimax.io/v1/t2a_v2",
        "https:api.minimax.io/v1/t2a_v2",
        "https://[::1/v1/t2a_v2",
        "https://api.minimax.io:99999/v1/t2a_v2",
    ];
    for invalid in rejected {
        assert!(validate_minimax_base_url(invalid).is_err(), "{invalid:?}");
    }
}

#[test]
fn client_builder_and_secret_redaction_cover_edge_cases() {
    let err = finalize_minimax_client(Client::builder().user_agent("\r\n"))
        .expect_err("invalid user agent fails build");
    assert!(err.contains("MiniMax HTTP client build failed"), "{err}");
    assert!(build_minimax_client(Client::builder(), false).is_ok());

    for (raw, key, expected) in [
        ("Auth: Bearer tok-1, ok", "", "Auth: Bearer [REDACTED], ok"),
        ("bearer\ttok-2", "other-key", "bearer\t[REDACTED]"),
        ("mybearer keepme", "", "mybearer keepme"),
        ("unchanged BEARER", "", "unchanged BEARER"),
        (
            "éBearer one,Bearer two;",
            "",
            "éBearer [REDACTED],Bearer [REDACTED];",
        ),
        ("Bearer ", "", "Bearer "),
        ("key=loopback-only", "loopback-only", "key=[REDACTED]"),
    ] {
        assert_eq!(redact_secret(raw, key), expected);
    }
}

#[tokio::test]
async fn minimax_rejects_3xx_redirect_without_forwarding_bearer_auth() {
    assert_redirect_blocked(backend_with_key).await;
    assert_redirect_blocked(|key, url| backend_from_env(key, url, None)).await;
}

async fn assert_redirect_blocked(make_backend: fn(&str, &str) -> MiniMaxTtsBackend) {
    let (trap_addr, trap_hits, trap_task) = spawn_zero_hit_trap().await;
    let secret = "synthetic-redirect-bearer";
    let reply = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{trap_addr}/steal\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let (addr, server_task) = spawn_raw_http_reply(reply.into_bytes(), true).await;
    let backend = make_backend(secret, &format!("http://{addr}/v1/t2a_v2"));

    let msg = synth_err(&backend, "hello", None).await;
    assert!(msg.contains("MiniMax HTTP redirect blocked (307"), "{msg}");
    assert!(!msg.contains(secret), "secret leaked: {msg}");

    let captured = server_task.await.expect("join redirect server");
    assert!(captured
        .to_ascii_lowercase()
        .contains("authorization: bearer"));
    trap_task.await.expect("join trap");
    assert_eq!(trap_hits.load(Ordering::SeqCst), 0, "redirect was followed");
}

#[test]
fn minimax_loopback_localhost_bypasses_http_proxy() {
    if crate::test_env::run_isolated_test(
        module_path!(),
        "minimax_loopback_localhost_bypasses_http_proxy",
    ) {
        return;
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        let reply = ok_audio_reply("48656c6c6f");
        let server = start_mock_post(reply, 1, Some("Bearer loopback-only")).await;
        let (proxy_addr, proxy_hits, proxy_task) = spawn_zero_hit_trap().await;
        let url = format!("http://localhost:{}/v1/t2a_v2", server.address().port());
        let proxy = format!("http://{proxy_addr}");
        let backend = backend_from_env("loopback-only", &url, Some(&proxy));
        assert_synthesizes_bytes(&backend, None, b"Hello").await;
        proxy_task.await.expect("join proxy trap");
        assert_eq!(proxy_hits.load(Ordering::SeqCst), 0, "proxy was contacted");
    });
}

#[tokio::test]
async fn minimax_rejects_invalid_url_and_oversized_responses() {
    let bad = backend_from_env("loopback-only", "http://remote.example/v1/t2a_v2", None);
    let remote_msg = synth_err(&bad, "hi", None).await;
    assert!(remote_msg.contains("remote http://"), "{remote_msg}");

    let chunk = "a".repeat(200);
    let chunked = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{chunk}\r\n0\r\n\r\n",
        chunk.len()
    );
    let cl_ok = b"HTTP/1.1 200 OK\r\nContent-Length: 512\r\nConnection: close\r\n\r\n{}".to_vec();
    let cl_err =
        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 512\r\nConnection: close\r\n\r\nboom"
            .to_vec();
    let cases = [
        (cl_ok, "exceeded 128 byte limit"),
        (chunked.into_bytes(), "exceeded 128 byte limit"),
        (cl_err, "error body exceeded 64 byte limit"),
    ];
    for (reply, expected) in cases {
        let (addr, task) = spawn_raw_http_reply(reply, true).await;
        let backend = loopback_backend(&format!("http://{addr}")).with_body_limits(128, 64);
        let msg = synth_err(&backend, "hi", None).await;
        assert!(msg.contains(expected), "{msg}");
        task.await.expect("join raw server");
    }
}

#[tokio::test]
async fn minimax_synthesis_writes_decoded_audio_and_returns_metadata() {
    let server = MockServer::start().await;
    let body = json!({"text": "hello", "voice_setting": {"voice_id": "fixture-voice"}});
    Mock::given(method("POST"))
        .and(path("/v1/t2a_v2"))
        .and(body_partial_json(body))
        .respond_with(ok_audio_reply("001780ff"))
        .expect(1)
        .mount(&server)
        .await;
    let backend = loopback_backend(&server.uri());
    let (out, raw) =
        assert_synthesizes_bytes(&backend, Some("fixture-voice"), &[0, 23, 128, 255]).await;
    let parsed: Value = serde_json::from_str(&raw).expect("metadata");
    let exp = json!({"provider": "minimax", "file": out, "voice": "fixture-voice", "model": DEFAULT_MINIMAX_MODEL, "bytes": 4});
    assert_eq!(parsed, exp);
}

#[tokio::test]
async fn minimax_synthesis_errors_leave_audio_output_absent() {
    let dir = async_tempdir().await;
    let output = dir.path().join("speech.mp3");
    let out_str = output.to_str().expect("utf8 output path");
    let status_json = r#"{"base_resp":{"status_code":9,"status_msg":"bad key loopback-only"},"data":{"audio":"00"}}"#;
    let cases = [
        (429, r#"{"message":"rate limited"}"#, "rate limited"),
        (
            502,
            "upstream unavailable",
            "502 Bad Gateway: upstream unavailable",
        ),
        (502, "", "MiniMax HTTP 502 Bad Gateway: "),
        (
            401,
            "invalid token: Bearer loopback-only",
            "invalid token: Bearer [REDACTED]",
        ),
        (
            401,
            "Authorization: Bearer other-secret-val",
            "Authorization: Bearer [REDACTED]",
        ),
        (200, "invalid JSON", "MiniMax JSON decode failed"),
        (
            200,
            status_json,
            "MiniMax TTS error (code 9): bad key [REDACTED]",
        ),
    ];
    for (status, body, expected) in cases {
        let tmpl = if body.is_empty() {
            ResponseTemplate::new(status)
        } else {
            ResponseTemplate::new(status).set_body_string(body)
        };
        let server = start_mock_post(tmpl, 1, None).await;
        let msg = synth_err(&loopback_backend(&server.uri()), "hello", Some(out_str)).await;
        assert!(msg.contains(expected), "{msg}");
        assert!(!tokio::fs::try_exists(&output).await.expect("check absent"));
    }
}

#[test]
fn payload_shape_and_voice_override_match_contract() {
    let backend = backend_with_key("key", "https://example/v1/t2a_v2");
    let payload = backend.build_payload("hello", None);
    let expected = json!({
        "model": DEFAULT_MINIMAX_MODEL,
        "text": "hello",
        "stream": false,
        "voice_setting": {"voice_id": DEFAULT_MINIMAX_VOICE_ID, "speed": 1.0, "vol": 1.0, "pitch": 0},
        "audio_setting": {"sample_rate": 32_000, "bitrate": 128_000, "format": "mp3", "channel": 1}
    });
    assert_eq!(payload, expected);
    let custom = backend.build_payload("hi", Some("Custom_Voice"));
    assert_eq!(custom["voice_setting"]["voice_id"], "Custom_Voice");
}

#[test]
fn parse_response_audio_and_hex_decoder_handle_valid_and_invalid_inputs() {
    let ok = json!({"base_resp": {"status_code": 0}, "data": {"audio": "48656c6c6f"}});
    assert_eq!(parse_response_audio(&ok).expect("valid hex"), b"Hello");

    let bad_cases = [
        (
            json!({"base_resp": {"status_code": 1000, "status_msg": "quota"}, "data": {"audio": "00"}}),
            "code 1000",
        ),
        (
            json!({"base_resp": {"status_code": 0}, "data": {"audio": ""}}),
            "empty audio",
        ),
        (json!({"data": {"audio": "aa"}}), "code -1"),
    ];
    for (body, expected) in bad_cases {
        let msg = parse_response_audio(&body)
            .expect_err("bad body")
            .to_string();
        assert!(msg.contains(expected), "{msg}");
    }
    assert!(decode_hex("zz").is_err() && decode_hex("abc").is_err());
    assert_eq!(decode_hex("ff").expect("ff"), vec![255]);
    assert_eq!(decode_hex("00AB").expect("00AB"), vec![0, 171]);
}

#[tokio::test]
async fn synthesize_without_api_key_and_default_or_unwritable_output_paths() {
    let _ = MiniMaxTtsBackend::default();
    for api_key in [None, Some(String::new()), Some(" ".into())] {
        let backend = backend_with_key("k", "https://example").with_optional_api_key(api_key);
        let msg = synth_err(&backend, "hello", None).await;
        assert!(msg.contains("MINIMAX_API_KEY"), "{msg}");
    }
    let server = start_mock_post(ok_audio_reply("48656c6c6f"), 2, None).await;
    let backend = loopback_backend(&server.uri());
    let raw = backend
        .synthesize("hello", None, None, None, None)
        .await
        .expect("temp out");
    let parsed: Value = serde_json::from_str(&raw).expect("parse metadata");
    let file = PathBuf::from(parsed["file"].as_str().expect("file field"));
    assert_eq!(tokio::fs::read(&file).await.expect("read temp"), b"Hello");
    let _ = tokio::fs::remove_file(&file).await;

    let dir = async_tempdir().await;
    let msg = synth_err(&backend, "hello", Some(dir.path().to_str().expect("dir"))).await;
    assert!(msg.contains("write audio"), "{msg}");
}

#[test]
fn from_env_defers_client_setup_for_empty_proxy_and_propagates_builder_errors() {
    if crate::test_env::run_isolated_test(
        module_path!(),
        "from_env_defers_client_setup_for_empty_proxy_and_propagates_builder_errors",
    ) {
        return;
    }
    let cleared = [
        (
            "MINIMAX_BASE_URL",
            Some(Path::new(DEFAULT_MINIMAX_BASE_URL)),
        ),
        ("HTTP_PROXY", Some(Path::new(""))),
        ("http_proxy", None),
        ("HTTPS_PROXY", None),
        ("https_proxy", None),
        ("ALL_PROXY", None),
        ("all_proxy", None),
    ];
    let lazy = crate::test_env::with_env(&cleared, || {
        assert!(!has_proxy_env());
        MiniMaxTtsBackend::from_env()
    });
    assert!(matches!(
        &lazy.transport,
        MiniMaxTransport::Ready { client, .. } if client.get().is_none()
    ));
    assert!(lazy.require_transport().is_ok());
    assert!(matches!(
        &lazy.transport,
        MiniMaxTransport::Ready { client, .. } if client.get().is_some()
    ));

    let bad_builder = MiniMaxTtsBackend::with_config(
        Client::builder().user_agent("\r\n"),
        "k",
        DEFAULT_MINIMAX_BASE_URL,
        DEFAULT_MINIMAX_MODEL,
        MiniMaxVoiceSettings::default(),
    );
    let err = bad_builder
        .require_transport()
        .expect_err("invalid builder must fail");
    assert!(
        err.to_string().contains("MiniMax HTTP client build failed"),
        "{err}"
    );
}

#[test]
fn from_env_builds_eagerly_only_for_remote_proxy() {
    if crate::test_env::run_isolated_test(
        module_path!(),
        "from_env_builds_eagerly_only_for_remote_proxy",
    ) {
        return;
    }
    let eager_remote =
        backend_from_env("k", DEFAULT_MINIMAX_BASE_URL, Some("http://127.0.0.1:8080"));
    assert!(matches!(
        &eager_remote.transport,
        MiniMaxTransport::Ready { client, .. } if client.get().is_some()
    ));

    let lazy_loopback = backend_from_env(
        "k",
        "http://127.0.0.1:8080/v1/t2a_v2",
        Some("http://127.0.0.1:8081"),
    );
    assert!(matches!(
        &lazy_loopback.transport,
        MiniMaxTransport::Ready { client, .. } if client.get().is_none()
    ));
}
