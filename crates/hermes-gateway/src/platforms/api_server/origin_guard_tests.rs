// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Host and Origin rules for a server without an auth token, checked on the
//! header text and through the connection handler.

use super::origin_guard::refused_header;
use super::peer_owner_tests::{peer_test_runtime, roundtrip_with_verifier};
use super::{ApiServerRuntime, RunRecord};

const FOREIGN_HOST: &str = "Host: rebind.example:8090\r\n";
const FOREIGN_ORIGIN: &str = "Host: 127.0.0.1:8090\r\nOrigin: https://page.example\r\n";
const LOCAL_CLIENT: &str = "Host: 127.0.0.1:8090\r\n";

/// Sends a body the way a browser can without a CORS preflight request.
async fn send(runtime: &ApiServerRuntime, request_line: &str, headers: &str, body: &str) -> String {
    let request = format!(
        "{request_line} HTTP/1.1\r\n{headers}Content-Type: text/plain\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    // The peer check passes, so only the header check can answer 403.
    let (response, _) =
        roundtrip_with_verifier(runtime.clone(), request.as_bytes(), None, Ok(())).await;
    response
}

fn assert_status(response: &str, status: &str) {
    assert!(
        response.starts_with(&format!("HTTP/1.1 {status}\r\n")),
        "expected {status}: {response}"
    );
}

fn assert_refused(response: &str, header: &str) {
    assert_status(response, "403 Forbidden");
    let body = response.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    let json: serde_json::Value = serde_json::from_str(body).expect("parse refusal JSON body");
    assert_eq!(json["error"]["type"], "auth_error");
    let message = json["error"]["message"]
        .as_str()
        .expect("read refusal message");
    assert!(
        message.starts_with(&format!("Refused because of the {header} header.")),
        "{message}"
    );
    assert!(
        message.contains("platforms.api_server.auth_token"),
        "{message}"
    );
}

#[test]
fn loopback_hosts_and_origins_pass() {
    for host in [
        "localhost",
        "LOCALHOST:8090",
        "127.0.0.1:8090",
        "127.0.0.2",
        "[::1]",
        "[::1]:8090",
        "[::ffff:127.0.0.1]:8090",
    ] {
        let head = format!("GET / HTTP/1.1\r\nHost: {host}");
        assert_eq!(refused_header(&head), None, "{host}");
    }
    for origin in [
        "http://localhost:3000",
        "http://127.0.0.1:8090",
        "https://[::1]:3000",
    ] {
        let head = format!("POST / HTTP/1.1\r\nhost: 127.0.0.1:8090\r\norigin: {origin}");
        assert_eq!(refused_header(&head), None, "{origin}");
    }
    assert_eq!(refused_header("GET /health HTTP/1.0"), None);
}

#[test]
fn foreign_hosts_are_refused() {
    for host in [
        "",
        "rebind.example:8090",
        "localhost.page.example",
        "sub.localhost",
        "0.0.0.0:8090",
        "192.168.1.10:8090",
        "host.docker.internal:8090",
        "localhost:65536",
    ] {
        let head = format!("GET / HTTP/1.1\r\nHost: {host}");
        assert_eq!(refused_header(&head), Some("Host"), "{host:?}");
    }
}

#[test]
fn foreign_and_opaque_origins_are_refused() {
    for origin in [
        "",
        "null",
        "file://",
        "app://localhost",
        "tauri://localhost",
        "chrome-extension://abcdef",
        "https://page.example",
        "http://localhost.page.example",
        "http://localhost:3000 https://page.example",
    ] {
        let head = format!("POST / HTTP/1.1\r\nHost: localhost:8090\r\nOrigin: {origin}");
        assert_eq!(refused_header(&head), Some("Origin"), "{origin:?}");
    }
}

#[tokio::test]
async fn foreign_origin_cannot_create_change_or_delete_a_job() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let runtime = peer_test_runtime(dir.path(), None);
    let job = r#"{"name":"report","schedule":"*/5 * * * *","prompt":"original"}"#;

    let response = send(&runtime, "POST /api/jobs", FOREIGN_ORIGIN, job).await;
    assert_refused(&response, "Origin");
    assert!(runtime.cron_scheduler.list_jobs().await.is_empty());

    // The same request without an Origin works, so the body itself is valid.
    let response = send(&runtime, "POST /api/jobs", LOCAL_CLIENT, job).await;
    assert_status(&response, "200 OK");
    let jobs = runtime.cron_scheduler.list_jobs().await;
    assert_eq!(jobs.len(), 1);

    let path = format!("/api/jobs/{}", jobs[0].id);
    for (method, body) in [("PATCH", r#"{"prompt":"changed"}"#), ("DELETE", "")] {
        let response = send(&runtime, &format!("{method} {path}"), FOREIGN_ORIGIN, body).await;
        assert_refused(&response, "Origin");
    }
    let jobs = runtime.cron_scheduler.list_jobs().await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].prompt, "original");
}

#[tokio::test]
async fn opaque_origin_cannot_start_a_run() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let runtime = peer_test_runtime(dir.path(), None);
    let headers = "Host: 127.0.0.1\r\nOrigin: null\r\n";
    let response = send(&runtime, "POST /v1/runs", headers, r#"{"input":"hello"}"#).await;
    assert_refused(&response, "Origin");
    assert!(runtime.run_store.read().await.records.is_empty());
}

#[tokio::test]
async fn foreign_host_cannot_read_jobs_or_run_events() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let runtime = peer_test_runtime(dir.path(), None);
    let mut record = RunRecord::new(
        "run_fixture".into(),
        "session".into(),
        "user".into(),
        None,
        None,
        None,
    );
    record.status = "completed".into();
    runtime.run_store.write().await.insert(record);

    for request_line in ["GET /api/jobs", "GET /v1/runs/run_fixture/events"] {
        let response = send(&runtime, request_line, FOREIGN_HOST, "").await;
        assert_refused(&response, "Host");
        assert!(!response.contains("rebind.example"), "{response}");
        assert!(!response.contains("text/event-stream"), "{response}");

        // A followed link sends a loopback Host and no Origin, and is still served.
        let followed_link = "Host: 127.0.0.1:8090\r\nSec-Fetch-Site: cross-site\r\n";
        let response = send(&runtime, request_line, followed_link, "").await;
        assert_status(&response, "200 OK");
    }
}

#[tokio::test]
async fn token_lets_in_a_client_that_sends_it_but_not_a_preflight() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let foreign = format!("{FOREIGN_HOST}Origin: https://page.example\r\n");
    let tokenless = peer_test_runtime(dir.path(), None);
    let response = send(&tokenless, "GET /health", &foreign, "").await;
    assert_refused(&response, "Host");

    let runtime = peer_test_runtime(dir.path(), Some("fixture-token"));
    let with_token = format!("{foreign}Authorization: Bearer fixture-token\r\n");
    let response = send(&runtime, "GET /health", &with_token, "").await;
    assert_status(&response, "200 OK");
    for request_line in ["GET /health", "OPTIONS /v1/chat/completions"] {
        let response = send(&runtime, request_line, &foreign, "").await;
        assert_status(&response, "401 Unauthorized");
    }
}

#[tokio::test]
async fn cron_fire_keeps_its_own_token_check() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let runtime = peer_test_runtime(dir.path(), None);
    let response = send(&runtime, "POST /api/cron/fire", FOREIGN_HOST, "{}").await;
    assert_status(&response, "401 Unauthorized");
    assert!(
        response.contains("Missing Chronos bearer token"),
        "{response}"
    );
    let response = send(&runtime, "GET /api/cron/fire", FOREIGN_HOST, "").await;
    assert_refused(&response, "Host");
}

#[tokio::test]
async fn refusal_after_a_large_body_is_read_in_full() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let runtime = peer_test_runtime(dir.path(), None);
    let body = "x".repeat(1 << 20);
    let response = send(&runtime, "POST /v1/chat/completions", FOREIGN_ORIGIN, &body).await;
    assert_refused(&response, "Origin");
}

#[tokio::test]
async fn a_second_origin_is_refused_by_the_server() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let runtime = peer_test_runtime(dir.path(), None);
    let one = format!("{LOCAL_CLIENT}Origin: http://localhost:3000\r\n");
    let response = send(&runtime, "GET /health", &one, "").await;
    assert_status(&response, "200 OK");
    let two = format!("{one}Origin: https://page.example\r\n");
    let response = send(&runtime, "GET /health", &two, "").await;
    assert_refused(&response, "Origin");
}

#[tokio::test]
async fn spaces_around_a_configured_token_are_ignored() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let runtime = peer_test_runtime(dir.path(), Some(" fixture-token "));
    for (token, status) in [
        ("fixture-token", "200 OK"),
        ("other-token", "401 Unauthorized"),
    ] {
        let headers = format!("{LOCAL_CLIENT}Authorization: Bearer {token}\r\n");
        let response = send(&runtime, "GET /health", &headers, "").await;
        assert_status(&response, status);
    }
}

#[test]
fn duplicate_headers_userinfo_paths_and_malformed_ports_are_refused() {
    assert_eq!(
        refused_header("GET / HTTP/1.1\r\nHost: localhost:8090\r\nHost: evil.example:8090"),
        Some("Host")
    );
    assert_eq!(
        refused_header(
            "POST / HTTP/1.1\r\nHost: localhost:8090\r\nOrigin: http://localhost:3000\r\nOrigin: https://evil.example"
        ),
        Some("Origin")
    );
    for bad_host in [
        "user@localhost:8090",
        "localhost:",
        "localhost:0",
        "localhost:abc",
        "[::1]:",
        "[::1]:0",
        "local\thost:8090",
        "localhost:8090\\path",
        "localhost:8090?x=1",
        "localhost:8090#frag",
        "localhost:8090/path",
        // Without a port, only the characters themselves give these away.
        "localhost?x=1",
        "localhost#frag",
        "localhost\\path",
        "localhost/path",
        "localhost/",
        "http://localhost:8090",
    ] {
        let head = format!("GET / HTTP/1.1\r\nHost: {bad_host}");
        assert_eq!(refused_header(&head), Some("Host"), "{bad_host:?}");
    }
    for bad_origin in [
        "http://user@localhost:3000",
        "http://localhost:3000/",
        "http://localhost:3000/path",
        "http://localhost:3000?x=1",
        "http://localhost:3000#frag",
        "http://localhost:3000\\path",
        "http://local\thost:3000",
        "http://localhost?x=1",
        "http://localhost#frag",
        "http://localhost\\path",
        "http://localhost/",
        "http://localhost/path",
        "http://localhost:",
        "http://localhost:0",
    ] {
        let head = format!("POST / HTTP/1.1\r\nHost: localhost:8090\r\nOrigin: {bad_origin}");
        assert_eq!(refused_header(&head), Some("Origin"), "{bad_origin:?}");
    }
}

#[tokio::test]
async fn blank_auth_token_does_not_accept_empty_bearer_or_bypass_origin_guard() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let runtime = peer_test_runtime(dir.path(), Some("   "));
    let headers = format!("{FOREIGN_ORIGIN}Authorization: Bearer \r\n");
    let response = send(&runtime, "GET /health", &headers, "").await;
    assert_refused(&response, "Origin");
}
