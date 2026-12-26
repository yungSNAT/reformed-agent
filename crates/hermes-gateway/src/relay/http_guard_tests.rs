// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::net::SocketAddr;
use std::time::Duration;

use reqwest::Client;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use url::Url;

use super::http_guard::{
    build_relay_http_client, build_relay_http_client_from_builder, read_bounded_bytes,
    read_bounded_json, read_bounded_text, PLATFORM_JSON_MAX_BYTES, SMALL_HTTP_BODY_MAX_BYTES,
};
use super::*;

const RELAY_PROXY_CHILD_ENV: &str = "HERMES_RELAY_LOOPBACK_PROXY_CHILD";

fn userinfo_url(scheme: &str, user: &str, pass: Option<&str>, host_and_path: &str) -> String {
    let mut url = format!("{scheme}://{user}");
    if let Some(secret) = pass {
        url.push(':');
        url.push_str(secret);
    }
    url.push('@');
    url.push_str(host_and_path);
    url
}

fn append_http_chunk(wire: &mut Vec<u8>, payload: &[u8]) {
    wire.extend_from_slice(format!("{:x}\r\n", payload.len()).as_bytes());
    wire.extend_from_slice(payload);
    wire.extend_from_slice(b"\r\n");
}

pub(crate) fn fixed_length_response(status: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    [head.into_bytes(), body.to_vec()].concat()
}

pub(crate) fn declared_length_only_response(status: &str, declared_len: usize) -> Vec<u8> {
    format!("HTTP/1.1 {status}\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n")
        .into_bytes()
}

pub(crate) fn chunked_response(status: &str, chunks: &[&[u8]]) -> Vec<u8> {
    let mut wire =
        format!("HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
            .into_bytes();
    for chunk in chunks {
        append_http_chunk(&mut wire, chunk);
    }
    wire.extend_from_slice(b"0\r\n\r\n");
    wire
}

pub(crate) fn oversize_chunked_response(status: &str, max_bytes: usize) -> Vec<u8> {
    let chunk_size = 32 * 1024;
    let block = vec![b' '; chunk_size];
    let full_chunks = max_bytes / chunk_size;
    let remainder = max_bytes % chunk_size;
    let mut wire =
        format!("HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
            .into_bytes();
    for _ in 0..full_chunks {
        append_http_chunk(&mut wire, &block);
    }
    if remainder > 0 {
        append_http_chunk(&mut wire, &block[..remainder]);
    }
    append_http_chunk(&mut wire, b"x");
    wire.extend_from_slice(b"0\r\n\r\n");
    wire
}

fn parse_content_length_header(line: &str) -> Option<usize> {
    let (name, val) = line.split_once(':')?;
    name.eq_ignore_ascii_case("content-length")
        .then(|| val.trim().parse::<usize>().ok())
        .flatten()
}

async fn drain_http_request(reader: &mut BufReader<TcpStream>) {
    let mut line = String::new();
    let mut content_length = 0usize;
    while reader.read_line(&mut line).await.unwrap_or(0) > 0 {
        if line == "\r\n" {
            break;
        }
        if let Some(len) = parse_content_length_header(&line) {
            content_length = len;
        }
        line.clear();
    }
    if content_length > 0 {
        let mut body = vec![0u8; content_length.min(1024 * 1024)];
        let _ = reader.read_exact(&mut body).await;
    }
}

pub(crate) async fn spawn_raw_http_server(replies: Vec<Vec<u8>>) -> (SocketAddr, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind raw mock HTTP listener");
    let addr = listener.local_addr().expect("mock HTTP listener addr");
    let handle = tokio::spawn(async move {
        for reply in replies {
            let (socket, _) = listener.accept().await.expect("accept mock HTTP client");
            let mut reader = BufReader::new(socket);
            drain_http_request(&mut reader).await;
            let _ = reader.get_mut().write_all(&reply).await;
            let _ = reader.get_mut().shutdown().await;
        }
    });
    (addr, handle)
}

pub(crate) async fn await_server(handle: JoinHandle<()>) {
    tokio::time::timeout(Duration::from_secs(10), handle)
        .await
        .expect("mock HTTP server timed out")
        .expect("mock HTTP server panicked");
}

pub(crate) fn loopback_client() -> Client {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("loopback test client")
}

#[test]
fn relay_urls_reject_control_characters_and_embedded_userinfo() {
    for raw in [
        "https://idp.example.test/token\r\nX-Injected: 1",
        "https://idp.example.test/token\n",
        "https://idp.example.test/\ttoken",
        "https://idp.example.test/tok\0en",
        "https://idp.example.test/tok\u{007f}en",
        "https://idp.example.test/tok\u{0085}en",
    ] {
        let err = require_tls_or_loopback_relay_url(raw).expect_err("control char must fail");
        assert!(err.contains("control characters"), "{err}");
    }

    let userinfo_cases = [
        userinfo_url("https", "alice", None, "idp.example.test/token"),
        userinfo_url("https", "alice", Some("pw"), "idp.example.test/token"),
        userinfo_url("https", "", Some("pw"), "idp.example.test/token"),
        userinfo_url("https", "", Some(""), "idp.example.test/token"),
        userinfo_url("https", "", None, "idp.example.test/token"),
        userinfo_url("wss", "alice", Some("pw"), "relay.example.test/ws"),
        userinfo_url("http", "alice", Some("pw"), "127.0.0.1:8080/token"),
        userinfo_url("ws", "alice", None, "localhost:8080/ws"),
        "https:///@idp.example.test/token".into(),
        "https:/@idp.example.test/token".into(),
        "https:@idp.example.test/token".into(),
    ];
    for raw in &userinfo_cases {
        let err = require_tls_or_loopback_relay_url(raw).expect_err("userinfo must fail");
        assert!(err.contains("userinfo"), "{raw} -> {err}");
    }

    let ok = require_tls_or_loopback_relay_url(" https://idp.example.test/token?email=a@b.test ")
        .expect("surrounding ASCII spaces and query @ remain valid");
    assert_eq!(ok.as_str(), "https://idp.example.test/token?email=a@b.test");
    assert!(require_tls_or_loopback_relay_url("https://idp.example.test").is_ok());
    assert!(relay_dial_url(&userinfo_cases[5]).is_err());
    assert!(relay_media_base_url(&userinfo_cases[5]).is_err());
    assert!(relay_policy_url(&userinfo_cases[5]).is_none());
}

#[test]
fn parsed_userinfo_is_rejected_even_if_the_raw_authority_has_none() {
    let raw = "https://idp.example.test/token";
    let mut user = Url::parse(raw).unwrap();
    user.set_username("demo").unwrap();
    let mut password = Url::parse(raw).unwrap();
    password.set_password(Some("fixture")).unwrap();
    for url in [user, password] {
        assert!(http_guard::ensure_no_url_userinfo(raw, url).is_err());
    }
}

#[test]
fn relay_http_client_builder_covers_remote_loopback_and_builder_failure() {
    let timeout = Duration::from_secs(5);
    for raw in [
        "https://idp.example.test/token",
        "http://127.0.0.1:8080/token",
        "http://[::1]:8080/token",
        "http://localhost:8080/token",
        "http://localhost.:8080/token",
    ] {
        let url = Url::parse(raw).expect("valid test URL");
        build_relay_http_client(&url, timeout).expect("relay HTTP client must build");
    }

    let err = build_relay_http_client_from_builder(Client::builder().user_agent("\n"))
        .expect_err("invalid user agent must fail client build");
    assert!(!err.is_empty(), "builder error must be descriptive");
    assert_eq!(SMALL_HTTP_BODY_MAX_BYTES, 64 * 1024);
    assert_eq!(PLATFORM_JSON_MAX_BYTES, 4 * 1024 * 1024);
}

struct FailingDnsResolver;

impl reqwest::dns::Resolve for FailingDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            Err(Box::new(std::io::Error::other(format!(
                "unexpected DNS lookup for pinned host '{host}'"
            ))) as Box<dyn std::error::Error + Send + Sync>)
        })
    }
}

#[tokio::test]
async fn relay_http_client_builder_pins_localhost_without_dns_lookup() {
    let body = fixed_length_response("200 OK", b"ok");
    let (addr, server) = spawn_raw_http_server(vec![body.clone(), body]).await;
    let port = addr.port();
    for raw in [
        format!("http://localhost:{port}/token"),
        format!("http://localhost.:{port}/token"),
    ] {
        let url = Url::parse(&raw).expect("valid localhost URL");
        let client = build_relay_http_client_from_builder(
            http_guard::relay_http_client_builder(&url, Duration::from_secs(5))
                .dns_resolver(std::sync::Arc::new(FailingDnsResolver)),
        )
        .expect("pinned localhost client must build");
        let resp = client
            .get(url)
            .send()
            .await
            .expect("pinned localhost must bypass DNS resolver");
        assert_eq!(read_bounded_text(resp, 64).await.expect("body"), "ok");
    }
    await_server(server).await;
}

fn child_test_filter(test_name: &str) -> String {
    let full = format!("{}::{test_name}", module_path!());
    full.split_once("::")
        .map(|(_, rest)| rest.to_string())
        .unwrap_or(full)
}

async fn run_proxy_bypass_child_assertions() {
    let body = fixed_length_response("200 OK", br#"{"access_token":"pinned-loopback-token"}"#);
    let (addr, server) = spawn_raw_http_server(vec![body.clone(), body.clone(), body]).await;
    let port = addr.port();
    for url in [
        format!("http://127.0.0.1:{port}/token"),
        format!("http://localhost:{port}/token"),
        format!("http://localhost.:{port}/token"),
    ] {
        let cfg = RelayIdentityProviderConfig::new(url, "fixture-client", "fixture-secret", "");
        let token = relay_fetch_client_credentials_identity_token(&cfg)
            .await
            .expect("loopback relay fetch must bypass proxy and pin localhost");
        assert_eq!(token, "pinned-loopback-token");
    }
    await_server(server).await;
}

#[tokio::test]
async fn relay_loopback_bypasses_http_proxy_and_pins_localhost() {
    if std::env::var_os(RELAY_PROXY_CHILD_ENV).is_some() {
        run_proxy_bypass_child_assertions().await;
        return;
    }

    let trap_listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind proxy trap listener");
    let trap_addr = trap_listener.local_addr().expect("trap listener addr");
    let proxy_url = format!("http://{trap_addr}");
    let filter = child_test_filter("relay_loopback_bypasses_http_proxy_and_pins_localhost");

    let out = tokio::task::spawn_blocking(move || {
        let exe = std::env::current_exe().expect("test binary"); // nosemgrep: rust.lang.security.current-exe.current-exe
        let mut cmd = std::process::Command::new(exe);
        cmd.args([filter.as_str(), "--exact", "--nocapture"])
            .env(RELAY_PROXY_CHILD_ENV, "1")
            .env("HTTP_PROXY", &proxy_url)
            .env("http_proxy", &proxy_url)
            .env("ALL_PROXY", &proxy_url)
            .env("all_proxy", &proxy_url)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy");
        crate::test_child::run_command_bounded(&mut cmd, "relay-loopback-proxy-child")
    })
    .await
    .expect("spawn_blocking proxy child");

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "child proxy-bypass test failed:\n{stdout}\n{stderr}"
    );
    tokio::time::timeout(Duration::from_millis(10), trap_listener.accept())
        .await
        .expect_err("loopback relay requests must not hit ambient HTTP_PROXY");
}

#[tokio::test]
async fn read_bounded_bytes_enforces_exact_and_oversize_limits() {
    let half = vec![b'a'; SMALL_HTTP_BODY_MAX_BYTES / 2];
    let replies = vec![
        fixed_length_response("200 OK", &vec![b'x'; SMALL_HTTP_BODY_MAX_BYTES]),
        declared_length_only_response("200 OK", SMALL_HTTP_BODY_MAX_BYTES + 1),
        chunked_response("200 OK", &[&half, &half]),
        oversize_chunked_response("200 OK", SMALL_HTTP_BODY_MAX_BYTES),
        oversize_chunked_response("200 OK", 100),
    ];
    let (addr, server) = spawn_raw_http_server(replies).await;
    let client = loopback_client();
    let url = format!("http://{addr}/bytes");

    let exact = read_bounded_bytes(
        client.get(&url).send().await.expect("exact"),
        SMALL_HTTP_BODY_MAX_BYTES,
    )
    .await
    .expect("exact 64 KiB fixed body");
    assert_eq!(exact.len(), SMALL_HTTP_BODY_MAX_BYTES);

    let declared_err = read_bounded_bytes(
        client.get(&url).send().await.expect("declared over"),
        SMALL_HTTP_BODY_MAX_BYTES,
    )
    .await
    .expect_err("declared oversize must fast-fail");
    assert!(declared_err.contains("exceeds maximum size of 65536 bytes"));

    let chunked_ok = read_bounded_bytes(
        client.get(&url).send().await.expect("chunked exact"),
        SMALL_HTTP_BODY_MAX_BYTES,
    )
    .await
    .expect("exact 64 KiB chunked body");
    assert_eq!(chunked_ok.len(), SMALL_HTTP_BODY_MAX_BYTES);

    for cap in [SMALL_HTTP_BODY_MAX_BYTES, 100] {
        let err = read_bounded_bytes(client.get(&url).send().await.expect("chunked over"), cap)
            .await
            .expect_err("chunked oversize must fail");
        assert!(err.contains(&format!("exceeds maximum size of {cap} bytes")));
    }

    await_server(server).await;
}

#[tokio::test]
async fn read_bounded_text_handles_truncation_lossy_utf8_and_cap() {
    let truncated = b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort";
    let replies = vec![
        truncated.to_vec(),
        fixed_length_response("200 OK", b"bad\xffutf8"),
        declared_length_only_response("200 OK", 65),
        fixed_length_response("200 OK", b"{bad"),
    ];
    let (addr, server) = spawn_raw_http_server(replies).await;
    let client = loopback_client();
    let url = format!("http://{addr}/secret-path-marker");

    let trunc_err = read_bounded_bytes(
        client.get(&url).send().await.expect("truncated"),
        SMALL_HTTP_BODY_MAX_BYTES,
    )
    .await
    .expect_err("truncated body must fail");
    assert!(!trunc_err.contains("secret-path-marker"), "{trunc_err}");

    let lossy = read_bounded_text(client.get(&url).send().await.expect("lossy"), 64)
        .await
        .expect("lossy UTF-8 text");
    assert!(lossy.contains('\u{fffd}'), "{lossy}");

    let text_over = read_bounded_text(client.get(&url).send().await.expect("text over"), 64)
        .await
        .expect_err("oversize text must fail");
    assert!(text_over.contains("exceeds maximum size of 64 bytes"));

    let parse_err =
        read_bounded_json::<Value>(client.get(&url).send().await.expect("bad json"), 64)
            .await
            .expect_err("invalid JSON");
    assert!(!parse_err.is_empty());

    await_server(server).await;
}

#[tokio::test]
async fn relay_token_fetch_enforces_64kib_json_cap() {
    let mut exact_json = br#"{"access_token":"exact-64k"}"#.to_vec();
    exact_json.resize(SMALL_HTTP_BODY_MAX_BYTES, b' ');
    let replies = vec![
        fixed_length_response("200 OK", &exact_json),
        declared_length_only_response("200 OK", SMALL_HTTP_BODY_MAX_BYTES + 1),
        oversize_chunked_response("200 OK", SMALL_HTTP_BODY_MAX_BYTES),
    ];
    let (addr, server) = spawn_raw_http_server(replies).await;
    let cfg = RelayIdentityProviderConfig::new(format!("http://{addr}/token"), "cid", "csec", "");

    let ok = relay_fetch_client_credentials_identity_token(&cfg)
        .await
        .expect("exact 64 KiB token response");
    assert_eq!(ok, "exact-64k");

    for label in ["declared oversize", "chunked oversize"] {
        let err = relay_fetch_client_credentials_identity_token(&cfg)
            .await
            .expect_err(label);
        assert!(
            matches!(err, RelayIdentityTokenError::Request(ref msg) if msg.contains("65536")),
            "{label}: {err:?}"
        );
    }

    await_server(server).await;
}

#[tokio::test]
async fn relay_token_fetch_rejects_userinfo_and_malformed_json() {
    let replies = vec![fixed_length_response("200 OK", b"not-valid-json")];
    let (addr, server) = spawn_raw_http_server(replies).await;

    let bad_cfg =
        RelayIdentityProviderConfig::new(format!("http://{addr}/token"), "cid", "csec", "");
    let bad_json = relay_fetch_client_credentials_identity_token(&bad_cfg)
        .await
        .expect_err("malformed JSON must fail");
    assert!(matches!(bad_json, RelayIdentityTokenError::Request(_)));

    let bad_userinfo = RelayIdentityProviderConfig::new(
        userinfo_url("http", "u", Some("p"), &format!("{addr}/token")),
        "cid",
        "csec",
        "",
    );
    let userinfo_err = relay_fetch_client_credentials_identity_token(&bad_userinfo)
        .await
        .expect_err("userinfo token URL must fail");
    assert!(
        matches!(userinfo_err, RelayIdentityTokenError::Request(ref msg) if msg.contains("userinfo"))
    );

    await_server(server).await;
}
