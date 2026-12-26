// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::Url;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

use super::tests::{assert_no_request, serve_once, serve_stalled, serve_truncated_eof, EnvGuard};
use super::{
    loopback_client_builder, parse_json, parse_json_with_limit, read_error_body,
    read_error_body_with_limit, ModalHttpClient, MAX_ERROR_BODY_BYTES, MAX_JSON_BODY_BYTES,
};
use crate::{managed_modal::ManagedModalBackend, modal::ModalBackend};
use hermes_core::{AgentError, TerminalBackend};

struct CountingFailDns {
    calls: Arc<AtomicUsize>,
}

impl Resolve for CountingFailDns {
    fn resolve(&self, _name: Name) -> Resolving {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            let err: Box<dyn std::error::Error + Send + Sync> =
                Box::new(io::Error::other("unexpected dns lookup for localhost"));
            Err::<Addrs, _>(err)
        })
    }
}

async fn drain_http_headers(stream: &mut TcpStream) {
    let mut buf = Vec::new();
    let mut scratch = [0u8; 1024];
    loop {
        let read = stream.read(&mut scratch).await.expect("read request");
        buf.extend_from_slice(&scratch[..read]);
        if read == 0 || buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
}

async fn serve_raw_bytes(listener: &TcpListener, raw: Vec<u8>) {
    timeout(Duration::from_secs(5), async {
        let (mut socket, _) = listener.accept().await.expect("accept connection");
        drain_http_headers(&mut socket).await;
        let _ = socket.write_all(&raw).await;
        let _ = socket.shutdown().await;
    })
    .await
    .expect("raw stub deadline");
}

fn sized_response(status: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

fn chunked_response(status: &str, chunks: &[&[u8]]) -> Vec<u8> {
    let mut out =
        format!("HTTP/1.1 {status}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
            .into_bytes();
    for chunk in chunks {
        out.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
        out.extend_from_slice(chunk);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}

fn build_client_under_proxy(proxy_url: &str) -> ModalHttpClient {
    let _lock = hermes_config::managed_gateway::test_lock::lock();
    let _g1 = EnvGuard::set("HTTP_PROXY", Some(proxy_url));
    let _g2 = EnvGuard::set("http_proxy", Some(proxy_url));
    let _g3 = EnvGuard::set("NO_PROXY", Some(""));
    let _g4 = EnvGuard::set("no_proxy", Some(""));
    ModalHttpClient::new()
}

#[test]
fn for_url_routes_loopback_schemes_to_pinned_client() {
    let client = ModalHttpClient::new();
    for loopback_url in [
        "http://localhost:8080/v1/execute",
        "https://localhost:8443/v1/execute",
        "https://127.0.0.1:8443/v1/execute",
        "https://[::1]:8443/v1/execute",
    ] {
        let parsed = Url::parse(loopback_url).expect("valid loopback url");
        assert!(
            std::ptr::eq(client.for_url(&parsed), &client.loopback),
            "{loopback_url} must select loopback client"
        );
    }
    let remote = Url::parse("https://api.modal.com/v1/execute").expect("valid remote url");
    assert!(std::ptr::eq(client.for_url(&remote), &client.https));
}

#[tokio::test]
async fn localhost_loopback_client_pins_dns_and_bypasses_proxy() {
    let target = TcpListener::bind("127.0.0.1:0").await.expect("bind target");
    let port = target.local_addr().expect("target addr").port();
    let proxy = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let proxy_url = format!("http://{}", proxy.local_addr().expect("proxy addr"));

    let calls = Arc::new(AtomicUsize::new(0));
    let pinned = loopback_client_builder()
        .timeout(Duration::from_secs(5))
        .dns_resolver(Arc::new(CountingFailDns {
            calls: Arc::clone(&calls),
        }))
        .build()
        .expect("build pinned client");

    let url = Url::parse(&format!("http://localhost:{port}/v1/execute")).expect("localhost url");
    let server = tokio::spawn(async move {
        serve_once(&target, "200 OK", "", r#"{"ok":true}"#).await;
        serve_once(&target, "200 OK", "", r#"{"ok":true}"#).await;
    });

    let resp1 = pinned.get(url.clone()).send().await.expect("pinned send");
    let parsed1: serde_json::Value = parse_json(resp1, "pinned json")
        .await
        .expect("parse pinned json");
    assert_eq!(parsed1["ok"], true);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(pinned
        .get("https://unpinned.invalid/")
        .send()
        .await
        .is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let modal_client = build_client_under_proxy(&proxy_url);
    let resp2 = modal_client
        .for_url(&url)
        .get(url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .expect("no-proxy localhost send");
    let parsed2: serde_json::Value = parse_json(resp2, "modal localhost json")
        .await
        .expect("parse modal localhost json");
    assert_eq!(parsed2["ok"], true);

    server.await.expect("server join");
    assert_no_request(&proxy).await;
}

async fn bind_loopback_client(path: &str) -> (TcpListener, String, ModalHttpClient) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}{path}", listener.local_addr().expect("addr"));
    (listener, url, ModalHttpClient::new())
}

#[tokio::test]
async fn read_error_body_enforces_64kib_cap_and_lossy_utf8() {
    assert_eq!(MAX_ERROR_BODY_BYTES, 65_536);
    let (listener, url, client) = bind_loopback_client("/err").await;
    let exact = "e".repeat(MAX_ERROR_BODY_BYTES);
    let exact_server = exact.clone();
    let over_sized = sized_response(
        "500 Internal Server Error",
        &[b'x'; MAX_ERROR_BODY_BYTES + 1],
    );
    let cut = "x".repeat(MAX_ERROR_BODY_BYTES);
    let half = vec![b'x'; MAX_ERROR_BODY_BYTES / 2];
    let over_chunked = chunked_response("500 Internal Server Error", &[&half, &half, b"z"]);
    let non_utf8 = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 4\r\nConnection: close\r\n\r\nbad\xff".to_vec();

    let server = tokio::spawn(async move {
        serve_once(&listener, "500 Internal Server Error", "", &exact_server).await;
        serve_raw_bytes(&listener, over_sized).await;
        serve_raw_bytes(&listener, over_chunked).await;
        serve_raw_bytes(&listener, non_utf8).await;
    });

    let r1 = client.loopback.get(&url).send().await.expect("send exact");
    let b1 = read_error_body(r1, "Modal err").await.expect("exact ok");
    assert_eq!(b1, exact);

    let r2 = client.loopback.get(&url).send().await.expect("send cl");
    let b2 = read_error_body(r2, "Modal err").await.expect("cl over");
    assert!(b2 == cut, "kept {} bytes", b2.len());

    let r3 = client.loopback.get(&url).send().await.expect("send chunk");
    let b3 = read_error_body(r3, "Modal err").await.expect("chunk over");
    assert!(b3 == cut, "kept {} bytes", b3.len());

    let r4 = client.loopback.get(&url).send().await.expect("send utf8");
    let b4 = read_error_body_with_limit(r4, "Modal err", 16)
        .await
        .expect("lossy ok");
    assert_eq!(b4, "bad\u{fffd}");

    server.await.expect("server join");
}

#[tokio::test]
async fn read_error_body_cuts_inside_a_chunk_and_stops_at_the_limit() {
    let (listener, url, client) = bind_loopback_client("/cut").await;
    let split = chunked_response("502 Bad Gateway", &[b"abcd", b"efgh"]);
    let server = tokio::spawn(async move {
        serve_raw_bytes(&listener, split).await;
        serve_stalled(&listener, Some(("502 Bad Gateway", "partial"))).await;
    });

    let r1 = client.loopback.get(&url).send().await.expect("send split");
    let b1 = read_error_body_with_limit(r1, "Modal err", 6).await;
    assert_eq!(b1.expect("cut body"), "abcdef");

    // The rest never comes, so waiting for it would lose the bytes that did.
    let r2 = client.loopback.get(&url).send().await.expect("send stall");
    let b2 = read_error_body_with_limit(r2, "Modal err", 7).await;
    assert_eq!(b2.expect("full limit"), "partial");

    server.await.expect("server join");
}

#[tokio::test]
async fn an_oversized_error_page_keeps_the_status_and_lets_a_workspace_go() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let origin = format!("http://{}", listener.local_addr().expect("addr"));
    let page = sized_response("502 Bad Gateway", &[b'x'; MAX_ERROR_BODY_BYTES + 1]);
    let server = tokio::spawn(async move {
        serve_once(&listener, "200 OK", "", r#"{"id":"ws-1"}"#).await;
        serve_raw_bytes(&listener, page.clone()).await;
        serve_raw_bytes(&listener, page).await;
    });

    let token = concat!("fixture", "-only");
    let mut managed = ManagedModalBackend::new(token).with_direct_root_for_test(&origin);
    managed.ensure_workspace().await.expect("create workspace");
    managed
        .destroy_workspace()
        .await
        .expect("a non-2xx answer is only a warning");
    assert!(managed.workspace_id().is_none());

    let modal = ModalBackend::new(Some("demo".into()), Some(token.into()), 20, 64)
        .with_api_root_for_test(&origin);
    let error = modal.read_file("/f", None, None).await.expect_err("502");
    assert!(
        matches!(&error, AgentError::Io(message) if message.contains("502 Bad Gateway: xxx")),
        "the status is missing from the error"
    );

    server.await.expect("server join");
}

#[tokio::test]
async fn parse_json_enforces_16mib_header_cap_streaming_cap_and_eof() {
    assert_eq!(MAX_JSON_BODY_BYTES, 16_777_216);
    let (listener, url, client) = bind_loopback_client("/json").await;
    let over_head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        MAX_JSON_BODY_BYTES + 1
    )
    .into_bytes();
    let over_chunked =
        chunked_response("200 OK", &[b"{\"a\":\"", &[b'b'; 40], &[b'c'; 40], b"\"}"]);

    let server = tokio::spawn(async move {
        serve_once(&listener, "200 OK", "", r#"{"a":1}"#).await;
        serve_raw_bytes(&listener, over_head).await;
        serve_raw_bytes(&listener, over_chunked).await;
        serve_truncated_eof(&listener, "200 OK", r#"{"partial":1"#).await;
    });

    let r0 = client.loopback.get(&url).send().await.expect("send exact");
    let exact = parse_json_with_limit::<serde_json::Value>(r0, "Modal json", 7)
        .await
        .expect("a body of exactly the limit");
    assert_eq!(exact["a"], 1);

    let r1 = client.loopback.get(&url).send().await.expect("send head");
    let e1 = parse_json::<serde_json::Value>(r1, "Modal json")
        .await
        .expect_err("16mib head rejected");
    assert!(matches!(e1, AgentError::Io(ref msg) if msg.contains("byte limit")));

    let r2 = client.loopback.get(&url).send().await.expect("send chunk");
    let e2 = parse_json_with_limit::<serde_json::Value>(r2, "Modal json", 64)
        .await
        .expect_err("chunked overflow rejected");
    assert!(matches!(e2, AgentError::Io(ref msg) if msg.contains("byte limit")));

    let r3 = client.loopback.get(&url).send().await.expect("send eof");
    let e3 = parse_json::<serde_json::Value>(r3, "Modal json")
        .await
        .expect_err("truncated eof rejected");
    assert!(matches!(e3, AgentError::Io(_)));

    server.await.expect("server join");
}

#[tokio::test]
async fn read_error_body_returns_empty_string_on_truncated_eof() {
    let (listener, url, client) = bind_loopback_client("/eof").await;
    let server = tokio::spawn(async move {
        serve_truncated_eof(&listener, "500 Internal Server Error", "partial").await;
    });

    let resp = client.loopback.get(&url).send().await.expect("send eof");
    let body = read_error_body(resp, "Modal err")
        .await
        .expect("truncated eof yields empty body");
    assert!(body.is_empty());

    server.await.expect("server join");
}
