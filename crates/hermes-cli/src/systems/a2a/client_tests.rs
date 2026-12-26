// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::io::{ErrorKind, Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::Duration;

use serde_json::json;

use super::super::MAX_A2A_RESPONSE_BYTES;
use super::{
    has_valid_raw_authority, send_a2a_jsonrpc, validate_a2a_endpoint_url, A2aClientOptions,
};

fn loopback_opts() -> A2aClientOptions {
    A2aClientOptions {
        bearer_token: None,
        allow_loopback_http: true,
    }
}

fn spawn_raw_responder(response: Vec<u8>) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock responder");
    let addr = listener.local_addr().expect("mock addr");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept mock client");
        let mut req_buf = [0_u8; 4096];
        let _ = stream.read(&mut req_buf);
        let mut offset = 0_usize;
        while offset < response.len() {
            let end = (offset + 16 * 1024).min(response.len());
            if stream.write_all(&response[offset..end]).is_err() {
                break;
            }
            offset = end;
        }
    });
    (format!("http://{addr}/a2a"), handle)
}

#[tokio::test]
async fn outbound_ssrf_guard_blocks_unsafe_remote_urls() {
    let blocked_strict = [
        "http://example.com/a2a",
        "https://169.254.169.254/latest/meta-data",
        "https://10.0.0.1/a2a",
        "https://192.168.1.1/a2a",
        "http://127.0.0.1:9127/a2a",
        "https://127.0.0.1:9127/a2a",
        "https://[::1]:9127/a2a",
        "https://[::ffff:169.254.169.254]/a2a",
        "https://user:pass@example.com/a2a",
        "https://metadata.google.internal/a2a",
        "ftp://example.com/a2a",
        "https:///a2a",
        "https://sub.localhost/a2a",
        "https://localhost.localdomain/a2a",
        "https://example.com:0/a2a",
        "https://:443/a2a",
        "https://168.63.129.16/a2a",
        "https://[::ffff:168.63.129.16]/a2a",
        "https://[64:ff9b::168.63.129.16]/a2a",
        "https://[2002:a83f:8110::1]/a2a",
        "https://example%2ecom/a2a",
    ];
    let strict = A2aClientOptions::default();
    for raw in blocked_strict {
        assert!(
            validate_a2a_endpoint_url(raw, false).is_err(),
            "strict must reject {raw}"
        );
        let res = send_a2a_jsonrpc(raw, "tasks/get", json!({"id": "1"}), &strict).await;
        assert!(res.is_err(), "send_a2a_jsonrpc must reject {raw}");
    }
    assert!(validate_a2a_endpoint_url("https://agent.example.com/a2a", false).is_ok());
}

#[test]
fn validate_endpoint_blocks_all_non_public_ip_and_authority_cases() {
    let blocked = [
        "no-scheme-url",
        "https://[::1/a2a",
        "https://[::1]junk/a2a",
        "https://0.0.0.1/a2a",
        "https://240.0.0.1/a2a",
        "https://100.64.0.1/a2a",
        "https://198.18.0.1/a2a",
        "https://192.0.0.1/a2a",
        "https://192.88.99.1/a2a",
        "https://224.0.0.1/a2a",
        "https://192.0.2.1/a2a",
        "https://255.255.255.255/a2a",
        "https://[::]/a2a",
        "https://[ff02::1]/a2a",
        "https://[fe80::1]/a2a",
        "https://[fc00::1]/a2a",
        "https://[100::1]/a2a",
        "https://[2001:0::1]/a2a",
        "https://[2001:db8::1]/a2a",
        "https://[3fff::1]/a2a",
        "https://[64:ff9b:1::1]/a2a",
    ];
    for raw in blocked {
        assert!(
            validate_a2a_endpoint_url(raw, false).is_err(),
            "strict must reject {raw}"
        );
    }
    assert!(validate_a2a_endpoint_url("https://1.1.1.1/a2a", false).is_ok());
    assert!(validate_a2a_endpoint_url("https://[2606:4700:4700::1111]/a2a", false).is_ok());
    assert!(super::build_a2a_client(false).is_ok());
}

#[test]
fn raw_authority_check_refuses_each_malformed_form_by_itself() {
    for authority in [
        "",
        "user@example.com",
        "example%2ecom",
        "exa\\mple.com",
        ":443",
        "exa mple.com",
        "exa\u{1}mple.com",
        "example.com:",
        "example.com:0443",
        "example.com:65536",
        "[::1",
        "[::1]junk",
    ] {
        assert!(
            !has_valid_raw_authority(&format!("https://{authority}/a2a")),
            "must refuse {authority:?}"
        );
    }
    for authority in ["example.com", "example.com:443", "[::1]", "[::1]:9127"] {
        assert!(
            has_valid_raw_authority(&format!("https://{authority}/a2a")),
            "must accept {authority:?}"
        );
    }
}

#[tokio::test]
async fn outbound_loopback_opt_in_rejects_malformed_and_strips_transport_url() {
    let blocked_loopback = [
        "http://example.com/a2a",
        "http://@127.0.0.1:9127/a2a",
        "http://127.0.0.1:/a2a",
        "http://%31%32%37.0.0.1:9127/a2a",
    ];
    for raw in blocked_loopback {
        assert!(
            validate_a2a_endpoint_url(raw, true).is_err(),
            "loopback opt-in must reject {raw}"
        );
    }
    assert!(validate_a2a_endpoint_url("http://127.0.0.1:9127/a2a", true).is_ok());
    assert!(validate_a2a_endpoint_url("http://[::1]:9127/a2a", true).is_ok());

    let closed = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = closed.local_addr().expect("ephemeral addr").port();
    drop(closed);
    let url = format!("http://127.0.0.1:{port}/a2a?token=secret-query-value");
    let err = send_a2a_jsonrpc(&url, "tasks/get", json!({"id": "1"}), &loopback_opts())
        .await
        .expect_err("closed port must fail");
    assert!(
        !err.to_string().contains("secret-query-value"),
        "URL leaked: {err}"
    );
}

#[tokio::test]
async fn outbound_refuses_302_redirect_without_contacting_target() {
    let target = TcpListener::bind("127.0.0.1:0").expect("bind target");
    target.set_nonblocking(true).expect("nonblocking target");
    let target_addr = target.local_addr().expect("target addr");

    let raw_302 = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/a2a\r\n\
         Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let (url, handle) = spawn_raw_responder(raw_302.into_bytes());
    let opts = loopback_opts();
    let send = send_a2a_jsonrpc(&url, "tasks/get", json!({"id": "1"}), &opts);
    let err = tokio::time::timeout(Duration::from_secs(10), send)
        .await
        .expect("a followed redirect would wait on the silent target")
        .expect_err("302 redirect must fail");
    assert!(
        err.to_string().contains("redirect"),
        "unexpected err: {err}"
    );
    assert!(
        matches!(target.accept(), Err(ref err) if err.kind() == ErrorKind::WouldBlock),
        "redirect target must never be contacted"
    );
    handle.join().expect("join redirector");
}

#[tokio::test]
async fn outbound_handles_http_errors_and_invalid_json() {
    for status_line in ["401 Unauthorized", "500 Internal Server Error"] {
        let raw = format!(
            "HTTP/1.1 {status_line}\r\ncontent-length: 9999999\r\nconnection: close\r\n\r\n"
        );
        let (url, handle) = spawn_raw_responder(raw.into_bytes());
        let err = send_a2a_jsonrpc(&url, "tasks/get", json!({"id": "1"}), &loopback_opts())
            .await
            .expect_err("non-2xx must fail");
        assert!(err.to_string().contains("returned HTTP"), "err={err}");
        handle.join().expect("join error server");
    }

    let invalid_json =
        b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\n{bad!".to_vec();
    let (url, handle) = spawn_raw_responder(invalid_json);
    let err = send_a2a_jsonrpc(&url, "tasks/get", json!({"id": "1"}), &loopback_opts())
        .await
        .expect_err("invalid JSON must fail");
    assert!(err.to_string().contains("not valid JSON"), "err={err}");
    handle.join().expect("join invalid json");
}

#[tokio::test]
async fn outbound_accepts_exact_1_mib_json_response() {
    let prefix = br#"{"jsonrpc":"2.0","id":"1","result":{"pad":""#;
    let suffix = br#""}}"#;
    let pad_len = MAX_A2A_RESPONSE_BYTES - prefix.len() - suffix.len();
    let mut exact = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
         content-length: {MAX_A2A_RESPONSE_BYTES}\r\nconnection: close\r\n\r\n"
    )
    .into_bytes();
    exact.extend_from_slice(prefix);
    exact.resize(exact.len() + pad_len, b'x');
    exact.extend_from_slice(suffix);
    let (url, handle) = spawn_raw_responder(exact);
    let ok = send_a2a_jsonrpc(&url, "tasks/get", json!({"id": "1"}), &loopback_opts())
        .await
        .expect("exact 1 MiB response must succeed");
    assert_eq!(ok["result"]["pad"].as_str().map(str::len), Some(pad_len));
    handle.join().expect("join exact");
}

#[tokio::test]
async fn outbound_rejects_oversized_response_declared_and_streamed() {
    let over = MAX_A2A_RESPONSE_BYTES + 1;
    let declared_head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
         content-length: {over}\r\nconnection: close\r\n\r\n"
    );
    let (url1, handle1) = spawn_raw_responder(declared_head.into_bytes());
    let err1 = send_a2a_jsonrpc(&url1, "tasks/get", json!({"id": "1"}), &loopback_opts())
        .await
        .expect_err("declared oversize must fail");
    assert!(err1.to_string().contains("exceeded"), "err={err1}");
    handle1.join().expect("join declared");

    let mut streamed = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
         connection: close\r\n\r\n"
        .to_vec();
    streamed.resize(streamed.len() + over, b'a');
    let (url2, handle2) = spawn_raw_responder(streamed);
    let err2 = send_a2a_jsonrpc(&url2, "tasks/get", json!({"id": "1"}), &loopback_opts())
        .await
        .expect_err("streamed oversize must fail");
    assert!(err2.to_string().contains("exceeded"), "err={err2}");
    handle2.join().expect("join streamed");
}

#[tokio::test]
async fn outbound_reports_truncated_response_without_leaking_url() {
    let truncated =
        b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\nconnection: close\r\n\r\nshort".to_vec();
    let (base_url, handle) = spawn_raw_responder(truncated);
    let url = format!("{base_url}?secret=dont-leak");
    let err = send_a2a_jsonrpc(&url, "tasks/get", json!({"id": "1"}), &loopback_opts())
        .await
        .expect_err("truncated response must fail");
    let msg = err.to_string();
    assert!(msg.contains("response read failed"), "err={msg}");
    assert!(!msg.contains("dont-leak"), "URL leaked: {msg}");
    handle.join().expect("join truncated responder");
}
