//! Telegram under the shared adapter conformance suite: a long-poll adapter
//! that splits long text, edits, deletes and reacts.

use serde_json::{json, Value};
use wiremock::{Request, ResponseTemplate};

use super::*;
use crate::conformance::{run, Capabilities, Inbound, Subject};
use crate::platforms::telegram::TelegramConfig;

struct Telegram;

fn update(message: Value) -> Option<GatewayIncomingMessage> {
    let update = serde_json::from_value(json!({"update_id": 1, "message": message})).ok()?;
    TelegramAdapter::parse_update(&update).map(telegram_gateway_message)
}

fn message(message_id: &str, user: &str) -> Value {
    json!({
        "message_id": message_id.parse::<i64>().unwrap_or_default(),
        "date": 0,
        "chat": {"id": 42, "type": "private"},
        "from": {"id": user.parse::<i64>().unwrap_or_default(), "is_bot": false, "first_name": "Fixture"},
    })
}

fn fixture_adapter() -> TelegramAdapter {
    let config: TelegramConfig = serde_json::from_value(json!({
        "token": Telegram::SECRET, "command_menu_enabled": false, "reactions": true
    }))
    .expect("fixture config");
    TelegramAdapter::new(config).expect("fixture adapter")
}

impl Subject for Telegram {
    const PLATFORM: &'static str = "telegram";
    const CHAT: &'static str = "42";
    const SECRET: &'static str = "conformance-telegram-token";

    fn capabilities() -> Capabilities {
        Capabilities {
            max_text_chars: Some(super::super::MAX_MESSAGE_LENGTH),
            native_image_url: true,
            edits: true,
            deletes: true,
            reactions: true,
            inbound: Some(Inbound {
                text: |user, message_id, text| {
                    let mut event = message(message_id, user);
                    event["text"] = json!(text);
                    update(event)
                },
                empty: || update(message("8", "23")),
            }),
        }
    }

    fn adapter(base_url: &str) -> Box<dyn PlatformAdapter> {
        let mut adapter = fixture_adapter();
        // As in production, the token is part of the request URL.
        adapter.api_base = format!("{base_url}/bot{}", Self::SECRET);
        adapter.client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("fixture HTTP client");
        Box::new(adapter)
    }

    fn ok_response(request: &Request) -> ResponseTemplate {
        let path = request.url.path();
        let path = &path[path.rfind('/').unwrap_or(0)..];
        let result = if ["/sendMessage", "/sendPhoto", "/editMessageText"].contains(&path) {
            json!({"message_id": 7, "date": 0, "chat": {"id": 42, "type": "private"}})
        } else {
            json!(true)
        };
        ResponseTemplate::new(200).set_body_json(json!({"ok": true, "result": result}))
    }

    fn error_response(status: u16) -> ResponseTemplate {
        ResponseTemplate::new(status).set_body_json(json!({
            "ok": false,
            "error_code": status,
            "description": "fixture error",
            "parameters": {"retry_after": 0}
        }))
    }

    fn delivered_text(request: &Request) -> Option<String> {
        let body: Value = request.body_json().ok()?;
        body.get("text")?.as_str().map(str::to_string)
    }

    fn delivered_chat(request: &Request) -> Option<String> {
        let body: Value = request.body_json().ok()?;
        body.get("chat_id")?.as_str().map(str::to_string)
    }
}

#[tokio::test]
async fn telegram_meets_the_adapter_conformance_contract() {
    run::<Telegram>(&[]).await;
}

async fn voice_gateway(response: ResponseTemplate) -> (Gateway, wiremock::MockServer) {
    use crate::gateway::GatewayConfig;
    use crate::session::SessionManager;
    use hermes_config::session::SessionConfig;
    use std::sync::Arc;
    use wiremock::{matchers::method, Mock, MockServer};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(move |request: &Request| {
            if request.url.path().ends_with("/sendPhoto") {
                voice_ok()
            } else {
                response.clone()
            }
        })
        .mount(&server)
        .await;
    let gateway = Gateway::with_defaults(
        Arc::new(SessionManager::new(SessionConfig::default())),
        GatewayConfig::default(),
    );
    gateway
        .register_adapter("telegram", Arc::from(Telegram::adapter(&server.uri())))
        .await;
    (gateway, server)
}

fn voice_ok() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "ok":true, "result":{"message_id":7,"date":0,"chat":{"id":42,"type":"private"}}
    }))
}

#[tokio::test]
async fn telegram_voice_marker_keeps_mixed_attachments_in_the_topic() {
    let (gateway, server) = voice_gateway(voice_ok()).await;
    let dir = tempfile::tempdir().unwrap();
    let mut marked = String::from("[[audio_as_voice]]");
    for file in [
        "voice note.MP3",
        "speech.m4a",
        "note.ogg",
        "photo.png",
        "clip.wav",
    ] {
        let path = dir.path().join(file);
        std::fs::write(&path, b"fixture").unwrap();
        marked.push_str(&format!("\nMEDIA: \"{}\"", path.display()));
    }
    gateway
        .send_message("telegram", "42:87", &marked, None)
        .await
        .unwrap();
    let music = dir.path().join("voice note.MP3");
    gateway
        .send_message(
            "telegram",
            "42:87",
            &format!("MEDIA:{}", music.display()),
            None,
        )
        .await
        .unwrap();
    let uploads = server.received_requests().await.unwrap();
    let expected = [
        ("sendVoice", "voice"),
        ("sendVoice", "voice"),
        ("sendVoice", "voice"),
        ("sendPhoto", "photo"),
        ("sendDocument", "document"),
        ("sendAudio", "audio"),
    ];
    assert_eq!(uploads.len(), expected.len());
    for (upload, (method, field)) in uploads.iter().zip(expected) {
        assert_eq!(upload.url.path().rsplit('/').next(), Some(method));
        let body = String::from_utf8_lossy(&upload.body);
        assert!(body.contains(&format!("name=\"{field}\"; filename=")));
        assert!(body.contains("name=\"chat_id\"\r\n\r\n42\r\n"));
        assert!(body.contains("name=\"message_thread_id\"\r\n\r\n87\r\n"));
    }
}

#[tokio::test]
async fn telegram_voice_marker_requires_one_unambiguous_topic() {
    let (gateway, server) = voice_gateway(voice_ok()).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("note.mp3");
    std::fs::write(&path, b"fixture").unwrap();
    let text = format!("[[audio_as_voice]]\nMEDIA:{}", path.display());
    for (chat, topic) in [
        ("42:87", Some("86")),
        ("42", Some("invalid")),
        ("42", Some("0")),
        ("42:-1", None),
        ("42:0", None),
        ("42:bad", None),
        ("42:88:87", None),
    ] {
        assert!(gateway
            .send_message_threaded("telegram", chat, &text, None, topic)
            .await
            .is_err());
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    for (chat, topic) in [("42", None), ("42", Some("87")), ("42:87", Some("87"))] {
        gateway
            .send_message_threaded("telegram", chat, &text, None, topic)
            .await
            .unwrap();
    }
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 3);
    for (i, request) in requests.iter().enumerate() {
        let body = String::from_utf8_lossy(&request.body);
        assert!(body.contains("name=\"chat_id\"\r\n\r\n42\r\n"));
        if i == 0 {
            assert!(!body.contains("message_thread_id"));
        } else {
            assert!(body.contains("name=\"message_thread_id\"\r\n\r\n87\r\n"));
        }
    }
    gateway
        .send_message("telegram", "42", "[[audio_as_voice]]", None)
        .await
        .unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    gateway
        .send_message(
            "telegram",
            "42",
            "[[audio_as_voice]]\nMEDIA:missing.mp3",
            None,
        )
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 4);
    assert!(requests[3].url.path().ends_with("/sendMessage"));
    let body = String::from_utf8_lossy(&requests[3].body);
    assert!(body.contains("media attachment blocked"));
    assert!(!body.contains("missing.mp3"));
}

#[tokio::test]
async fn telegram_voice_rejection_allows_a_photo_but_a_rate_limit_stops_sends() {
    let dir = tempfile::tempdir().unwrap();
    let note = dir.path().join("note.mp3");
    let photo = dir.path().join("photo.png");
    std::fs::write(&note, b"note").unwrap();
    std::fs::write(&photo, b"photo").unwrap();
    let text = format!(
        "[[audio_as_voice]]\nMEDIA:{}\nMEDIA:{}",
        note.display(),
        photo.display()
    );
    let rejected = ResponseTemplate::new(400).set_body_json(json!({
        "ok":false, "error_code":400, "description":"invalid audio"
    }));
    for (response, limited) in [(rejected, false), (Telegram::error_response(429), true)] {
        let (gateway, server) = voice_gateway(response).await;
        let error = gateway
            .send_message("telegram", "42:87", &text, None)
            .await
            .unwrap_err();
        assert_eq!(
            matches!(error, crate::GatewayError::RateLimited { .. }),
            limited
        );
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), if limited { 1 } else { 2 });
        assert!(requests[0].url.path().ends_with("/sendVoice"));
        if !limited {
            assert!(requests[1].url.path().ends_with("/sendPhoto"));
        }
    }
}

#[tokio::test]
async fn telegram_voice_failure_never_retries_in_the_parent_or_posts_a_path() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["private-note.m4a", "private-note.wav"] {
        let file = dir.path().join(name);
        std::fs::write(&file, b"fixture").unwrap();
        let text = format!("[[audio_as_voice]]\nMEDIA:{}", file.display());
        for message in [
            "message thread not found",
            "message to be replied not found",
            "unreadable",
            "rate limited",
        ] {
            let response = match message {
                "unreadable" => ResponseTemplate::new(502).set_body_string("private-note"),
                "rate limited" => Telegram::error_response(429),
                _ => ResponseTemplate::new(400).set_body_json(json!({
                    "ok":false,"error_code":400,"description":format!("{message}: private-note")
                })),
            };
            let (gateway, server) = voice_gateway(response).await;
            let error = gateway
                .send_message("telegram", "42:87", &text, None)
                .await
                .unwrap_err();
            assert_eq!(
                matches!(error, crate::GatewayError::RateLimited { .. }),
                message == "rate limited"
            );
            assert!(!error.to_string().contains("private-note"));
            assert!(!error.to_string().contains(Telegram::SECRET));
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1);
            assert!(String::from_utf8_lossy(&requests[0].body)
                .contains("name=\"message_thread_id\"\r\n\r\n87\r\n"));
        }
    }
}

/// The trait cannot observe it, so check here that `stop` wakes the polling
/// loop, which waits on this signal.
#[tokio::test]
async fn telegram_stop_signals_the_polling_loop() {
    let adapter = fixture_adapter();
    adapter.stop().await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        adapter.stop_signal.notified(),
    )
    .await
    .expect("stop wakes the polling loop");
}
