//! Transport behaviour: retries, failures, redirects and key handling.

use super::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn x_search_retries_server_errors_and_timeouts_within_the_bound() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).set_body_string("busy"))
        .up_to_n_times(2)
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"output_text": "ok"})))
        .expect(1)
        .mount(&server)
        .await;
    let output = handler(&server, "{}")
        .execute(json!({"query": "q"}))
        .await
        .unwrap();
    assert!(output.contains("\"answer\":\"ok\""), "{output}");
    server.verify().await;

    let failing = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_json(json!({"code": "overloaded", "error": "try later"})),
        )
        .expect(2)
        .mount(&failing)
        .await;
    let message = expect_failure(
        handler(&failing, "x_search: {retries: 1}"),
        json!({"query": "q"}),
    )
    .await;
    assert!(
        message.contains("500") && message.contains("overloaded: try later"),
        "{message}"
    );
    failing.verify().await;

    let refused = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({"error": "slow down"})))
        .expect(1)
        .mount(&refused)
        .await;
    let message = expect_failure(handler(&refused, "{}"), json!({"query": "q"})).await;
    assert!(message.contains("slow down"), "{message}");
    refused.verify().await;

    for (body, expected) in [
        (
            json!({"error": {"message": "nested"}}),
            r#"{"message":"nested"}"#,
        ),
        (json!({"code": "bad_request"}), r#"{"code":"bad_request"}"#),
        (
            json!({"code": "denied", "error": "denied by policy"}),
            "): denied by policy",
        ),
        (json!(["not", "an", "object"]), r#"["not","an","object"]"#),
    ] {
        let rejecting = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(400).set_body_json(body))
            .mount(&rejecting)
            .await;
        let message = expect_failure(handler(&rejecting, "{}"), json!({"query": "q"})).await;
        assert!(message.ends_with(expected), "{message}");
    }

    let slow = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"output_text": "late"}))
                .set_delay(Duration::from_secs(3)),
        )
        .expect(2)
        .mount(&slow)
        .await;
    let message = expect_failure(
        handler(&slow, "x_search: {retries: 1}"),
        json!({"query": "q"}),
    )
    .await;
    assert!(message.contains("timed out after"), "{message}");
    slow.verify().await;

    let capped = handler(&slow, "x_search: {retries: 1000}");
    assert_eq!(capped.settings.retries, MAX_X_SEARCH_RETRIES);

    // A port nothing listens on (dropped wiremock servers stay pooled and open).
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let gone = XSearchHandler::new(
        Some(XaiVideoCredentials {
            api_key: KEY.into(),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            source: "env".into(),
        }),
        settings("x_search: {retries: 1}"),
    );
    let message = expect_failure(gone, json!({"query": "q"})).await;
    assert!(message.contains("xAI x_search request failed"), "{message}");

    let garbled = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .expect(1)
        .mount(&garbled)
        .await;
    let message = expect_failure(handler(&garbled, "{}"), json!({"query": "q"})).await;
    assert!(message.contains("invalid JSON"), "{message}");
}

#[tokio::test]
async fn x_search_reports_a_response_body_cut_short() {
    // Headers promise more body than arrives; the connection then closes.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = vec![0; 65_536];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\npartial")
            .await
            .unwrap();
    });
    let search = XSearchHandler::new(
        Some(XaiVideoCredentials {
            api_key: KEY.into(),
            base_url: format!("http://127.0.0.1:{port}/v1"),
            source: "env".into(),
        }),
        settings("x_search: {retries: 0}"),
    );
    let message = expect_failure(search, json!({"query": "q"})).await;
    assert!(
        message.starts_with("Failed to read the xAI x_search response"),
        "{message}"
    );
    server.await.unwrap();
}

async fn expect_failure(search: XSearchHandler, args: Value) -> String {
    match search.execute(args).await {
        Err(ToolError::ExecutionFailed(message)) => message,
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn x_search_keeps_the_key_out_of_errors_and_stays_on_the_configured_host() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(401).set_body_string(format!(
            "bad token Bearer {KEY}\u{1b}[0m {}",
            "y".repeat(900)
        )))
        .expect(1)
        .mount(&server)
        .await;
    let message = expect_failure(handler(&server, "{}"), json!({"query": "q"})).await;
    assert!(!message.contains(KEY), "{message}");
    assert!(message.contains("[redacted]"), "{message}");
    assert!(!message.contains('\u{1b}'), "{message}");
    assert!(message.chars().count() < 700, "{}", message.len());

    let elsewhere = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"output_text": "leak"})))
        .expect(0)
        .mount(&elsewhere)
        .await;
    let redirecting = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(307).insert_header(
            "location",
            format!("{}/v1/responses", elsewhere.uri()).as_str(),
        ))
        .expect(1)
        .mount(&redirecting)
        .await;
    let message = expect_failure(handler(&redirecting, "{}"), json!({"query": "q"})).await;
    assert!(message.contains("307"), "{message}");
    elsewhere.verify().await;
    redirecting.verify().await;
}
