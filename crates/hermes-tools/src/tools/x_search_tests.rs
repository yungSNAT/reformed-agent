use super::*;
use std::time::Duration;
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "local-xai-fixture-key";

fn credentials(server: &MockServer) -> XaiVideoCredentials {
    XaiVideoCredentials {
        api_key: KEY.into(),
        base_url: format!("{}/v1", server.uri()),
        source: "env".into(),
    }
}

fn settings(yaml: &str) -> XSearchSettings {
    let root: serde_yaml::Value = serde_yaml::from_str(yaml).unwrap();
    let mut settings = XSearchSettings::from_config_root(Some(&root));
    settings.timeout = Duration::from_millis(500);
    settings.backoff = Duration::from_millis(1);
    settings
}

fn handler(server: &MockServer, yaml: &str) -> XSearchHandler {
    XSearchHandler::new(Some(credentials(server)), settings(yaml))
}

fn days_from_today(days: i64) -> String {
    let today = jiff::Timestamp::now()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date();
    today
        .checked_add(jiff::Span::new().days(days))
        .unwrap()
        .to_string()
}

#[test]
fn x_search_settings_read_the_config_section() {
    let defaults = XSearchSettings::from_config_root(None);
    assert_eq!(defaults.model, "grok-4.5");
    assert_eq!(defaults.reasoning_effort, None);
    assert_eq!(defaults.timeout, Duration::from_secs(180));
    assert_eq!(defaults.retries, 2);
    assert_eq!(defaults.backoff, Duration::from_millis(1500));
    assert_eq!(
        XSearchSettings::from_config_root(Some(&serde_yaml::from_str("x_search: 3").unwrap())),
        defaults
    );

    let root = serde_yaml::from_str(
        "x_search: {model: ' grok-fixture ', reasoning_effort: ' HIGH ', timeout_seconds: '5', retries: -3}",
    )
    .unwrap();
    let configured = XSearchSettings::from_config_root(Some(&root));
    assert_eq!(configured.model, "grok-fixture");
    assert_eq!(configured.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(configured.timeout, Duration::from_secs(30));
    assert_eq!(configured.retries, 0);

    let root = serde_yaml::from_str(
        "x_search: {model: '  ', reasoning_effort: 7, timeout_seconds: 90.7, retries: 99}",
    )
    .unwrap();
    let odd = XSearchSettings::from_config_root(Some(&root));
    assert_eq!(odd.model, "grok-4.5");
    assert_eq!(odd.reasoning_effort.as_deref(), Some("7"));
    assert_eq!(odd.timeout, Duration::from_secs(90));
    assert_eq!(odd.retries, 5);

    let root = serde_yaml::from_str(
        "x_search: {reasoning_effort: '', timeout_seconds: soon, retries: [1]}",
    )
    .unwrap();
    let invalid = XSearchSettings::from_config_root(Some(&root));
    assert_eq!(invalid.reasoning_effort, None);
    assert_eq!(invalid.timeout, Duration::from_secs(180));
    assert_eq!(invalid.retries, 2);
}

#[test]
fn x_search_schema_matches_the_upstream_tool() {
    let schema = XSearchHandler::new(None, XSearchSettings::from_config_root(None)).schema();
    assert_eq!(schema.name, "x_search");
    assert!(schema.description.contains("Read-only discovery only"));
    let value = serde_json::to_value(&schema.parameters).unwrap();
    assert_eq!(value["required"], json!(["query"]));
    for key in [
        "query",
        "allowed_x_handles",
        "excluded_x_handles",
        "from_date",
        "to_date",
        "enable_image_understanding",
        "enable_video_understanding",
    ] {
        assert!(value["properties"].get(key).is_some(), "{key}");
    }
}

#[tokio::test]
async fn x_search_sends_filters_and_returns_inline_citations() {
    let server = MockServer::start().await;
    let yesterday = days_from_today(-1);
    let next_week = days_from_today(7);
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .and(header("authorization", format!("Bearer {KEY}").as_str()))
        .and(body_json(json!({
            "model": "grok-fixture",
            "input": [{"role": "user", "content": "rust release"}],
            "tools": [{
                "type": "x_search",
                "allowed_x_handles": ["rustlang", "fixture_2"],
                "from_date": yesterday,
                "to_date": next_week,
                "enable_image_understanding": true
            }],
            "store": false,
            "reasoning": {"effort": "xhigh"}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "output": [
                {"type": "x_search_call"},
                {"type": "message", "content": [
                    {"type": "output_text", "text": " Rust shipped. ", "annotations": [
                        {"type": "url_citation", "url": "https://x.com/rustlang/status/1",
                         "title": "Release", "start_index": 0, "end_index": 12},
                        {"type": "file_citation", "url": "ignored"}
                    ]},
                    {"type": "text", "text": "More."},
                    {"type": "refusal", "text": "ignored"}
                ]}
            ],
            "citations": ["https://x.com/rustlang/status/1"]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output = handler(
        &server,
        "x_search: {model: grok-fixture, reasoning_effort: xhigh}",
    )
    .execute(json!({
        "query": "  rust release ",
        "allowed_x_handles": ["@rustlang", " fixture_2 ", ""],
        "from_date": format!(" {yesterday} "),
        "to_date": next_week,
        "enable_image_understanding": true,
        "enable_video_understanding": "yes"
    }))
    .await
    .unwrap();
    let output: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(output["success"], true);
    assert_eq!(output["provider"], "xai");
    assert_eq!(output["credential_source"], "env");
    assert_eq!(output["tool"], "x_search");
    assert_eq!(output["model"], "grok-fixture");
    assert_eq!(output["query"], "rust release");
    assert_eq!(output["answer"], "Rust shipped.\n\nMore.");
    assert_eq!(
        output["citations"],
        json!(["https://x.com/rustlang/status/1"])
    );
    assert_eq!(
        output["inline_citations"],
        json!([{"url": "https://x.com/rustlang/status/1", "title": "Release",
                "start_index": 0, "end_index": 12}])
    );
    assert_eq!(output["degraded"], false);
    assert!(output["degraded_reason"].is_null());
    server.verify().await;
}

#[tokio::test]
async fn x_search_flags_degraded_answers_and_cleans_untrusted_text() {
    let server = MockServer::start().await;
    let long = "x".repeat(MAX_ANSWER_CHARS + 50);
    Mock::given(method("POST"))
        .and(path("/v1/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "output_text": format!("\u{1b}[31mred\u{7}\r\nline\ttab {long}"),
            "output": [{"type": "message", "content": [{"type": "output_text", "text": "", "annotations": [
                {"type": "url_citation", "url": "https://x.com/a\u{1b}]8;;", "title": "t\u{0}itle"}
            ]}]}],
            "citations": ["https://x.com/b\u{1b}", 7]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let output = handler(&server, "{}")
        .execute(json!({"query": "fixture", "excluded_x_handles": ["spam"]}))
        .await
        .unwrap();
    let output: Value = serde_json::from_str(&output).unwrap();
    let answer = output["answer"].as_str().unwrap();
    assert!(answer.starts_with("[31mred\nline\ttab xxx"), "{answer:.40}");
    assert!(answer.ends_with(TRUNCATED_MARKER));
    assert_eq!(
        answer.chars().count(),
        MAX_ANSWER_CHARS + TRUNCATED_MARKER.chars().count()
    );
    assert!(!answer
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t'));
    assert_eq!(output["citations"], json!(["https://x.com/b", 7]));
    assert_eq!(output["inline_citations"][0]["url"], "https://x.com/a]8;;");
    assert_eq!(output["inline_citations"][0]["title"], "title");
    assert_eq!(output["degraded"], false);

    let empty = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"output": []})))
        .mount(&empty)
        .await;
    let mut stored = credentials(&empty);
    stored.source = "/fixture/home/auth.json".into();
    let output = XSearchHandler::new(Some(stored), settings("{}"))
        .execute(
            json!({"query": "fixture", "excluded_x_handles": ["spam"], "to_date": "2020-01-01"}),
        )
        .await
        .unwrap();
    assert!(!output.contains("/fixture/home"), "{output}");
    let output: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(output["credential_source"], "auth-store");
    assert_eq!(output["answer"], "");
    assert_eq!(output["degraded"], true);
    assert_eq!(
        output["degraded_reason"],
        "no citations returned despite filters: excluded_x_handles, to_date"
    );
    let output = handler(&empty, "{}")
        .execute(json!({"query": "fixture", "from_date": "   ", "to_date": null}))
        .await
        .unwrap();
    let output: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(output["degraded"], false);
}

#[tokio::test]
async fn x_search_refuses_invalid_input_before_any_request() {
    let server = MockServer::start().await;
    let tomorrow = days_from_today(1);
    let eleven: Vec<String> = (0..11).map(|n| format!("user{n}")).collect();
    let cases = [
        (json!({}), "query is required"),
        (json!({"query": "  "}), "query is required"),
        (
            json!({"query": "q", "from_date": "2026-1-05"}),
            "from_date must be YYYY-MM-DD",
        ),
        (
            json!({"query": "q", "to_date": "2026-02-30"}),
            "to_date must be YYYY-MM-DD",
        ),
        (
            json!({"query": "q", "to_date": "+02026-02-03"}),
            "to_date must be YYYY-MM-DD",
        ),
        (
            json!({"query": "q", "from_date": 20260101}),
            "from_date must be YYYY-MM-DD",
        ),
        (
            json!({"query": "q", "from_date": "2026-01-05", "to_date": "2026-01-04"}),
            "from_date (2026-01-05) must be on or before to_date (2026-01-04)",
        ),
        (
            json!({"query": "q", "from_date": tomorrow}),
            "is in the future",
        ),
        (
            json!({"query": "q", "allowed_x_handles": eleven}),
            "at most 10 handles",
        ),
        (
            json!({"query": "q", "allowed_x_handles": ["bad handle"]}),
            "not a valid X handle",
        ),
        (
            json!({"query": "q", "excluded_x_handles": ["a-b"]}),
            "not a valid X handle",
        ),
        (
            json!({"query": "q", "excluded_x_handles": ["sixteen_chars_xx"]}),
            "not a valid X handle",
        ),
        (
            json!({"query": "q", "allowed_x_handles": "rustlang"}),
            "must be a list",
        ),
        (
            json!({"query": "q", "allowed_x_handles": [7]}),
            "must be a list",
        ),
        (
            json!({"query": "q", "allowed_x_handles": ["a"], "excluded_x_handles": ["b"]}),
            "cannot be used together",
        ),
    ];
    let search = handler(&server, "{}");
    for (args, expected) in cases {
        match search.execute(args.clone()).await {
            Err(ToolError::InvalidParams(message)) => {
                assert!(message.contains(expected), "{args}: {message}")
            }
            other => panic!("{args}: {other:?}"),
        }
    }
    let bad_effort = handler(&server, "x_search: {reasoning_effort: maximum}");
    match bad_effort.execute(json!({"query": "q"})).await {
        Err(ToolError::InvalidParams(message)) => assert!(
            message.contains("x_search.reasoning_effort must be one of: low, medium, high, xhigh"),
            "{message}"
        ),
        other => panic!("{other:?}"),
    }
    let unconfigured = XSearchHandler::new(None, settings("{}"));
    assert!(!unconfigured.is_configured());
    match unconfigured.execute(json!({"query": "q"})).await {
        Err(ToolError::ExecutionFailed(message)) => {
            assert!(
                message.contains("No xAI credentials available"),
                "{message}"
            )
        }
        other => panic!("{other:?}"),
    }
    assert!(server.received_requests().await.unwrap().is_empty());
}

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
