// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::thread;

use hermes_core::AgentError;
use serde_json::{json, Value};

use super::super::client::{send_a2a_jsonrpc, A2aClientOptions};
use super::super::http::serve_listener;
use super::super::{A2aServerState, A2A_PATH};
use super::{format_bind_addr, validate_a2a_bind};

fn spawn_server(
    state: A2aServerState,
    count: usize,
) -> (SocketAddr, thread::JoinHandle<Result<(), AgentError>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || serve_listener(&listener, Some(count), &state));
    (addr, handle)
}

fn post_a2a_json(addr: SocketAddr, extra_headers: &str, body: &str) -> (String, Value) {
    let req = format!(
        "POST {A2A_PATH} HTTP/1.1\r\n{extra_headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream.write_all(req.as_bytes()).expect("write request");
    let mut raw = String::new();
    stream.read_to_string(&mut raw).expect("read response");
    let (head, json_body) = raw.split_once("\r\n\r\n").expect("HTTP separator");
    let parsed: Value = serde_json::from_str(json_body).expect("JSON body");
    (head.to_string(), parsed)
}

#[test]
fn bind_validation_and_ipv6_formatting() {
    assert_eq!(format_bind_addr("::1", 9127), "[::1]:9127");
    assert_eq!(format_bind_addr("[::1]", 9127), "[::1]:9127");
    assert_eq!(format_bind_addr("127.0.0.1", 9127), "127.0.0.1:9127");
    assert_eq!(format_bind_addr("[localhost]", 9127), "localhost:9127");
    for host in ["0.0.0.0", "::", "192.168.1.5", "example.com"] {
        assert!(validate_a2a_bind(host, None).is_err(), "refuse {host}");
        assert!(
            validate_a2a_bind(host, Some("   ")).is_err(),
            "refuse blank"
        );
        assert!(
            validate_a2a_bind(host, Some("s3cr3t")).is_ok(),
            "allow {host}"
        );
    }
    for host in ["127.0.0.1", "::1", "localhost"] {
        assert!(
            validate_a2a_bind(host, None).is_ok(),
            "allow loopback {host}"
        );
    }
}

#[tokio::test]
async fn bearer_auth_checks_edge_cases_and_www_authenticate_header() {
    let (addr, server) = spawn_server(A2aServerState::new(Some("s3cr3t".to_string())), 7);
    let host = format!("Host: 127.0.0.1:{}\r\n", addr.port());
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"message/send","params":{"message":"hi"}}"#;

    let rejected_headers = [
        host.clone(),
        format!("{host}Authorization: Bearer wrong\r\n"),
        format!("{host}Authorization: Bearer s3cr3t\r\nAuthorization: Bearer s3cr3t\r\n"),
        format!("{host}Authorization: Basic dXNlcjpwYXNz\r\n"),
        format!("{host}Authorization: Bearer \r\n"),
    ];
    for extra in rejected_headers {
        let (head, _) = post_a2a_json(addr, &extra, body);
        assert!(head.starts_with("HTTP/1.1 401 Unauthorized"), "{head}");
        assert!(
            head.contains("WWW-Authenticate: Bearer"),
            "missing challenge: {head}"
        );
    }

    let lower = format!("{host}Authorization: bearer s3cr3t\r\n");
    let (head_lower, body_lower) = post_a2a_json(addr, &lower, body);
    assert!(head_lower.starts_with("HTTP/1.1 200 OK"), "{head_lower}");
    assert_eq!(body_lower["result"]["state"], "submitted");

    let opts = A2aClientOptions {
        bearer_token: Some("s3cr3t".to_string()),
        allow_loopback_http: true,
    };
    let ok = send_a2a_jsonrpc(
        &format!("http://{addr}{A2A_PATH}"),
        "message/send",
        json!({"message": "authed"}),
        &opts,
    )
    .await
    .expect("valid bearer roundtrip");
    assert_eq!(ok["result"]["state"], "submitted");

    server.join().expect("join server").expect("server ok");
}

#[test]
fn loopback_tokenless_enforces_host_header_guards() {
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"message/send","params":{"message":"hi"}}"#;
    let bad_hosts = [
        "Host: evil.example\r\n",
        "",
        "Host: 127.0.0.1\r\nHost: 127.0.0.1\r\n",
        "Host: @127.0.0.1:9127\r\n",
        "Host: 127.0.0.1:\r\n",
        "Host: 127.0.0.1/path\r\n",
        "Host: 127.0.0.1:0\r\n",
    ];
    let good_hosts = [
        "Host: [::1]:9127\r\n",
        "Host: localhost.\r\n",
        "Host: LOCALHOST\r\n",
    ];
    let total = bad_hosts.len() + good_hosts.len();
    let (addr, server) = spawn_server(A2aServerState::default(), total);
    for extra in bad_hosts {
        let (head, resp) = post_a2a_json(addr, extra, body);
        assert!(head.starts_with("HTTP/1.1 403 Forbidden"), "{head}");
        assert_eq!(resp["error"], "forbidden_host");
    }
    for extra in good_hosts {
        let (head, resp) = post_a2a_json(addr, extra, body);
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        assert_eq!(resp["result"]["state"], "submitted");
    }
    server.join().expect("join server").expect("server ok");
}

#[test]
fn loopback_tokenless_enforces_origin_header_guards() {
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"message/send","params":{"message":"hi"}}"#;
    let bad_origins = [
        "Host: 127.0.0.1\r\nOrigin: https://evil.example\r\n",
        "Host: 127.0.0.1\r\nOrigin: null\r\n",
        "Host: 127.0.0.1\r\nOrigin: http://localhost:3000\r\nOrigin: http://localhost:3000\r\n",
        "Host: 127.0.0.1\r\nOrigin: http://@127.0.0.1:3000\r\n",
        "Host: 127.0.0.1\r\nOrigin: http://127.0.0.1:\r\n",
        "Host: 127.0.0.1\r\nOrigin: http://127.0.0.1:3000/\r\n",
    ];
    let (addr, server) = spawn_server(A2aServerState::default(), bad_origins.len() + 1);
    for extra in bad_origins {
        let (head, resp) = post_a2a_json(addr, extra, body);
        assert!(head.starts_with("HTTP/1.1 403 Forbidden"), "{head}");
        assert_eq!(resp["error"], "forbidden_origin");
    }
    let valid = "Host: 127.0.0.1\r\nOrigin: http://localhost:3000\r\n";
    let (head, resp) = post_a2a_json(addr, valid, body);
    assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
    assert_eq!(resp["result"]["state"], "submitted");
    server.join().expect("join server").expect("server ok");
}
