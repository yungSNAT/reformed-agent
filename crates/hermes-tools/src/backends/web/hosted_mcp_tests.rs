// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use wiremock::matchers::{body_json, header, headers, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn rpc(result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "result": result})
}

fn text(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

/// What a call gives when the server sends `reply`.
async fn answer(reply: ResponseTemplate) -> Result<String, String> {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(reply)
        .mount(&server)
        .await;
    HostedMcp::new("Exa", &server.uri())
        .unwrap()
        .call("search", json!({"query": "private query"}))
        .await
        .map_err(|err| err.to_string())
}

#[tokio::test]
async fn a_call_is_one_named_post_without_a_handshake_or_a_key() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(headers(
            "Accept",
            vec!["application/json", "text/event-stream"],
        ))
        .and(header("User-Agent", USER_AGENT))
        .and(body_json(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "search", "arguments": {"query": "rust"}},
        })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(rpc(json!({"content": [
                {"type": "text", "text": "one"},
                {"type": "image", "data": "x"},
                {"type": "text", "text": "two"},
            ]}))),
        )
        .expect(1)
        .mount(&server)
        .await;
    let mcp = HostedMcp::new("Exa", &server.uri()).unwrap();
    assert_eq!(
        mcp.call("search", json!({"query": "rust"})).await.unwrap(),
        "one\ntwo"
    );
    let sent = server.received_requests().await.unwrap();
    assert!(!sent[0].headers.contains_key("authorization"));
    assert!(!sent[0].headers.contains_key("x-api-key"));
}

#[test]
fn the_reply_is_found_in_a_plain_body_or_a_stream() {
    let reply = rpc(text("one\u{2028}two"));
    let note = r#"{"jsonrpc":"2.0","method":"notifications/message"}"#;
    let (first, second) = (r#"{"jsonrpc":"2.0","id":1,"#, r#""result":{"content":[]}}"#);
    for (body, expected) in [
        (serde_json::to_string_pretty(&reply).unwrap(), &reply),
        (format!("event: message\ndata: {reply}\n\n"), &reply),
        (
            format!(": ping\r\n\r\ndata: {note}\r\n\r\ndata: {reply}\r\n\r\n"),
            &reply,
        ),
        (
            format!("data:{first}\rdata:{second}\r\r"),
            &rpc(json!({"content": []})),
        ),
    ] {
        assert_eq!(rpc_reply(&body).as_ref(), Some(expected), "{body}");
    }
    for body in ["", "<html>", "[1, 2]", "event: ping\n\n", note] {
        assert_eq!(rpc_reply(body), None, "{body}");
    }
}

#[tokio::test]
async fn a_failure_is_named_without_the_providers_words() {
    let failed = |message: &str| json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": message}});
    let limit = "You've hit Exa's free MCP Rate Limit for 'private query'. Sign up.";
    let ok = |body: Value| ResponseTemplate::new(200).set_body_json(body);
    for (reply, problem) in [
        (ok(failed(limit)), "reached its free rate limit"),
        (ok(failed("bad 'private query'")), "returned an error"),
        (
            ok(json!({"id": 1, "error": {"code": -32603}})),
            "returned an error",
        ),
        (
            ok(rpc(
                json!({"isError": true, "content": text(limit)["content"]}),
            )),
            "reached its free rate limit",
        ),
        (
            ok(rpc(
                json!({"isError": true, "content": text("bad 'private query'")["content"]}),
            )),
            "returned an error",
        ),
        (
            ok(rpc(
                json!({"_meta": {"ai.exa/rateLimited": true}, "content": []}),
            )),
            "reached its free rate limit",
        ),
        (
            ResponseTemplate::new(200).set_body_string("<html>private query"),
            "returned an unreadable answer",
        ),
        (
            ResponseTemplate::new(429).set_body_string("private query"),
            "API returned HTTP 429 Too Many Requests",
        ),
        (
            ResponseTemplate::new(302).insert_header("location", "https://example.com/"),
            "API returned HTTP 302 Found",
        ),
    ] {
        assert_eq!(
            answer(reply).await,
            Err(format!("Tool execution failed: Exa search {problem}"))
        );
    }
}

#[tokio::test]
async fn a_page_about_rate_limits_is_an_answer() {
    let page = "Title: What is a rate limit?";
    let mut body = rpc(text(page));
    let reply = ResponseTemplate::new(200).set_body_json(&body);
    assert_eq!(answer(reply).await, Ok(page.to_string()));
    body["error"] = Value::Null;
    let reply = ResponseTemplate::new(200).set_body_json(&body);
    assert_eq!(answer(reply).await, Ok(page.to_string()));
}

#[tokio::test]
async fn an_unreachable_or_oversized_server_is_an_error() {
    let refused = HostedMcp::new("Exa", "http://127.0.0.1:0")
        .unwrap()
        .call("search", json!({}))
        .await
        .unwrap_err()
        .to_string();
    assert!(refused.contains("Exa search request failed"), "{refused}");

    let huge = ResponseTemplate::new(200).set_body_string("x".repeat(MAX_RESPONSE_BYTES + 1));
    let huge = answer(huge).await.unwrap_err();
    assert!(huge.contains("Exa search response exceeded"), "{huge}");
    let largest = ResponseTemplate::new(200).set_body_string("x".repeat(MAX_RESPONSE_BYTES));
    let largest = answer(largest).await.unwrap_err();
    assert!(largest.ends_with("unreadable answer"), "{largest}");

    assert!(setup_error("Exa", "tls")
        .to_string()
        .ends_with("Exa client setup failed: tls"));
}
