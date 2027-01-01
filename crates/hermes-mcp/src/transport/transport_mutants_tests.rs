// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashMap;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};

use super::sandbox_policy::{
    command_basename, default_allowlist, is_inherited_env_key, is_sensitive_env_key,
    parse_allowlist, positive_env_value, raw_program_name_windows, remove_env_key_ci,
    DEFAULT_MCP_MAX_MESSAGE_BYTES_BALANCED, DEFAULT_MCP_MAX_MESSAGE_BYTES_RELAXED,
    DEFAULT_MCP_MAX_MESSAGE_BYTES_STRICT,
};
use super::sse_framing::SseResponseFinder;
use super::stdio::{read_content_length_message, read_stdio_line};
use super::{HttpSseTransport, McpTransport};
use crate::McpError;

#[test]
fn sandbox_policy_constants_env_parsing_and_allowlist_helpers() {
    assert_eq!(DEFAULT_MCP_MAX_MESSAGE_BYTES_STRICT, 1_048_576);
    assert_eq!(DEFAULT_MCP_MAX_MESSAGE_BYTES_BALANCED, 2_097_152);
    assert_eq!(DEFAULT_MCP_MAX_MESSAGE_BYTES_RELAXED, 8_388_608);

    assert_eq!(positive_env_value(Some("0"), 99usize), 99);
    assert_eq!(positive_env_value(Some("5"), 99usize), 5);
    assert_eq!(positive_env_value(None, 99usize), 99);
    assert_eq!(positive_env_value(Some("0"), 15u64), 15);
    assert_eq!(positive_env_value(Some("7"), 15u64), 7);

    assert_eq!(
        parse_allowlist(" Node , , Python3 "),
        vec!["node".to_string(), "python3".to_string()]
    );
    assert_eq!(command_basename("/usr/local/bin/MyTool"), "mytool");
    if std::env::var("HERMES_MCP_SANDBOX_ALLOWED_COMMANDS").is_err() {
        let defaults = default_allowlist();
        assert!(defaults.contains(&"node".to_string()));
        assert!(defaults.contains(&"python3".to_string()));
    }
}

#[test]
fn sandbox_policy_sensitive_inherited_and_windows_helpers() {
    for key in [
        "MY_API_KEY",
        "MY_TOKEN",
        "MY_SECRET",
        "MY_PASSWORD",
        "MY_AUTH",
        "MY_COOKIE",
        "MY_SESSION",
    ] {
        assert!(is_sensitive_env_key(key), "{key} must be sensitive");
        assert!(!is_inherited_env_key(key), "{key} must not inherit");
    }
    assert!(!is_sensitive_env_key("PLAIN_VAR"));
    assert!(is_inherited_env_key("PATH"));
    assert!(!is_inherited_env_key("CUSTOM_UNLISTED_VAR"));

    assert_eq!(
        raw_program_name_windows(r"C:\Windows\System32\cmd.exe."),
        Some("cmd.exe")
    );
    assert_eq!(raw_program_name_windows("C:cmd.exe"), Some("cmd.exe"));
    assert_eq!(raw_program_name_windows("1:tool.exe"), Some("1:tool.exe"));
    assert_eq!(raw_program_name_windows(""), None);
    assert_eq!(raw_program_name_windows("a/.."), None);
    assert_eq!(raw_program_name_windows("C:"), None);

    let mut env = HashMap::from([
        ("Path".to_string(), "old".to_string()),
        ("HOME".to_string(), "/home/u".to_string()),
    ]);
    remove_env_key_ci(&mut env, "PATH");
    assert!(!env.contains_key("Path"));
    assert_eq!(env.get("HOME").map(String::as_str), Some("/home/u"));
}

#[test]
fn sse_finder_consume_and_request_filtering() {
    let mut finder = SseResponseFinder::default();
    let mut buf = b"data: a\n\n\ndata: b\n\n".to_vec();
    let first = finder.next_event(&buf).expect("first event");
    assert_eq!(first, 0..9);
    buf.drain(..first.end);
    finder.consume(first.end);
    let blank = finder.next_event(&buf).expect("leading blank line event");
    assert_eq!(blank, 0..1);
    buf.drain(..blank.end);
    finder.consume(blank.end);
    let second = finder.next_event(&buf).expect("second event");
    assert_eq!(second, 0..9);

    let mut finder = SseResponseFinder::default();
    let stream = concat!(
        "data: {\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n\n",
        "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n\n",
    );
    let end = finder
        .find(stream.as_bytes())
        .unwrap()
        .expect("response event");
    assert_eq!(end, stream.len());
}

#[tokio::test]
async fn stdio_header_limits_and_protocol_error_codes() {
    let mut json_line = BufReader::new(&b"{\"id\":1}\n"[..]);
    assert!(matches!(
        read_content_length_message(&mut json_line, 64).await,
        Err(McpError::Protocol { code: -32700, .. })
    ));

    let mut exact_limit = "X-Pad: 1\r\n".repeat(31);
    exact_limit.push_str("Content-Length: 8\r\n\r\n{\"id\":1}");
    let mut ok_reader = BufReader::new(exact_limit.as_bytes());
    let ok = read_content_length_message(&mut ok_reader, 64)
        .await
        .expect("32 headers must be accepted");
    assert_eq!(ok["id"], 1);

    let mut too_many = "X-Pad: 1\r\n".repeat(33);
    too_many.push_str("Content-Length: 8\r\n\r\n{\"id\":1}");
    let mut over_reader = BufReader::new(too_many.as_bytes());
    assert!(matches!(
        read_content_length_message(&mut over_reader, 64).await,
        Err(McpError::Protocol { code: -32700, .. })
    ));

    let mut hdr_under_line = BufReader::new(&b"Content-Length: 8\n"[..]);
    assert!(matches!(
        read_stdio_line(&mut hdr_under_line, &mut Vec::new(), 64).await,
        Err(McpError::Protocol { code: -32700, .. })
    ));
    let mut bad_json = BufReader::new(&b"{bad\n"[..]);
    assert!(matches!(
        read_stdio_line(&mut bad_json, &mut Vec::new(), 64).await,
        Err(McpError::Protocol { code: -32700, .. })
    ));
}

async fn spawn_single_reply(reply: &'static str) -> (String, tokio::task::JoinHandle<()>) {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let stub = tokio::spawn(async move {
        let (mut stream, _) = server.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf).await.unwrap();
        stream.write_all(reply.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
    });
    (url, stub)
}

#[tokio::test]
async fn http_sse_handles_plain_sse_fallback_non_message_events_timeout_and_close() {
    let (url, stub) = spawn_single_reply(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{}}\n\n",
    )
    .await;
    let mut sse = HttpSseTransport::new(&url, None);
    sse.send(serde_json::json!({"jsonrpc":"2.0","id":5,"method":"ping"}))
        .await
        .unwrap();
    assert_eq!(sse.receive().await.unwrap()["id"], 5);
    stub.await.unwrap();

    sse.started = true;
    sse.legacy_sse = true;
    sse.session_id = Some("s1".to_string());
    sse.protocol_version = Some("2025-03-26");
    sse.pending.push_back(serde_json::json!({"id": 1}));
    sse.close().await.unwrap();
    assert!(!sse.started);
    assert!(!sse.legacy_sse);
    assert!(sse.session_id.is_none());
    assert!(sse.protocol_version.is_none());
    assert!(sse.pending.is_empty());
}

#[tokio::test]
async fn http_sse_receive_skips_non_message_events_and_reports_stream_timeout() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let stub = tokio::spawn(async move {
        let (mut stream, _) = server.accept().await.unwrap();
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf).await.unwrap();
        stream
            .write_all(
                concat!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n",
                    "mcp-message-endpoint: /mcp/custom\r\n\r\n",
                    "event: ping\ndata: not-json\n\n",
                    "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{}}\n\n",
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        stream.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let mut sse = HttpSseTransport::new(&url, None);
    sse.sse_read_timeout = Duration::from_millis(60);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    assert!(sse.switch_to_legacy(deadline).await.unwrap());
    assert!(sse
        .message_endpoint
        .as_deref()
        .is_some_and(|ep| ep.ends_with("/mcp/custom")));
    assert_eq!(sse.receive().await.unwrap()["id"], 9);
    let err = sse.receive().await.unwrap_err().to_string();
    assert!(err.contains("event stream within"), "{err}");
    stub.abort();
}
