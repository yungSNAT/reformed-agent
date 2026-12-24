use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::http_guard::{
    build_tts_http_client, redact_tts_error_text, validate_elevenlabs_voice,
    validate_tts_endpoint_url, TtsHttpLimits,
};
use super::process_guard::ProcessLimits;
use super::*;

const IO_WAIT: Duration = Duration::from_secs(5);

pub(super) fn proc_lim(ms: u64, cap: usize) -> ProcessLimits {
    ProcessLimits {
        timeout: Duration::from_millis(ms),
        max_stderr_bytes: cap,
    }
}

async fn drain_head(sock: &mut tokio::net::TcpStream) {
    let mut buf = [0u8; 2_048];
    let _ = tokio::time::timeout(IO_WAIT, sock.read(&mut buf)).await;
}

async fn spawn_reply(
    status: &str,
    headers: &str,
    body: &[u8],
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let mut reply = format!("HTTP/1.1 {status}\r\n{headers}Connection: close\r\n\r\n").into_bytes();
    reply.extend_from_slice(body);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let (mut sock, _) = tokio::time::timeout(IO_WAIT, listener.accept())
            .await
            .expect("accept timeout")
            .expect("accept");
        drain_head(&mut sock).await;
        let _ = tokio::time::timeout(IO_WAIT, sock.write_all(&reply)).await;
        let _ = sock.shutdown().await;
    });
    (addr, handle)
}

async fn spawn_trap() -> (SocketAddr, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("trap");
    let addr = listener.local_addr().expect("trap addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let h_ref = Arc::clone(&hits);
    let task = tokio::spawn(async move {
        if listener.accept().await.is_ok() {
            h_ref.fetch_add(1, Ordering::SeqCst);
        }
    });
    (addr, hits, task)
}

fn elevenlabs_at(
    addr: SocketAddr,
    key: &str,
    ms: u64,
    err: usize,
    audio: usize,
) -> MultiTtsBackend {
    MultiTtsBackend {
        elevenlabs_key: Some(key.into()),
        elevenlabs_base_url: format!("http://{addr}/v1"),
        ..MultiTtsBackend::new()
    }
    .with_http_limits(TtsHttpLimits {
        connect_timeout: Duration::from_millis(ms.max(400)),
        request_timeout: Duration::from_millis(ms),
        max_error_bytes: err,
        max_audio_bytes: audio,
    })
}

async fn get_raw_reply(status: &str, headers: &str, body: &[u8]) -> reqwest::Response {
    let (addr, h) = spawn_reply(status, headers, body).await;
    let c = build_tts_http_client(true, IO_WAIT, IO_WAIT).expect("client");
    let r = c.get(format!("http://{addr}/r")).send().await.expect("get");
    let _ = h.await;
    r
}

#[test]
fn url_guard_accepts_lan_http_flags_loopback_and_rejects_smuggling() {
    let ok = "https://api.openai.com/v1=0 https://api.elevenlabs.io/v1=0 \
        https://127.0.0.1:8443/v1=1 https://[::1]:8443/v1=1 https://localhost:8443/v1=1 \
        http://127.0.0.1:8080/v1=1 http://[::1]:8080/v1=1 http://localhost:8080/v1=1 \
        http://LOCALHOST:8080/v1=1 http://127.0.0.2:8080/v1=1 \
        http://192.168.1.5:8080/v1=0 http://kokoro:8880/v1=0 http://[fd00::5]:8880/v1=0";
    for item in ok.split(' ') {
        let (url, flag) = item.split_once('=').expect("pair");
        assert_eq!(
            validate_tts_endpoint_url(url, "TTS").expect(url).1,
            flag == "1"
        );
    }
    let bad = "|not-a-url|ftp://127.0.0.1/v1|file:///etc/passwd|\
        http:///v1|http://:8080/v1|http://[::1/v1|\
        http://127.0.0.1:99999/v1|https://api.openai.com/v1?x=1|https://api.openai.com/v1#frag|\
        \thttps://api.openai.com/v1|https://api.openai.com/v1\n|\
        https://api.openai.com/v 1|https://api.openai.com\\v1";
    for item in bad.split('|') {
        assert!(validate_tts_endpoint_url(item, "TTS").is_err(), "{item:?}");
    }
    for item in [
        format!("{}://{}{}{}{}127.0.0.1:8080/v1", "http", "u", ':', "p", '@'),
        format!("{}://{}api.openai.com/v1", "https", '@'),
        format!("{}://{}{}api.openai.com/v1", "https", ':', '@'),
    ] {
        assert!(validate_tts_endpoint_url(&item, "TTS").is_err(), "{item:?}");
    }
}

#[test]
fn voice_segment_redaction_and_client_builder_errors_are_enforced() {
    assert_eq!(
        validate_elevenlabs_voice("21m00Tcm4TlvDq8ikWAM").expect("ok"),
        "21m00Tcm4TlvDq8ikWAM"
    );
    for bad in "|.|..|a..b|a/b|../models|a\\b|v?k=1|v#f|v%2f1|a b|v\n|v\0".split('|') {
        assert!(validate_elevenlabs_voice(bad).is_err(), "{bad:?}");
    }
    let raw = "café Authorization: Bearer secret123, xi-api-key: 'key456', \
        authorization: Basic b64tok, Bearer lone789, authorization failed, Authorization: , Bearer ";
    let red = redact_tts_error_text(raw, Some("raw-secret"));
    for leaked in ["secret123", "key456", "b64tok", "lone789"] {
        assert!(!red.contains(leaked), "leaked {leaked}");
    }
    assert!(red.contains("authorization failed") && red.contains("café"));
    assert_eq!(
        redact_tts_error_text("raw-secret x", Some("raw-secret")),
        "[REDACTED] x"
    );
    assert_eq!(redact_tts_error_text("plain", None), "plain");
    assert_eq!(
        redact_tts_error_text("x Bearer abc, ok", None),
        "x Bearer [REDACTED], ok"
    );
    assert_eq!(
        redact_tts_error_text("x Bearer , ok", None),
        "x Bearer , ok"
    );
    assert_eq!(
        redact_tts_error_text("xi-api-key: sk-123, Bearer\tsk-123", Some("sk-123")),
        "xi-api-key: [REDACTED], Bearer\t[REDACTED]"
    );
    assert_eq!(
        redact_tts_error_text(r#"Authorization: Bearer "secret123""#, None),
        r#"Authorization: Bearer "[REDACTED]""#
    );
    assert_eq!(
        redact_tts_error_text("Bearer 'secret123'", None),
        "Bearer '[REDACTED]'"
    );
    assert_eq!(
        redact_tts_error_text(
            "Authorization: Bearer abc123, xi-api-key: pre-abc-post",
            Some("abc")
        ),
        "Authorization: [REDACTED], xi-api-key: [REDACTED]"
    );
}

pub(super) fn run_rt<F: std::future::Future<Output = ()>>(fut: F) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt")
        .block_on(fut);
}

#[tokio::test]
async fn http_redirect_voice_injection_and_error_redaction_are_blocked() {
    let (trap, hits, stop) = spawn_trap().await;
    let loc = format!("Location: http://{trap}/steal\r\n");
    let (addr, h1) = spawn_reply("302 Found", &loc, b"moved").await;
    let b = elevenlabs_at(addr, "el-secret-tok", 2_000, 96, 16);
    let err = b.elevenlabs_tts("hi", "v", None).await.expect_err("302");
    assert!(err.to_string().contains("redirect blocked (302 Found)"));
    let _ = h1.await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    stop.abort();
    assert!(matches!(
        b.elevenlabs_tts("hi", "../models", None).await,
        Err(ToolError::InvalidParams(_))
    ));
    let body = format!(
        "Authorization: Bearer tok-a xi-api-key: el-secret-tok {}",
        "x".repeat(200)
    );
    let (eaddr, h2) = spawn_reply("500 Internal Server Error", "", body.as_bytes()).await;
    let msg = elevenlabs_at(eaddr, "el-secret-tok", 2_000, 96, 16)
        .elevenlabs_tts("hi", "v", None)
        .await
        .expect_err("500")
        .to_string();
    assert!(msg.contains("...[truncated]") && !msg.contains("tok-a") && !msg.contains("el-secret"));
    let _ = h2.await;
    let exact = "x".repeat(96);
    let (xaddr, h3) = spawn_reply("500 Internal Server Error", "", exact.as_bytes()).await;
    let msg = elevenlabs_at(xaddr, "el-secret-tok", 2_000, 96, 16)
        .elevenlabs_tts("hi", "v", None)
        .await
        .expect_err("500 exact")
        .to_string();
    assert!(
        msg.contains(&exact) && !msg.contains("[truncated]"),
        "{msg}"
    );
    let _ = h3.await;
}

#[tokio::test]
async fn http_audio_caps_timeout_and_client_setup_errors_are_enforced() {
    for (hdr, body) in [
        ("Content-Length: 9999\r\n", b"".as_slice()),
        (
            "Transfer-Encoding: chunked\r\n",
            b"14\r\n01234567890123456789\r\n0\r\n\r\n",
        ),
    ] {
        let (addr, h) = spawn_reply("200 OK", hdr, body).await;
        let err = elevenlabs_at(addr, "k", 400, 64, 16)
            .elevenlabs_tts("hi", "v", None)
            .await
            .expect_err("cap");
        assert!(err.to_string().contains("exceeded maximum size of 16"));
        let _ = h.await;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = tmp.path().join("exact.mp3");
    for (hdr, body) in [
        ("Content-Length: 16\r\n", b"0123456789abcdef".as_slice()),
        (
            "Transfer-Encoding: chunked\r\n",
            b"10\r\n0123456789abcdef\r\n0\r\n\r\n",
        ),
    ] {
        let (addr, h) = spawn_reply("200 OK", hdr, body).await;
        let ok = elevenlabs_at(addr, "k", 2_000, 64, 16)
            .elevenlabs_tts("hi", "v", out.to_str())
            .await
            .expect("exact cap");
        assert!(ok.contains("\"bytes\":16"), "{ok}");
        let _ = h.await;
    }
    let mut b = MultiTtsBackend::new();
    b.remote_client = OnceLock::from(Err("r".into()));
    b.loopback_client = OnceLock::from(Err("l".into()));
    b.elevenlabs_key = None;
    assert!(b.select_http_client(false).is_err() && b.select_http_client(true).is_err());
    assert!(b.elevenlabs_tts("hi", "v", None).await.is_err());
    b.elevenlabs_key = Some("k".into());
    b.elevenlabs_base_url = "ftp://api.elevenlabs.io/v1".into();
    let bad_url = b.elevenlabs_tts("hi", "v", None).await.expect_err("ftp");
    assert!(bad_url.to_string().contains("builder error"), "{bad_url}");
    b.elevenlabs_base_url = "http://api.elevenlabs.io/v1".into();
    let bad_cli = b.elevenlabs_tts("hi", "v", None).await.expect_err("client");
    assert!(bad_cli.to_string().contains('r'), "{bad_cli}");
}

#[tokio::test]
async fn http_timeout_uses_without_url_and_save_handles_io_errors() {
    let stalled = TcpListener::bind("127.0.0.1:0").await.expect("stall");
    let addr = stalled.local_addr().expect("addr");
    let task = tokio::spawn(async move {
        if let Ok(Ok((mut s, _))) = tokio::time::timeout(IO_WAIT, stalled.accept()).await {
            drain_head(&mut s).await;
            tokio::time::sleep(IO_WAIT).await;
        }
    });
    let msg = elevenlabs_at(addr, "k", 120, 64, 16)
        .elevenlabs_tts("hi", "v", None)
        .await
        .expect_err("timeout")
        .to_string();
    assert!(msg.contains("ElevenLabs API failed:") && !msg.contains(&addr.to_string()));
    task.abort();

    let resp = get_raw_reply("200 OK", "Content-Length: 3\r\n", b"mp3").await;
    let (saved, len) = save_tts_audio_response(resp, None, "Direct")
        .await
        .expect("ok");
    assert_eq!(len, 3);
    let _ = tokio::fs::remove_file(saved).await;
    let dir = std::env::temp_dir();
    for (hdr, body) in [
        ("Content-Length: 20\r\n", b"short".as_slice()),
        ("Content-Length: 2\r\n", b"ok".as_slice()),
    ] {
        let resp = get_raw_reply("200 OK", hdr, body).await;
        assert!(save_tts_audio_response(resp, dir.to_str(), "Direct")
            .await
            .is_err());
    }
}

async fn verify_openai_proxy_and_urls(out: &Path) {
    let (proxy, hits, stop) = spawn_trap().await;
    let purl = format!("http://{proxy}");
    for k in "HTTP_PROXY HTTPS_PROXY ALL_PROXY http_proxy https_proxy".split(' ') {
        std::env::set_var(k, &purl);
    }
    std::env::set_var("NO_PROXY", "");
    for k in "HERMES_ENABLE_NOUS_MANAGED_TOOLS VOICE_TOOLS_OPENAI_KEY HERMES_OPENAI_API_KEY OPENAI_API_KEY".split(' ') {
        std::env::remove_var(k);
    }
    let mut b = MultiTtsBackend::new();
    assert!(b.openai_tts("hi", "alloy", None, None).await.is_err());
    b.tts_config = json!({"use_gateway": true});
    assert!(b.openai_tts("hi", "alloy", None, None).await.is_err());
    b.tts_config = Value::Null;

    std::env::set_var("OPENAI_API_KEY", "sk-direct-secret");
    let (srv, h) = spawn_reply("200 OK", "Content-Length: 5\r\n", b"audio").await;
    b.openai_base_url = format!("http://localhost:{}", srv.port());
    let ok = b
        .openai_tts("hi", "alloy", out.to_str(), Some(1.1))
        .await
        .expect("ok");
    assert!(ok.contains("\"bytes\":5"));
    let _ = h.await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    stop.abort();

    b.openai_base_url = "ftp://api.openai.com/v1".into();
    assert!(b.openai_tts("hi", "alloy", None, None).await.is_err());
    b.openai_base_url = "https://api.openai.com/v1".into();
    b.remote_client = OnceLock::from(Err("seeded-remote-err".into()));
    let cli_err = b
        .openai_tts("hi", "alloy", None, None)
        .await
        .expect_err("client");
    assert!(
        cli_err.to_string().contains("seeded-remote-err"),
        "{cli_err}"
    );
    std::env::set_var("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1");
    std::env::set_var("TOOL_GATEWAY_USER_TOKEN", "gw-tok");
    std::env::set_var("OPENAI_AUDIO_GATEWAY_URL", "ftp://remote.example.com/");
    assert!(b.openai_tts("hi", "alloy", None, None).await.is_err());
}

#[test]
fn loopback_bypasses_proxy_and_openai_validates_endpoints() {
    if crate::test_env::run_isolated_test(
        module_path!(),
        "loopback_bypasses_proxy_and_openai_validates_endpoints",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    run_rt(verify_openai_proxy_and_urls(&tmp.path().join("speech.mp3")));
}

#[test]
fn redaction_handles_json_quoted_headers_proxy_basic_delimiters_and_empty_tokens() {
    let cases = [
        (
            r#"{"xi-api-key": "sk_live_123"}"#,
            r#"{"xi-api-key": "[REDACTED]"}"#,
        ),
        (
            r#"{"Authorization": "Basic dXNlcjpwYXNz"}"#,
            r#"{"Authorization": "[REDACTED]"}"#,
        ),
        (
            "Proxy-Authorization:\tBasic\tsecret1; ok",
            "Proxy-Authorization:\t[REDACTED]; ok",
        ),
        ("xi-api-key=tok_eq) done", "xi-api-key=[REDACTED]) done"),
        ("auth Basic raw_b64] end", "auth Basic [REDACTED]] end"),
        ("Authorization: Bearer  ", "Authorization: Bearer  "),
        ("Authorization: Basic  ", "Authorization: Basic  "),
    ];
    for (raw, expected) in cases {
        assert_eq!(redact_tts_error_text(raw, Some("")), expected, "{raw}");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn save_tts_audio_rejects_symlink_output_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let target = tmp.path().join("target.mp3");
    let link = tmp.path().join("link.mp3");
    std::os::unix::fs::symlink(&target, &link).expect("symlink");
    let resp = get_raw_reply("200 OK", "Content-Length: 3\r\n", b"mp3").await;
    let err = save_tts_audio_response(resp, link.to_str(), "Direct")
        .await
        .expect_err("symlink must fail");
    assert!(err.to_string().contains("symlink"), "{err}");
    assert!(!target.exists());
}
