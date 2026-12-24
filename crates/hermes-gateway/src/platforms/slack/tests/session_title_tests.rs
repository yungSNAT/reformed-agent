use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::adapter::AdapterProxyConfig;
use crate::platforms::slack::SlackConfig;

fn test_adapter(api_base: String) -> SlackAdapter {
    let mut adapter = SlackAdapter::new(SlackConfig {
        token: "xoxb-test".into(),
        app_token: None,
        socket_mode: false,
        reactions: true,
        require_mention: false,
        bot_user_id: None,
        mention_patterns: Vec::new(),
        proxy: AdapterProxyConfig::default(),
    })
    .expect("slack test adapter");
    adapter.api_base = api_base;
    adapter.client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("no-proxy client");
    adapter
}

fn closed_local_base() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}")
}

#[test]
fn valid_titles_trim_and_respect_200_char_unicode_boundary() {
    let parsed = SlackSessionTitle::parse("  Deploy review #42  ").expect("valid title");
    assert_eq!(parsed.as_str(), "Deploy review #42");
    assert_eq!(parsed.as_ref(), "Deploy review #42");
    assert_eq!(parsed.to_string(), "Deploy review #42");
    assert_eq!(parsed.into_string(), "Deploy review #42");

    let exact_200 = "é".repeat(MAX_AGENT_SESSION_TITLE_CHARS);
    assert_eq!(
        validate_agent_session_title(&format!("  {exact_200}  ")),
        Ok(exact_200)
    );

    let over_200 = "é".repeat(MAX_AGENT_SESSION_TITLE_CHARS + 1);
    let err = validate_agent_session_title(&over_200).expect_err("201 chars must fail");
    assert_eq!(
        err,
        SlackSessionTitleError::TooLong {
            max_chars: MAX_AGENT_SESSION_TITLE_CHARS,
            actual_chars: MAX_AGENT_SESSION_TITLE_CHARS + 1,
        }
    );
    assert!(err.to_string().contains("201"));
    assert!(err.to_string().contains("200"));
}

#[test]
fn rejects_empty_and_ascii_or_c1_control_characters() {
    for empty in ["", "   ", "\u{00a0}  "] {
        let err = validate_agent_session_title(empty).expect_err("empty must fail");
        assert_eq!(err, SlackSessionTitleError::Empty);
        assert!(err.to_string().contains("must not be empty"));
    }

    for ctrl in [
        "line1\nline2",
        "\nleading",
        "trailing\r",
        "crlf\r\nnext",
        "nul\0byte",
        "tab\tchar",
        "esc\x1b[31m",
        "del\x7fchar",
        "nel\u{0085}break",
        "\u{00ad}",
        "\u{180e}",
        "a\u{206a}b",
        "a\u{1d173}b",
        "\u{200b}hidden",
        "a\u{200c}b",
        "a\u{200d}b",
        "a\u{2060}b",
        "a\u{2065}b",
        "a\u{feff}b",
        "a\u{e0000}b",
        "a\u{e007f}b",
    ] {
        let err = validate_agent_session_title(ctrl).expect_err("control char must fail");
        assert_eq!(err, SlackSessionTitleError::ControlCharacter);
        assert!(err.to_string().contains("control characters"));
    }
}

#[test]
fn rejects_unicode_line_separators_and_bidi_controls() {
    for sep in [
        "a\u{2028}b",
        "\u{2028}leading",
        "a\u{2029}b",
        "trailing\u{2029}",
    ] {
        let err = validate_agent_session_title(sep).expect_err("line separator must fail");
        assert_eq!(err, SlackSessionTitleError::LineSeparator);
        assert!(err.to_string().contains("line separators"));
    }

    for bidi in [
        "a\u{061c}b",
        "a\u{200e}b",
        "a\u{200f}b",
        "a\u{202a}b",
        "a\u{202b}b",
        "a\u{202c}b",
        "a\u{202d}b",
        "a\u{202e}b",
        "a\u{2066}b",
        "a\u{2067}b",
        "a\u{2068}b",
        "a\u{2069}b",
    ] {
        let err = validate_agent_session_title(bidi).expect_err("bidi override must fail");
        assert_eq!(err, SlackSessionTitleError::BidiControl);
        assert!(err.to_string().contains("bidirectional"));
    }
}

#[test]
fn fallback_and_serde_validation_never_emit_unsafe_titles() {
    for candidate in ["\u{00ad}", "\u{180e}", "hidden\u{fff9}text"] {
        assert_eq!(
            resolve_agent_session_title(Some(candidate), Some("Safe")),
            "Safe"
        );
    }
    assert_eq!(
        resolve_agent_session_title(Some("  Incident triage  "), Some("Fallback")),
        "Incident triage"
    );
    assert_eq!(
        resolve_agent_session_title(Some("bad\ntitle"), Some("  Safe fallback  ")),
        "Safe fallback"
    );
    assert_eq!(
        resolve_agent_session_title(Some("bad\u{202e}title"), Some("also\u{2028}bad")),
        DEFAULT_AGENT_SESSION_TITLE
    );
    assert_eq!(
        resolve_agent_session_title(None, None),
        DEFAULT_AGENT_SESSION_TITLE
    );

    let ok: SlackSessionTitle =
        serde_json::from_str(r#""  Sprint planning  ""#).expect("valid serde title");
    assert_eq!(ok.as_str(), "Sprint planning");
    assert_eq!(
        serde_json::to_string(&ok).expect("serialize title"),
        r#""Sprint planning""#
    );
    assert!(serde_json::from_str::<SlackSessionTitle>(r#""bad\u2028title""#).is_err());
    assert!(serde_json::from_str::<SlackSessionTitle>(r#""bad\ntitle""#).is_err());
}

async fn mount_json_post(
    server: &MockServer,
    route: &str,
    expected: serde_json::Value,
    reply: serde_json::Value,
) {
    Mock::given(method("POST"))
        .and(path(route))
        .and(header("authorization", "Bearer xoxb-test"))
        .and(body_json(expected))
        .respond_with(ResponseTemplate::new(200).set_body_json(reply))
        .expect(1)
        .mount(server)
        .await;
}

#[tokio::test]
async fn set_agent_session_status_sends_validated_title_and_omits_when_none() {
    let server = MockServer::start().await;
    mount_json_post(
        &server,
        "/agents.sessions.setStatus",
        serde_json::json!({
            "channel_id": "C1",
            "thread_ts": "1700.001",
            "status": "processing",
            "title": "Release checklist"
        }),
        serde_json::json!({ "ok": true, "agent_status": "processing" }),
    )
    .await;
    mount_json_post(
        &server,
        "/agents.sessions.setStatus",
        serde_json::json!({ "channel_id": "C1", "thread_ts": "1700.001", "status": "active" }),
        serde_json::json!({ "ok": true }),
    )
    .await;

    let adapter = test_adapter(server.uri());
    adapter
        .set_agent_session_status(
            "C1",
            "1700.001",
            "processing",
            Some("  Release checklist  "),
        )
        .await
        .expect("set status with valid title");
    adapter
        .set_agent_session_status("C1", "1700.001", "active", None)
        .await
        .expect("set status without title");
    for (ch, ts, st, title) in [
        ("C1", "1700.001", "processing", Some("bad\u{2028}title")),
        ("  ", "1700.001", "active", None),
        ("C1", "  ", "active", None),
        ("C1", "1700.001", "  ", None),
    ] {
        assert!(adapter
            .set_agent_session_status(ch, ts, st, title)
            .await
            .is_err());
    }
}

#[tokio::test]
async fn set_assistant_thread_title_validates_before_posting() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/assistant.threads.setTitle"))
        .and(body_json(serde_json::json!({
            "channel_id": "C1",
            "thread_ts": "1700.001",
            "title": "Build triage"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true
        })))
        .expect(1)
        .mount(&server)
        .await;

    let adapter = test_adapter(server.uri());
    adapter
        .set_assistant_thread_title("C1", "1700.001", "  Build triage ")
        .await
        .expect("set assistant thread title");
    assert!(adapter
        .set_assistant_thread_title("C1", "1700.001", "bad\u{202e}title")
        .await
        .is_err());
    assert!(adapter
        .set_assistant_thread_title("  ", "1700.001", "Good title")
        .await
        .is_err());
    assert!(adapter
        .set_assistant_thread_title("C1", "  ", "Good title")
        .await
        .is_err());
}

#[tokio::test]
async fn slack_responses_require_http_success_and_a_bounded_body() {
    let server = MockServer::start().await;
    let adapter = test_adapter(server.uri());
    let ok = r#"{"ok":true}"#;
    let limit = 1_048_576;
    for (code, size, error) in [
        (503, ok.len(), Some("HTTP 503")),
        (200, limit, None),
        (200, limit + 1, Some("response exceeds")),
    ] {
        let mut body = ok.as_bytes().to_vec();
        body.resize(size, b' ');
        Mock::given(method("POST"))
            .and(path("/assistant.threads.setTitle"))
            .respond_with(ResponseTemplate::new(code).set_body_bytes(body))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        let result = adapter
            .set_assistant_thread_title("C1", "1.1", "Title")
            .await;
        if let Some(reason) = error {
            assert!(result.unwrap_err().to_string().contains(reason));
        } else {
            result.unwrap();
        }
    }
}

#[tokio::test]
async fn truncated_slack_response_fails_even_after_valid_json() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        let _ = stream.read(&mut request).await.unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{\"ok\":true}")
            .await
            .unwrap();
        stream.shutdown().await.unwrap();
    });
    let adapter = test_adapter(format!("http://{addr}"));
    let response = adapter.client.get(&adapter.api_base).send().await.unwrap();
    let error = parse_slack_api_json("test", response).await.unwrap_err();
    assert!(error.to_string().contains("response read failed"));
    assert!(!error.to_string().contains(&addr.to_string()));
    server.await.unwrap();
}

#[tokio::test]
async fn session_status_reports_status_mismatch_api_parse_and_transport_errors() {
    let server = MockServer::start().await;
    mount_json_post(
        &server,
        "/agents.sessions.setStatus",
        serde_json::json!({ "channel_id": "C1", "thread_ts": "1.1", "status": "processing" }),
        serde_json::json!({ "ok": true, "agent_status": "idle" }),
    )
    .await;
    mount_json_post(
        &server,
        "/assistant.threads.setTitle",
        serde_json::json!({ "channel_id": "C2", "thread_ts": "1.1", "title": "Err case" }),
        serde_json::json!({ "ok": false, "error": "missing_scope" }),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/assistant.threads.setTitle"))
        .and(body_json(serde_json::json!({
            "channel_id": "C3", "thread_ts": "1.1", "title": "Bad json"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_string("not-json"))
        .mount(&server)
        .await;

    let adapter = test_adapter(server.uri());
    let mismatch = adapter
        .set_agent_session_status("C1", "1.1", "processing", None)
        .await
        .expect_err("mismatched status");
    assert!(mismatch.to_string().contains("mismatched status: idle"));
    let api_err = adapter
        .set_assistant_thread_title("C2", "1.1", "Err case")
        .await
        .expect_err("ok false");
    assert!(api_err.to_string().contains("missing_scope"));
    let parse_err = adapter
        .set_assistant_thread_title("C3", "1.1", "Bad json")
        .await
        .expect_err("invalid json");
    assert!(parse_err.to_string().contains("Failed to parse"));
    assert!(test_adapter(closed_local_base())
        .set_assistant_thread_title("C1", "1.1", "Offline")
        .await
        .is_err());
}

#[tokio::test]
async fn session_status_rejects_non_string_reported_agent_status() {
    let server = MockServer::start().await;
    mount_json_post(
        &server,
        "/agents.sessions.setStatus",
        serde_json::json!({ "channel_id": "C4", "thread_ts": "1.1", "status": "processing" }),
        serde_json::json!({ "ok": true, "agent_status": 123 }),
    )
    .await;
    let err = test_adapter(server.uri())
        .set_agent_session_status("C4", "1.1", "processing", None)
        .await
        .expect_err("non-string agent_status");
    assert!(err.to_string().contains("invalid agent_status"));
}
