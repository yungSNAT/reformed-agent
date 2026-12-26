use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_config::session::SessionConfig;
use serde_json::{json, Value};
use wiremock::matchers::{body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::dm::DmManager;
use crate::gateway::{GatewayConfig, GroupAccessMode, PlatformAccessPolicy};
use crate::platforms::telegram::{TelegramConfig, TelegramTextBatcher};
use crate::SessionManager;

const TOKEN: &str = "123:attachment-fixture";
const USER: i64 = 42;
const GROUP: i64 = -10042;

/// A bot, its gateway and a Telegram server. The agent records each prompt it gets.
struct Fixture {
    server: MockServer,
    home: tempfile::TempDir,
    adapter: TelegramAdapter,
    gateway: Gateway,
    prompts: Arc<Mutex<Vec<String>>>,
}

impl Fixture {
    async fn new(settings: Value) -> Self {
        let server = MockServer::start().await;
        let home = tempfile::tempdir().expect("fixture home");
        let mut config = json!({"token": TOKEN, "bot_username": "fixture_bot"});
        let object = config.as_object_mut().expect("config object");
        object.extend(settings.as_object().expect("settings").clone());
        let config: TelegramConfig = serde_json::from_value(config).expect("fixture bot config");
        let mut adapter = TelegramAdapter::new(config).expect("fixture bot");
        adapter.api_base = format!("{}/bot{TOKEN}", server.uri());
        adapter.media_cache_dir = home.path().join("cache");
        adapter.client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("fixture HTTP client");

        let mut dm = DmManager::with_ignore_behavior();
        dm.authorize_user_for_platform("telegram", USER.to_string());
        let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
        let gateway = Gateway::new(sessions, dm, GatewayConfig::default());
        let prompts = Arc::new(Mutex::new(Vec::new()));
        let seen = prompts.clone();
        gateway
            .set_message_handler(Arc::new(move |messages| {
                let prompt = messages.last().and_then(|message| message.content.clone());
                seen.lock().expect("prompts").extend(prompt);
                Box::pin(async { Ok(String::new()) })
            }))
            .await;
        Self {
            server,
            home,
            adapter,
            gateway,
            prompts,
        }
    }

    async fn serve_file(&self, file_id: &str, file_path: &str, download: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path(format!("/bot{TOKEN}/getFile")))
            .and(body_json(json!({"file_id": file_id})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true, "result": {"file_id": file_id, "file_path": file_path}
            })))
            .mount(&self.server)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/file/bot{TOKEN}/{file_path}")))
            .respond_with(download)
            .mount(&self.server)
            .await;
    }

    /// Handles the message as the poll loop does and returns what the agent was given.
    async fn receive(&self, message: Value) -> Vec<String> {
        let update = serde_json::from_value(json!({"update_id": 1, "message": message}))
            .expect("fixture update");
        let mut batcher = TelegramTextBatcher::new(Duration::ZERO);
        self.adapter
            .handle_polled_update(&self.gateway, update, Duration::ZERO, &mut batcher)
            .await;
        std::mem::take(&mut *self.prompts.lock().expect("prompts"))
    }

    async fn requests(&self) -> usize {
        self.server
            .received_requests()
            .await
            .expect("recorded requests")
            .len()
    }
}

/// A message to the bot with `fields` added or replaced.
fn message(id: i64, fields: Value) -> Value {
    let mut message = json!({
        "message_id": id,
        "chat": {"id": USER, "type": "private"},
        "from": {"id": USER, "is_bot": false}
    });
    let object = message.as_object_mut().expect("message object");
    object.extend(fields.as_object().expect("fields").clone());
    message
}

fn photo(file_id: &str) -> Value {
    let size = |id: &str, side| json!({"file_id": id, "file_unique_id": id, "width": side, "height": side});
    json!([size("thumbnail", 90), size(file_id, 1280)])
}

/// The path in the prompt's note about a stored file.
fn stored_path(prompt: &str) -> PathBuf {
    let (_, rest) = prompt.rsplit_once(" cached at ").expect("a stored file");
    let (path, _) = rest.rsplit_once(" (").expect("a media type");
    path.into()
}

struct StoredCase {
    id: i64,
    fields: Value,
    file_path: &'static str,
    bytes: &'static [u8],
    before: &'static str,
    folder: &'static str,
    name: &'static str,
    after: &'static str,
}

async fn assert_stored_case(bot: &Fixture, case: StoredCase) {
    let download = ResponseTemplate::new(200).set_body_bytes(case.bytes);
    bot.serve_file(&format!("f{}", case.id), case.file_path, download)
        .await;
    let prompts = bot.receive(message(case.id, case.fields)).await;
    let [prompt] = prompts.as_slice() else {
        panic!("one prompt expected: {prompts:?}");
    };
    assert!(prompt.starts_with(case.before), "{prompt}");
    assert!(prompt.ends_with(case.after), "{prompt}");
    let stored = stored_path(prompt);
    assert_eq!(
        stored.parent(),
        Some(bot.home.path().join("cache").join(case.folder).as_path())
    );
    let file_name = stored.file_name().and_then(|name| name.to_str());
    assert!(
        file_name.is_some_and(|stored| stored.ends_with(case.name)),
        "{prompt}"
    );
    assert_eq!(std::fs::read(&stored).expect("stored file"), case.bytes);
}

#[tokio::test]
async fn the_agent_gets_the_path_of_each_kind_of_file() {
    let bot = Fixture::new(json!({})).await;
    let cases = [
        StoredCase {
            id: 1,
            fields: json!({"photo": photo("f1"), "caption": "What is this?"}),
            file_path: "photos/file_1.jpg",
            bytes: b"\xff\xd8\xff photo",
            before: "What is this?\n\n[Attached photo: file_1.jpg cached at ",
            folder: "images",
            name: "-file_1.jpg",
            after: " (image/jpeg)]",
        },
        StoredCase {
            id: 2,
            fields: json!({"voice": {"file_id": "f2", "file_unique_id": "u", "duration": 3}}),
            file_path: "voice/file_2.oga",
            bytes: b"voice",
            before: "[Attached voice message: file_2.oga cached at ",
            folder: "audio",
            name: "-file_2.oga",
            after: " (audio/ogg)]",
        },
        StoredCase {
            id: 3,
            fields: json!({"video": {"file_id": "f3", "file_name": "clip", "mime_type": "video/mp4", "file_size": 5}}),
            file_path: "videos/file_3.mp4",
            bytes: b"video",
            before: "[Attached video: clip cached at ",
            folder: "videos",
            name: "-clip",
            after: " (video/mp4)]",
        },
    ];
    for case in cases {
        assert_stored_case(&bot, case).await;
    }
}

#[tokio::test]
async fn the_agent_gets_the_path_of_sent_documents() {
    let bot = Fixture::new(json!({})).await;
    let cases = [
        StoredCase {
            id: 4,
            // Exactly the largest size the Bot API hands out.
            fields: json!({"document": {"file_id": "f4", "file_name": "report.pdf", "file_size": 20 * 1024 * 1024}}),
            file_path: "documents/file_4.pdf",
            bytes: b"%PDF-1.4",
            before: "[Attached document: report.pdf cached at ",
            folder: "documents",
            name: "-report.pdf",
            after: " (application/pdf)]",
        },
        StoredCase {
            id: 5,
            fields: json!({"document": {"file_id": "f5", "file_name": "../a:b\n.rs", "mime_type": "text/x-rust"}}),
            file_path: "documents/file_5.rs",
            bytes: b"fn main() {}",
            before: "[Attached document: a_b_.rs cached at ",
            folder: "documents",
            name: "-a_b_.rs",
            after: " (application/octet-stream)]",
        },
    ];
    for case in cases {
        assert_stored_case(&bot, case).await;
    }
}

async fn assert_sender_admission(
    settings: Value,
    policy: Option<&PlatformAccessPolicy>,
    chat: &Value,
    from: &Value,
    admitted: bool,
) {
    let bot = Fixture::new(settings.clone()).await;
    let policies: HashMap<_, _> = policy
        .map(|policy| ("telegram".to_string(), policy.clone()))
        .into_iter()
        .collect();
    bot.gateway.set_platform_access_policies(policies).await;
    let download = ResponseTemplate::new(200).set_body_bytes(b"\xff\xd8\xff".as_slice());
    bot.serve_file("f1", "photos/file_1.jpg", download).await;
    let prompts = bot
        .receive(message(
            1,
            json!({"photo": photo("f1"), "chat": chat, "from": from}),
        ))
        .await;
    let case = format!("{settings} {policy:?} {chat} {from}");
    assert_eq!(prompts.len(), usize::from(admitted), "{case}");
    assert_eq!(bot.requests().await, 2 * usize::from(admitted), "{case}");
    assert_eq!(bot.home.path().join("cache").exists(), admitted, "{case}");
}

#[tokio::test]
async fn a_file_is_not_fetched_for_a_sender_who_may_not_use_the_bot() {
    let stranger = json!({"id": 7, "is_bot": false});
    let group = json!({"id": GROUP, "type": "supergroup"});
    let private = json!({"id": 7, "type": "private"});
    let members_only = PlatformAccessPolicy {
        allowed_users: [USER.to_string()].into(),
        group_mode: GroupAccessMode::Allowlist,
        ..PlatformAccessPolicy::default()
    };
    let no_groups = PlatformAccessPolicy {
        group_mode: GroupAccessMode::Disabled,
        ..PlatformAccessPolicy::default()
    };
    let user = json!({"id": USER, "is_bot": false});
    for (settings, policy, chat, from, admitted) in [
        // The gateway pairs or ignores strangers, not the adapter.
        (json!({}), None, &private, &stranger, false),
        (json!({}), Some(&members_only), &group, &stranger, false),
        (json!({}), Some(&members_only), &group, &user, true),
        (json!({}), Some(&no_groups), &group, &user, false),
        (
            json!({"allowed_users": ["42"]}),
            None,
            &group,
            &stranger,
            false,
        ),
        (json!({"require_mention": true}), None, &group, &user, false),
    ] {
        assert_sender_admission(settings, policy, chat, from, admitted).await;
    }
}

#[tokio::test]
async fn a_command_or_a_reply_does_not_fetch_a_file() {
    let bot = Fixture::new(json!({})).await;
    let command = json!({"photo": photo("f1"), "caption": "/version"});
    assert!(bot.receive(message(1, command)).await.is_empty());

    let mut replied = message(2, json!({"photo": photo("f1")}));
    replied["from"] = json!({"id": 7, "is_bot": false});
    let reply = json!({"text": "What is this?", "reply_to_message": replied});
    let prompts = bot.receive(message(3, reply)).await;
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].starts_with("What is this?"), "{prompts:?}");
    assert!(!prompts[0].contains("Attached"), "{prompts:?}");
    assert_eq!(bot.requests().await, 0);
}

#[tokio::test]
async fn the_agent_is_told_when_a_file_cannot_be_fetched() {
    let bot = Fixture::new(json!({})).await;
    let limit = 20 * 1024 * 1024;
    let too_long = vec![0; limit + 1];
    for (id, download) in [
        (1, ResponseTemplate::new(404)),
        (2, ResponseTemplate::new(200).set_body_bytes(too_long)),
    ] {
        bot.serve_file(&format!("f{id}"), &format!("photos/{id}.jpg"), download)
            .await;
    }
    // Telegram gives no path for the third.
    for id in 1..=3 {
        let fields = json!({"photo": photo(&format!("f{id}")), "caption": "Look"});
        assert_eq!(
            bot.receive(message(id, fields)).await,
            ["Look\n\n[The user sent a photo, but it could not be downloaded.]"]
        );
    }

    let requests = bot.requests().await;
    let document = json!({"file_id": "big", "file_size": limit + 1});
    assert_eq!(
        bot.receive(message(4, json!({"document": document}))).await,
        ["[The user sent a document, but it is over the 20 MB that a Telegram bot can download.]"]
    );
    assert_eq!(bot.requests().await, requests);
    assert!(!bot.home.path().join("cache").exists());
}

#[tokio::test]
async fn a_failed_download_does_not_reveal_the_token() {
    let mut bot = Fixture::new(json!({})).await;
    bot.serve_file("f1", "photos/1.jpg", ResponseTemplate::new(404))
        .await;
    let sent: TelegramMessage =
        serde_json::from_value(message(1, json!({"photo": photo("f1")}))).expect("photo");
    let attachment = Attachment::sent_with(&sent).expect("an attachment");
    let refused = bot.adapter.store_attachment(&attachment).await;
    // Nothing listens on a port that was just closed.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").and_then(|socket| socket.local_addr());
    bot.adapter.api_base = format!("http://{}/bot{TOKEN}", closed.expect("a free port"));
    let unreachable = bot.adapter.store_attachment(&attachment).await;
    for result in [refused, unreachable] {
        let error = result.expect_err("no file").to_string();
        assert!(!error.contains(TOKEN), "{error}");
    }
}

#[test]
fn stored_names_are_safe_and_keep_the_extension() {
    for (raw, expected) in [
        ("photos/file_1.jpg", "file_1.jpg"),
        (r"C:\files\my report-2.pdf", "my report-2.pdf"),
        ("..", ".."),
        ("a\u{202e}b?\"<>|*.txt", "a_b______.txt"),
        ("отчёт.pdf", "отчёт.pdf"),
        ("", ""),
    ] {
        assert_eq!(safe_file_name(raw), expected, "{raw:?}");
    }
    let long = format!("{}.pdf", "𐐀".repeat(300));
    assert_eq!(safe_file_name(&long), format!("{}.pdf", "𐐀".repeat(50)));
}

#[test]
fn files_come_from_telegram_and_are_kept_in_the_cache_folder() {
    let config = serde_json::from_value(json!({"token": TOKEN})).expect("fixture bot config");
    let adapter = TelegramAdapter::new(config).expect("fixture bot");
    assert_eq!(
        adapter.file_url("photos/file_1.jpg").unwrap(),
        format!("https://api.telegram.org/file/bot{TOKEN}/photos/file_1.jpg")
    );
    for unsafe_path in [
        "",
        "/etc/passwd",
        "../bot/getMe",
        "photos/../secret",
        "photos/./a.jpg",
        "photos//a.jpg",
        r"photos\a.jpg",
        "photos/a.jpg?x=1",
        "photos/a.jpg#frag",
        "photos/a b.jpg",
        "photos/a\n.jpg",
        "photos/a\x07.jpg",
        "photos/%2e%2e/secret",
    ] {
        assert!(adapter.file_url(unsafe_path).is_err(), "{unsafe_path:?}");
    }
    assert!(adapter.media_cache_dir.ends_with("cache"));
}

#[tokio::test]
async fn media_cache_is_reused_until_cache_dir_changes() {
    let mut bot = Fixture::new(json!({})).await;
    let first = bot.adapter.media_cache().unwrap();
    let second = bot.adapter.media_cache().unwrap();
    assert!(Arc::ptr_eq(&first, &second));

    bot.adapter.media_cache_dir = bot.home.path().join("cache-other");
    let third = bot.adapter.media_cache().unwrap();
    assert!(!Arc::ptr_eq(&first, &third));
}

#[tokio::test]
async fn invalid_images_and_svgs_are_rejected() {
    let bot = Fixture::new(json!({})).await;
    for (id, file_path, body) in [
        (
            "fake-photo",
            "photos/fake.png",
            b"<html>not a png</html>".as_slice(),
        ),
        (
            "svg-doc",
            "documents/icon.bin",
            b"<svg onload=alert(1)/>".as_slice(),
        ),
        (
            "svg-plain",
            "documents/evil.svg",
            b"<svg onload=alert(1)/>".as_slice(),
        ),
        (
            "fake-img-doc",
            "documents/fake.png",
            b"plain text".as_slice(),
        ),
    ] {
        bot.serve_file(
            id,
            file_path,
            ResponseTemplate::new(200).set_body_bytes(body),
        )
        .await;
    }

    for (update_id, payload, kind) in [
        (1, json!({"photo": photo("fake-photo")}), "photo"),
        (
            2,
            json!({"document": {"file_id": "svg-doc", "file_name": "icon.bin", "mime_type": "IMAGE/SVG+XML; charset=utf-8"}}),
            "document",
        ),
        (
            3,
            json!({"document": {"file_id": "svg-plain", "file_name": "evil.svg", "mime_type": "text/plain"}}),
            "document",
        ),
        (
            4,
            json!({"document": {"file_id": "fake-img-doc", "file_name": "fake.png"}}),
            "document",
        ),
    ] {
        assert_eq!(
            bot.receive(message(update_id, payload)).await,
            [format!(
                "[The user sent a {kind}, but it could not be downloaded.]"
            )]
        );
    }
    assert_eq!(TELEGRAM_MEDIA_CACHE_MAX_BYTES, 536_870_912);
    assert_eq!(TELEGRAM_MEDIA_CACHE_TTL_SECS, 604_800);
    assert!(!bot.home.path().join("cache/images").exists());
    assert!(!bot.home.path().join("cache/documents").exists());
}

#[tokio::test]
async fn trailing_whitespace_cannot_hide_svg_or_fake_image_extension() {
    let bot = Fixture::new(json!({})).await;
    bot.serve_file(
        "svg-ws",
        "documents/evil.svg",
        ResponseTemplate::new(200).set_body_bytes(b"<svg onload=alert(1)/>".as_slice()),
    )
    .await;
    bot.serve_file(
        "png-ws",
        "documents/fake.png",
        ResponseTemplate::new(200).set_body_bytes(b"plain text".as_slice()),
    )
    .await;
    for (update_id, payload) in [
        (
            1,
            json!({"document": {"file_id": "svg-ws", "file_name": "evil.svg "}}),
        ),
        (
            2,
            json!({"document": {"file_id": "png-ws", "file_name": "fake.png ", "mime_type": "text/plain"}}),
        ),
    ] {
        assert_eq!(
            bot.receive(message(update_id, payload)).await,
            ["[The user sent a document, but it could not be downloaded.]"]
        );
    }
    assert_eq!(TELEGRAM_MEDIA_CACHE_MAX_BYTES, 536_870_912);
    assert_eq!(TELEGRAM_MEDIA_CACHE_TTL_SECS, 604_800);
    assert!(!bot.home.path().join("cache/images").exists());
    assert!(!bot.home.path().join("cache/documents").exists());
}

#[tokio::test]
async fn unsafe_paths_and_cache_errors_fail_cleanly() {
    let mut bot = Fixture::new(json!({})).await;
    // Unsafe path from getFile fails file_url validation inside store_attachment.
    bot.serve_file("bad-path", "../secret.png", ResponseTemplate::new(200))
        .await;
    assert_eq!(
        bot.receive(message(1, json!({"photo": photo("bad-path")})))
            .await,
        ["[The user sent a photo, but it could not be downloaded.]"]
    );

    // A regular file at media_cache_dir forces MediaCache::new to error.
    let blocker = bot.home.path().join("not-a-dir");
    std::fs::write(&blocker, b"file").unwrap();
    bot.adapter.media_cache_dir = blocker;
    bot.serve_file(
        "p2",
        "photos/p2.jpg",
        ResponseTemplate::new(200).set_body_bytes(b"\xff\xd8\xff\xe0".as_slice()),
    )
    .await;
    assert_eq!(
        bot.receive(message(2, json!({"photo": photo("p2")}))).await,
        ["[The user sent a photo, but it could not be downloaded.]"]
    );

    // A regular file blocking cache/images forces cache_media_bytes to error.
    let broken_cache = bot.home.path().join("broken-cache");
    std::fs::create_dir_all(&broken_cache).unwrap();
    std::fs::write(broken_cache.join("images"), b"file").unwrap();
    bot.adapter.media_cache_dir = broken_cache;
    assert_eq!(
        bot.receive(message(3, json!({"photo": photo("p2")}))).await,
        ["[The user sent a photo, but it could not be downloaded.]"]
    );
}

#[tokio::test]
async fn muted_chat_blocks_regular_messages_but_allows_slash_commands() {
    let bot = Fixture::new(json!({})).await;
    let sender = crate::gateway::IncomingSender::human();
    let mut incoming = crate::gateway::IncomingMessage {
        platform: "telegram".into(),
        chat_id: USER.to_string(),
        user_id: USER.to_string(),
        text: "hello".into(),
        message_id: Some("99".into()),
        thread_id: None,
        is_dm: true,
    };
    assert!(
        bot.gateway
            .admits_sender_in(bot.home.path(), &incoming, sender)
            .await
    );

    let mute_key = crate::chat_mute::chat_key("telegram", &USER.to_string());
    let mute_store = crate::chat_mute::store_path(bot.home.path());
    crate::chat_mute::set_mute(&mute_store, &mute_key, Some(600.0), crate::chat_mute::now())
        .unwrap();
    assert!(
        !bot.gateway
            .admits_sender_in(bot.home.path(), &incoming, sender)
            .await
    );

    incoming.text = "/status".into();
    assert!(
        bot.gateway
            .admits_sender_in(bot.home.path(), &incoming, sender)
            .await
    );
}
