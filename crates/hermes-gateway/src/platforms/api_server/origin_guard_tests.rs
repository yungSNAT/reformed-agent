use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::RwLock;

use crate::platforms::webhook_auth::ParsedHeaders;

use super::{check_tokenless_headers, is_loopback_authority, is_loopback_origin};
use crate::platforms::api_server::{
    handle_connection, ApiServerRuntime, ResponseMailbox, ResponseStore, RunCancelRegistry,
    RunStore,
};

const REJECTED_AUTHORITIES: &[&str] = &[
    "",
    "evil.example",
    "evil.example:8642",
    "localhost.evil.example",
    "sub.localhost",
    "localhost.",
    "0.0.0.0",
    "0.0.0.0:8642",
    "192.168.1.10:8642",
    "127.1",
    "0177.0.0.1",
    "127.0.0.01",
    "127.0.0.1.",
    "localhost:",
    "localhost:0",
    "localhost:08642",
    "localhost:+80",
    "localhost:65536",
    "localhost:80:80",
    "user@localhost:8642",
    "localhost/path",
    "::1",
    "[::1",
    "[::1]extra",
    "[::1]:0",
    "[::1]:080",
    "[::1]:+80",
    "[::1]:65536",
    "[::]",
    "[::127.0.0.1]",
    "[::ffff:127.0.0.1]",
    "[::ffff:127.0.0.1]:8642",
    "[::ffff:7f00:1]",
    "[::1%25lo]",
    "[127.0.0.1]:8642",
    "[localhost]:8642",
];

const REJECTED_ORIGINS: &[&str] = &[
    "",
    "null",
    "file://",
    "file://localhost",
    "ftp://localhost:8642",
    "ws://localhost:8642",
    "http://evil.example",
    "https://evil.example:8642",
    "http://localhost.evil.example",
    "http://localhost:8642/",
    "http://localhost:8642/api",
    "http://localhost:8642?q=1",
    "http://localhost:8642#x",
    "http://localhost:3000 https://evil.example",
    "http://user@localhost:8642",
    "localhost:8642",
];

fn parse_headers(raw: &str) -> ParsedHeaders {
    let (_, _, headers) = ParsedHeaders::parse_strict(raw.as_bytes()).expect("valid head");
    headers
}

fn test_runtime(dir: &Path, auth_token: Option<&str>) -> ApiServerRuntime {
    ApiServerRuntime {
        mailbox: Arc::new(RwLock::new(ResponseMailbox::default())),
        response_store: Arc::new(RwLock::new(ResponseStore::default())),
        run_cancels: Arc::new(RwLock::new(RunCancelRegistry::default())),
        run_store: Arc::new(RwLock::new(RunStore::default())),
        cron_scheduler: Arc::new(hermes_cron::cron_scheduler_for_data_dir(dir.to_path_buf())),
        inbound_tx: Arc::new(RwLock::new(None)),
        auth_token: auth_token.map(str::to_owned),
    }
}

async fn send_raw(runtime: ApiServerRuntime, raw: &[u8]) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let (stream, peer) = listener.accept().await.expect("accept");
        handle_connection(stream, peer, runtime)
            .await
            .expect("handle_connection");
    });

    let mut client = tokio::net::TcpStream::connect(addr).await.expect("connect");
    client.write_all(raw).await.expect("write");
    client.shutdown().await.expect("shutdown");
    let mut buf = Vec::new();
    client.read_to_end(&mut buf).await.expect("read");
    server.await.expect("server join");
    String::from_utf8_lossy(&buf).into_owned()
}

#[test]
fn loopback_authority_accepts_strict_loopback_hosts_and_ports() {
    for allowed in [
        "localhost",
        "LOCALHOST",
        "localhost:8642",
        "127.0.0.1",
        "127.0.0.1:8642",
        "127.0.0.2:1",
        "127.255.255.254:65535",
        "[::1]",
        "[::1]:8642",
        "[0:0:0:0:0:0:0:1]:8080",
    ] {
        assert!(
            is_loopback_authority(allowed),
            "expected loopback authority: {allowed}"
        );
    }
}

#[test]
fn loopback_authority_rejects_foreign_and_malformed_hosts() {
    for rejected in REJECTED_AUTHORITIES {
        assert!(
            !is_loopback_authority(rejected),
            "expected rejection for authority: {rejected}"
        );
    }
}

#[test]
fn loopback_origin_requires_http_or_https_loopback_without_path_or_userinfo() {
    for allowed in [
        "http://localhost",
        "https://localhost:3000",
        "HTTP://LOCALHOST:8642",
        "http://127.0.0.1:8642",
        "https://[::1]:8642",
    ] {
        assert!(
            is_loopback_origin(allowed),
            "expected loopback origin: {allowed}"
        );
    }
    for rejected in REJECTED_ORIGINS {
        assert!(
            !is_loopback_origin(rejected),
            "expected rejection for origin: {rejected}"
        );
    }
}

#[test]
fn check_tokenless_headers_accepts_loopback_and_local_fetch_sites() {
    for raw in [
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1:8642",
        "GET /health HTTP/1.1\r\nHost: localhost:8642\r\nOrigin: http://localhost:3000\r\nSec-Fetch-Site: same-site",
        "GET /health HTTP/1.1\r\nHost: [::1]:8642\r\nSec-Fetch-Site: SAME-ORIGIN",
        "GET /health HTTP/1.1\r\nHost: localhost\r\nSec-Fetch-Site: none",
    ] {
        assert!(check_tokenless_headers(&parse_headers(raw)).is_ok(), "{raw}");
    }
}

#[test]
fn check_tokenless_headers_rejects_missing_foreign_duplicate_and_cross_site() {
    let cases = [
        ("GET /health HTTP/1.1", 400, "Missing Host header"),
        (
            "GET /health HTTP/1.1\r\nHost: rebind.evil.example:8642",
            403,
            "Forbidden Host header",
        ),
        (
            "GET /health HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:3000\r\nOrigin: https://evil.example",
            400,
            "Duplicate Origin header",
        ),
        (
            "GET /health HTTP/1.1\r\nHost: localhost\r\nOrigin: null",
            403,
            "Forbidden Origin header",
        ),
        (
            "GET /health HTTP/1.1\r\nHost: localhost\r\nSec-Fetch-Site: same-origin\r\nSec-Fetch-Site: cross-site",
            403,
            "Cross-site browser request forbidden",
        ),
        (
            "GET /health HTTP/1.1\r\nHost: localhost\r\nSec-Fetch-Site: ",
            403,
            "Cross-site browser request forbidden",
        ),
        (
            "GET /health HTTP/1.1\r\nHost: localhost\r\nSec-Fetch-Site: same-origin, cross-site",
            403,
            "Cross-site browser request forbidden",
        ),
        (
            "GET /health HTTP/1.1\r\nHost: localhost\r\nSec-Fetch-Site: unknown",
            403,
            "Cross-site browser request forbidden",
        ),
    ];
    for (raw, expected_status, expected_msg) in cases {
        let err =
            check_tokenless_headers(&parse_headers(raw)).expect_err("expected guard rejection");
        assert_eq!(err.status.code, expected_status, "{raw}");
        assert_eq!(err.message, expected_msg, "{raw}");
    }
}

#[tokio::test]
async fn tokenless_connection_refuses_dns_rebinding_and_cross_site_requests() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let runtime = test_runtime(tmp.path(), None);
    let body = r#"{"input":"should not execute"}"#;
    let rebind_req = format!(
        "POST /v1/runs HTTP/1.1\r\nHost: rebind.evil.example:8642\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    let resp = send_raw(runtime.clone(), rebind_req.as_bytes()).await;
    assert!(resp.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{resp}");
    assert!(resp.contains("Forbidden Host header"), "{resp}");
    assert!(runtime.run_store.read().await.records.is_empty());

    let missing_host = send_raw(runtime.clone(), b"GET /health HTTP/1.1\r\n\r\n").await;
    assert!(missing_host.starts_with("HTTP/1.1 400 Bad Request\r\n"));

    let dup_host = send_raw(
        runtime.clone(),
        b"GET /health HTTP/1.1\r\nHost: localhost\r\nHost: rebind.evil.example\r\n\r\n",
    )
    .await;
    assert!(dup_host.starts_with("HTTP/1.1 400 Bad Request\r\n"));

    let bad_origin = send_raw(
        runtime.clone(),
        b"GET /v1/models HTTP/1.1\r\nHost: 127.0.0.1:8642\r\nOrigin: https://evil.example\r\n\r\n",
    )
    .await;
    assert!(bad_origin.starts_with("HTTP/1.1 403 Forbidden\r\n"));

    let cross_site = send_raw(
        runtime.clone(),
        b"GET /v1/models HTTP/1.1\r\nHost: localhost:8642\r\nSec-Fetch-Site: cross-site\r\n\r\n",
    )
    .await;
    assert!(cross_site.starts_with("HTTP/1.1 403 Forbidden\r\n"));
}

#[tokio::test]
async fn tokenless_connection_allows_local_clients_and_preserves_cron_fire_auth() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let runtime = test_runtime(tmp.path(), None);

    let cli_ok = send_raw(
        runtime.clone(),
        b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n",
    )
    .await;
    assert!(cli_ok.starts_with("HTTP/1.1 200 OK\r\n"), "{cli_ok}");

    let browser_ok = send_raw(
        runtime.clone(),
        b"GET /health HTTP/1.1\r\nHost: 127.0.0.1:8642\r\nOrigin: http://localhost:3000\r\nSec-Fetch-Site: same-site\r\n\r\n",
    )
    .await;
    assert!(
        browser_ok.starts_with("HTTP/1.1 200 OK\r\n"),
        "{browser_ok}"
    );

    // POST /api/cron/fire uses its own dedicated bearer token and fails closed with 401.
    let cron_post = send_raw(
        runtime.clone(),
        b"POST /api/cron/fire HTTP/1.1\r\nHost: rebind.evil.example\r\nContent-Length: 2\r\n\r\n{}",
    )
    .await;
    assert!(
        cron_post.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
        "{cron_post}"
    );

    // Non-POST methods on /api/cron/fire still go through the tokenless origin guard.
    let cron_get = send_raw(
        runtime,
        b"GET /api/cron/fire HTTP/1.1\r\nHost: rebind.evil.example\r\n\r\n",
    )
    .await;
    assert!(
        cron_get.starts_with("HTTP/1.1 403 Forbidden\r\n"),
        "{cron_get}"
    );
}

#[tokio::test]
async fn bearer_authenticated_connection_allows_remote_host_and_origin() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let runtime = test_runtime(tmp.path(), Some("fixture-api-bearer-value"));
    let ok = send_raw(
        runtime.clone(),
        b"GET /health HTTP/1.1\r\nHost: api.example.com\r\nOrigin: https://app.example.com\r\nSec-Fetch-Site: cross-site\r\nAuthorization: Bearer fixture-api-bearer-value\r\n\r\n",
    )
    .await;
    assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");

    let unauth = send_raw(
        runtime,
        b"GET /health HTTP/1.1\r\nHost: api.example.com\r\n\r\n",
    )
    .await;
    assert!(
        unauth.starts_with("HTTP/1.1 401 Unauthorized\r\n"),
        "{unauth}"
    );
}
