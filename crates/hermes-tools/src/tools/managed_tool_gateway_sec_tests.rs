use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::time::timeout;

use hermes_config::managed_gateway::test_lock;
use hermes_core::{ToolError, ToolHandler};

use super::{ManagedToolGatewayHandler, GATEWAY_TOKEN_ENV, GATEWAY_URL_ENV};
use crate::tts_streaming::http_guard::{MAX_ERROR_BODY_BYTES, MAX_GATEWAY_RESPONSE_BYTES};

const TEST_TIMEOUT: Duration = Duration::from_secs(5);
const VENDOR_URL_ENV: &str = "FIRECRAWL_GATEWAY_URL";
const ENABLE_NOUS_ENV: &str = "HERMES_ENABLE_NOUS_MANAGED_TOOLS";
const VENDOR_TOKEN_ENV: &str = "TOOL_GATEWAY_USER_TOKEN";

struct SecEnvGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
    original: Vec<(&'static str, Option<String>)>,
}

impl SecEnvGuard {
    fn clear_gateway_env() -> Self {
        let keys: [&'static str; 5] = [
            GATEWAY_URL_ENV,
            GATEWAY_TOKEN_ENV,
            ENABLE_NOUS_ENV,
            VENDOR_TOKEN_ENV,
            VENDOR_URL_ENV,
        ];
        let lock = test_lock::lock();
        let original = keys
            .iter()
            .map(|key| (*key, std::env::var(key).ok()))
            .collect();
        for key in keys {
            std::env::remove_var(key);
        }
        Self {
            _lock: lock,
            original,
        }
    }
}

impl Drop for SecEnvGuard {
    fn drop(&mut self) {
        for (key, value) in &self.original {
            match value {
                Some(val) => std::env::set_var(key, val),
                None => std::env::remove_var(key),
            }
        }
    }
}

async fn read_http_head(sock: &mut tokio::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let n = sock.read(&mut chunk).await.expect("read request bytes");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

async fn spawn_raw_responder(response: Vec<u8>) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback responder");
    let port = listener.local_addr().expect("responder local_addr").port();
    let handle = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept connection");
        let req = read_http_head(&mut sock).await;
        let _ = sock.write_all(&response).await;
        let _ = sock.shutdown().await;
        req
    });
    (port, handle)
}

#[tokio::test]
async fn rejects_insecure_and_malformed_gateway_urls() {
    let _guard = SecEnvGuard::clear_gateway_env();
    let with_creds = format!("{}://{}:{}@gw.example.test", "https", "alice", "tok123");
    let bad_urls = [
        "ftp://gw.example.test".to_string(),
        "https://gw.example.test#frag".to_string(),
        "https://gw.example.test?x=1".to_string(),
        "https://gw.example.test\r\n".to_string(),
        "\thttps://gw.example.test".to_string(),
        "\n".to_string(),
        with_creds,
    ];
    let handler = ManagedToolGatewayHandler;
    for bad in bad_urls {
        std::env::set_var(GATEWAY_URL_ENV, &bad);
        let err = handler
            .execute(json!({"tool": "ping"}))
            .await
            .expect_err("invalid gateway URL must be rejected");
        assert!(
            matches!(err, ToolError::ExecutionFailed(ref msg) if msg.contains("Invalid managed_tool_gateway URL")),
            "unexpected error for {bad:?}: {err}"
        );
    }
}

#[tokio::test]
async fn plain_http_to_non_loopback_gateway_host_is_not_refused_as_invalid() {
    let _guard = SecEnvGuard::clear_gateway_env();
    for url in ["http://127.1:1", "http://127.0.0.1:1"] {
        std::env::set_var(GATEWAY_URL_ENV, url);
        let err = timeout(
            TEST_TIMEOUT,
            ManagedToolGatewayHandler.execute(json!({"tool": "ping"})),
        )
        .await
        .expect("connect attempt timed out")
        .expect_err("nothing listens on port 1");
        let msg = err.to_string();
        assert!(msg.contains("managed_tool_gateway request"), "{url}: {msg}");
        assert!(
            !msg.contains("Invalid"),
            "{url} refused by URL guard: {msg}"
        );
    }
}

#[tokio::test]
async fn blocks_redirects_without_forwarding_bearer_token() {
    let _guard = SecEnvGuard::clear_gateway_env();
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind redirect trap");
    let trap_port = trap_listener.local_addr().expect("trap local_addr").port();
    let hits_clone = Arc::clone(&trap_hits);
    let trap_task = tokio::spawn(async move {
        if let Ok(Ok(_)) = timeout(Duration::from_millis(400), trap_listener.accept()).await {
            hits_clone.fetch_add(1, Ordering::SeqCst);
        }
    });

    let redirect = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{trap_port}/steal\r\nContent-Length: 0\r\n\r\n"
    );
    let (port, server) = spawn_raw_responder(redirect.into_bytes()).await;
    std::env::set_var(GATEWAY_URL_ENV, format!("http://127.0.0.1:{port}"));
    std::env::set_var(GATEWAY_TOKEN_ENV, "gw-bearer-secret");

    let err = timeout(
        TEST_TIMEOUT,
        ManagedToolGatewayHandler.execute(json!({"tool": "ping"})),
    )
    .await
    .expect("redirect request timed out")
    .expect_err("redirect must be refused");

    assert!(
        matches!(err, ToolError::ExecutionFailed(ref msg) if msg.contains("refused redirect HTTP 302")),
        "expected redirect refusal, got {err}"
    );
    let req = server.await.expect("server join");
    assert!(
        req.contains("authorization: Bearer gw-bearer-secret")
            || req.contains("Authorization: Bearer gw-bearer-secret")
    );
    let _ = trap_task.await;
    assert_eq!(
        trap_hits.load(Ordering::SeqCst),
        0,
        "redirect target must never receive a request"
    );
}

async fn execute_against_raw_response(response: String) -> Result<String, ToolError> {
    let (port, server) = spawn_raw_responder(response.into_bytes()).await;
    std::env::set_var(GATEWAY_URL_ENV, format!("http://127.0.0.1:{port}"));
    let result = timeout(
        TEST_TIMEOUT,
        ManagedToolGatewayHandler.execute(json!({"tool": "ping"})),
    )
    .await
    .expect("gateway request timed out");
    let _ = server.await;
    result
}

#[tokio::test]
async fn caps_oversized_success_and_error_responses() {
    let _guard = SecEnvGuard::clear_gateway_env();
    let two_mib = "x".repeat(2 * 1024 * 1024);
    let under_cap_ok = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{two_mib}",
        two_mib.len()
    );
    let ok = execute_against_raw_response(under_cap_ok)
        .await
        .expect("2 MiB is under the 4 MiB cap");
    let parsed: Value = serde_json::from_str(&ok).expect("valid delegated JSON");
    assert_eq!(parsed["status"], "delegated");

    let too_big_ok = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
        MAX_GATEWAY_RESPONSE_BYTES + 1
    );
    let ok_err = execute_against_raw_response(too_big_ok)
        .await
        .expect_err("oversized 200 must fail");
    assert!(
        ok_err.to_string().contains("exceeded limit"),
        "expected size limit error, got {ok_err}"
    );

    let too_big_err = format!(
        "HTTP/1.1 502 Bad Gateway\r\nContent-Length: {}\r\n\r\n{}",
        MAX_ERROR_BODY_BYTES + 6000,
        "e".repeat(MAX_ERROR_BODY_BYTES + 6000)
    );
    let err_cap = execute_against_raw_response(too_big_err)
        .await
        .expect("oversized error body is truncated, not a tool error");
    let parsed: Value = serde_json::from_str(&err_cap).expect("valid error JSON");
    assert_eq!(parsed["status"], "upstream_error");
    assert_eq!(parsed["http_status"], 502);
    let body = parsed["body"].as_str().expect("error body string");
    assert_eq!(body.len(), 65_536 + "...[truncated]".len());
    assert!(body.ends_with("...[truncated]"));
}

#[tokio::test]
async fn delegated_json_with_vendor_includes_vendor_field() {
    let _guard = SecEnvGuard::clear_gateway_env();
    let ok_body = r#"{"answer":42}"#;
    let ok_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{ok_body}",
        ok_body.len()
    );
    let (ok_port, ok_server) = spawn_raw_responder(ok_resp.into_bytes()).await;
    std::env::set_var(ENABLE_NOUS_ENV, "1");
    std::env::set_var(VENDOR_TOKEN_ENV, "gw-vendor-secret");
    std::env::set_var(VENDOR_URL_ENV, format!("http://127.0.0.1:{ok_port}"));

    let delegated = timeout(
        TEST_TIMEOUT,
        ManagedToolGatewayHandler.execute(json!({"tool": "search", "vendor": "firecrawl"})),
    )
    .await
    .expect("delegated timed out")
    .expect("delegated should succeed");
    let parsed: Value = serde_json::from_str(&delegated).expect("valid delegated JSON");
    assert_eq!(parsed["status"], "delegated");
    assert_eq!(parsed["vendor"], "firecrawl");
    assert_eq!(parsed["result"]["answer"], 42);
    let _ = ok_server.await;
}

#[tokio::test]
async fn vendor_upstream_error_redacts_echoed_bearer() {
    let _guard = SecEnvGuard::clear_gateway_env();
    std::env::set_var(ENABLE_NOUS_ENV, "1");
    std::env::set_var(VENDOR_TOKEN_ENV, "gw-vendor-secret");

    let err_body = "upstream denied Bearer gw-vendor-secret";
    let err_resp = format!(
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\n\r\n{err_body}",
        err_body.len()
    );
    let (err_port, err_server) = spawn_raw_responder(err_resp.into_bytes()).await;
    std::env::set_var(VENDOR_URL_ENV, format!("http://127.0.0.1:{err_port}"));

    let upstream = timeout(
        TEST_TIMEOUT,
        ManagedToolGatewayHandler.execute(json!({"tool": "search", "vendor": "firecrawl"})),
    )
    .await
    .expect("upstream error timed out")
    .expect("upstream error returns structured payload");
    let parsed_err: Value = serde_json::from_str(&upstream).expect("valid error JSON");
    assert_eq!(parsed_err["status"], "upstream_error");
    assert_eq!(parsed_err["http_status"], 401);
    assert_eq!(parsed_err["vendor"], "firecrawl");
    let body_text = parsed_err["body"].as_str().expect("error body string");
    assert!(
        !body_text.contains("gw-vendor-secret"),
        "bearer leaked: {body_text}"
    );
    assert!(
        body_text.contains("[REDACTED]"),
        "expected redaction: {body_text}"
    );
    let _ = err_server.await;
}

#[tokio::test]
async fn delegated_plain_text_without_vendor_preserves_body() {
    let _guard = SecEnvGuard::clear_gateway_env();
    let raw_body = "plain-ok-text";
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{raw_body}",
        raw_body.len()
    );
    let (port, server) = spawn_raw_responder(resp.into_bytes()).await;
    std::env::set_var(GATEWAY_URL_ENV, format!("http://localhost:{port}"));

    let out = timeout(
        TEST_TIMEOUT,
        ManagedToolGatewayHandler.execute(json!({"tool": "echo"})),
    )
    .await
    .expect("localhost request timed out")
    .expect("localhost request succeeds");
    let parsed: Value = serde_json::from_str(&out).expect("valid JSON");
    assert_eq!(parsed["status"], "delegated");
    assert_eq!(parsed["result"], "plain-ok-text");
    assert!(parsed.get("vendor").is_none());
    let _ = server.await;
}
