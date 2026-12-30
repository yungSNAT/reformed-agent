// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[tokio::test]
async fn legacy_http_start_send_receive_and_close_manage_the_response_slot() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", server.local_addr().unwrap());
        let mut transport = HttpTransport::new(&url, Some("fixture-bearer".into()));

        let (started, head) =
            tokio::join!(transport.start(), answer_once(&server, json_reply("{}")));
        started.unwrap();
        assert!(head.starts_with("get /mcp/health "));
        assert!(matches!(
            transport.start().await,
            Err(McpError::ConnectionError(reason)) if reason.contains("already started")
        ));

        let request = serde_json::json!({"jsonrpc": "2.0", "id": 7, "method": "ping"});
        let response = serde_json::json!({"jsonrpc": "2.0", "id": 7, "result": {}});
        transport.set_negotiated_protocol_version("2025-03-26");
        let (sent, (head, body)) = tokio::join!(
            transport.send(request.clone()),
            answer_once_with_body(&server, json_reply(&response.to_string())),
        );
        sent.unwrap();
        assert!(head.starts_with("post /mcp/message "));
        assert!(head.contains("authorization: bearer fixture-bearer"));
        assert!(head.contains("mcp-protocol-version: 2025-03-26"));
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), request);
        assert_eq!(transport.receive().await.unwrap(), response);
        assert!(matches!(
            transport.receive().await,
            Err(McpError::ConnectionError(reason)) if reason.contains("No pending response")
        ));

        let (sent, _) = tokio::join!(
            transport.send(request.clone()),
            answer_once(
                &server,
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 6\r\n\r\ndenied".into(),
            ),
        );
        assert!(matches!(sent, Err(McpError::Auth(reason)) if reason.contains("denied")));
        let (sent, _) = tokio::join!(
            transport.send(request.clone()),
            answer_once(&server, json_reply("invalid json")),
        );
        assert!(matches!(sent, Err(McpError::Protocol { code: -32700, .. })));

        let (sent, _) = tokio::join!(
            transport.send(request),
            answer_once(&server, json_reply(&response.to_string())),
        );
        sent.unwrap();
        transport.close().await.unwrap();
        assert!(transport.receive().await.is_err());
        assert!(transport.protocol_version.is_none());
        let (started, _) = tokio::join!(transport.start(), answer_once(&server, json_reply("{}")));
        started.unwrap();
    })
    .await
    .expect("loopback HTTP exchange timed out");
}

#[tokio::test]
async fn legacy_sse_uses_the_default_post_endpoint_and_recovers_after_a_bad_event() {
    use serde_json::json;

    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let mut transport = HttpSseTransport::new(&url, None);
    let request = json!({"jsonrpc": "2.0", "id": 7, "method": "ping"});
    let ready = json!({"jsonrpc": "2.0", "method": "notifications/ready"});
    let response = json!({"jsonrpc": "2.0", "id": 7, "result": {}});
    let later = json!({"jsonrpc": "2.0", "method": "notifications/resources/list_changed"});
    let batch = json!([ready, response]);
    let events = format!(
        "event: message\ndata: {batch}\n\nevent: message\ndata: not-json\n\nevent: message\ndata: {later}\n\n"
    );

    let serve = async {
        let head = answer_once(&server, json_reply("{}")).await;
        assert!(head.starts_with("get /mcp "), "{head}");
        let (head, body) = answer_once_with_body(
            &server,
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into(),
        )
        .await;
        assert!(head.starts_with("post /mcp "), "{head}");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), request);
        let head = answer_once(
            &server,
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{events}",
                events.len()
            ),
        )
        .await;
        assert!(head.starts_with("get /mcp/sse "), "{head}");
        let (head, body) = answer_once_with_body(
            &server,
            "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n".into(),
        )
        .await;
        assert!(head.starts_with("post /mcp/message "), "{head}");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), request);
    };
    let exchange = async {
        transport.start().await.unwrap();
        transport.send(request.clone()).await.unwrap();
        assert_eq!(transport.receive().await.unwrap(), ready);
        assert_eq!(transport.receive().await.unwrap(), response);
        assert!(matches!(
            transport.receive().await,
            Err(McpError::Protocol { code: -32700, message })
                if message.contains("Invalid JSON in event stream")
        ));
        assert_eq!(transport.receive().await.unwrap(), later);
        assert!(matches!(
            transport.receive().await,
            Err(McpError::ConnectionError(reason)) if reason.contains("No pending response")
        ));
        transport.close().await.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(serve, exchange)
    })
    .await
    .expect("loopback legacy SSE exchange timed out");
}

#[tokio::test]
async fn legacy_http_rejects_an_invalid_server_url() {
    let mut transport = HttpTransport::new("http://[", None);
    assert!(matches!(transport.start().await, Err(McpError::Config(_))));
    assert!(matches!(
        transport.send(serde_json::json!({})).await,
        Err(McpError::Config(_))
    ));
    let mut stream = HttpSseTransport::new("http://[", None);
    assert!(matches!(stream.start().await, Err(McpError::Config(_))));
}

#[tokio::test]
async fn modern_http_checks_probe_fallback_and_reports_transport_errors() {
    use serde_json::json;

    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "server/discover",
        "params": {"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}}
    });
    let legacy_reply = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n";

    tokio::time::timeout(Duration::from_secs(5), async {
        let new_transport = || {
            HttpSseTransport::new(&url, None)
                .with_modern_http(true)
                .unwrap()
        };
        let mut legacy = new_transport();
        legacy.start().await.unwrap();
        let (probe, _) = tokio::join!(
            legacy.probe_modern_http(request.clone()),
            answer_once(&server, legacy_reply.to_owned()),
        );
        assert!(probe.unwrap().is_none());
        assert!(legacy.modern_http.is_none());

        let mut modern = new_transport();
        modern.start().await.unwrap();
        for (response, expected) in [
            (legacy_reply, "Unexpected MCP HTTP response (404)"),
            (
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n",
                "Unexpected MCP HTTP response (503)",
            ),
        ] {
            let (sent, _) = tokio::join!(
                modern.send(request.clone()),
                answer_once(&server, response.to_owned()),
            );
            assert!(
                matches!(sent, Err(McpError::ConnectionError(ref detail)) if detail == expected)
            );
            assert!(modern.modern_http.is_some());
        }

        let (sent, _) = tokio::join!(
            modern.send(request.clone()),
            answer_once(
                &server,
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".into(),
            ),
        );
        assert!(
            matches!(sent, Err(McpError::Forbidden(ref detail)) if detail == "MCP HTTP status 403")
        );

        let (sent, _) = tokio::join!(
            modern.send(request),
            answer_once(
                &server,
                json_reply(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#)
            ),
        );
        assert!(matches!(sent, Err(McpError::Protocol { code: -32700, .. })));
    })
    .await
    .expect("modern HTTP fixture timed out");
}

#[tokio::test]
async fn modern_http_applies_configured_headers_and_keeps_unique_named_tools() {
    use serde_json::json;

    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let mut transport = HttpSseTransport::new(&url, Some("fixture-bearer".into()))
        .with_headers([("x-fixture-context".into(), "local-fixture".into())])
        .with_modern_http(true)
        .unwrap();
    let list = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/list",
        "params": {"_meta": {"io.modelcontextprotocol/protocolVersion": "2026-07-28"}}
    });
    let valid = json!({"name": "valid", "inputSchema": {"type": "object"}});
    let duplicate = json!({"name": "duplicate", "inputSchema": {"type": "object"}});
    let unnamed = json!({"inputSchema": {"type": "object"}});
    let listed = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {"resultType": "complete", "tools": [&valid, &duplicate, &duplicate, &unnamed]}
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        transport.start().await.unwrap();
        let (sent, (headers, body)) = tokio::join!(
            transport.send(list.clone()),
            answer_once_with_body(&server, json_reply(&listed.to_string())),
        );
        sent.unwrap();
        assert!(headers.starts_with("post /mcp "));
        assert!(headers.contains("\r\nauthorization: bearer fixture-bearer\r\n"));
        assert!(headers.contains("\r\nx-fixture-context: local-fixture\r\n"));
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), list);
        assert_eq!(
            transport.receive().await.unwrap()["result"]["tools"],
            json!([valid])
        );

        let call = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "duplicate", "arguments": {}}
        });
        assert!(matches!(
            transport.send(call).await,
            Err(McpError::MethodNotFound(ref detail)) if detail == "Unknown modern MCP tool"
        ));
        transport.close().await.unwrap();
    })
    .await
    .expect("modern HTTP fixture timed out");
}

#[tokio::test]
async fn http_transports_redact_rejection_bodies_before_truncating() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let mut http = HttpTransport::new(&url, None);
    let mut sse = HttpSseTransport::new(&url, None);
    let request = serde_json::json!({"jsonrpc": "2.0", "id": 8, "method": "tools/call"});

    let bearer_body = "Unauthorized: Bearer secret-token-123\u{202E}";
    let bearer_reply = format!(
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\n\r\n{bearer_body}",
        bearer_body.len()
    );
    let long_token = "0123456789abcdef".repeat(20);
    let straddling_body = format!(
        r#"{{"error": "{}", "access_token": "{}"}}"#,
        "x".repeat(200),
        long_token
    );
    let straddling_reply = format!(
        "HTTP/1.1 429 Too Many Requests\r\nContent-Length: {}\r\n\r\n{straddling_body}",
        straddling_body.len()
    );

    tokio::time::timeout(Duration::from_secs(5), async {
        let (started, _) = tokio::join!(http.start(), answer_once(&server, json_reply("{}")));
        started.unwrap();

        let (err_401, _) = tokio::join!(
            http.send(request.clone()),
            answer_once(&server, bearer_reply),
        );
        match err_401 {
            Err(McpError::Auth(msg)) => {
                assert!(!msg.contains("secret-token-123"));
                assert!(!msg.contains('\u{202E}'));
                assert!(msg.contains("Bearer [REDACTED]"));
            }
            other => panic!("expected Auth error, got {other:?}"),
        }

        let (started_sse, _) = tokio::join!(sse.start(), answer_once(&server, json_reply("{}")));
        started_sse.unwrap();
        let serve_sse_429 = async {
            let _ = answer_once(&server, straddling_reply).await;
            // `post_with_legacy_fallback` probes legacy SSE on non-401/403 4xx before failing.
            let _ = answer_once(
                &server,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".into(),
            )
            .await;
        };
        let (err_429, _) = tokio::join!(sse.send(request), serve_sse_429);
        match err_429 {
            Err(McpError::ConnectionError(msg)) => {
                assert!(!msg.contains(&long_token[40..80]));
                assert!(msg.contains("012345...cdef"));
                let body_part = msg.split_once(": ").map(|(_, rest)| rest).unwrap_or("");
                assert!(body_part.chars().count() <= 300);
            }
            other => panic!("expected ConnectionError, got {other:?}"),
        }
    })
    .await
    .expect("rejection body redaction test timed out");
}

#[tokio::test]
async fn http_sse_captures_and_forwards_mcp_session_id() {
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", server.local_addr().unwrap());
    let mut sse = HttpSseTransport::new(&url, None);

    let first_body = r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#;
    let first_reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-42\r\nContent-Length: {}\r\n\r\n{first_body}",
        first_body.len()
    );
    let second_reply = json_reply(r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[]}}"#);

    tokio::time::timeout(Duration::from_secs(5), async {
        let (started, _) = tokio::join!(sse.start(), answer_once(&server, json_reply("{}")));
        started.unwrap();

        let (sent1, _) = tokio::join!(
            sse.send(serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"})),
            answer_once(&server, first_reply),
        );
        sent1.unwrap();
        assert_eq!(sse.session_id.as_deref(), Some("sess-42"));
        assert_eq!(sse.receive().await.unwrap()["id"], 1);

        let (sent2, second_head) = tokio::join!(
            sse.send(serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})),
            answer_once(&server, second_reply),
        );
        sent2.unwrap();
        assert!(
            second_head.contains("mcp-session-id: sess-42"),
            "{second_head}"
        );
        assert_eq!(sse.receive().await.unwrap()["id"], 2);
    })
    .await
    .expect("session id capture test timed out");
}
