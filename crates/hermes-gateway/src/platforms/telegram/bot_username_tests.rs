// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The adapter learns its own name from Telegram, so messages that mention it
//! are recognised without any configuration.

use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::platforms::telegram::{PollResult, TelegramConfig, TelegramMessage};

const GROUP: i64 = -10042;

fn adapter(server: &MockServer, fields: Value) -> TelegramAdapter {
    let mut config = json!({"token": "fixture", "command_menu_enabled": false});
    let object = config.as_object_mut().expect("config object");
    object.extend(fields.as_object().expect("config fields").clone());
    let config: TelegramConfig = serde_json::from_value(config).expect("fixture bot config");
    let mut adapter = TelegramAdapter::new(config).expect("fixture bot");
    adapter.api_base = server.uri();
    adapter.client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("fixture HTTP client");
    adapter
}

fn group_message(id: i64, text: &str) -> Value {
    let command = text.split(' ').next().filter(|word| word.starts_with('/'));
    let entities: Vec<_> = command
        .map(|word| json!({"type": "bot_command", "offset": 0, "length": word.len()}))
        .into_iter()
        .collect();
    json!({
        "message_id": id, "chat": {"id": GROUP, "type": "supergroup"},
        "from": {"id": 42, "is_bot": false}, "text": text, "entities": entities
    })
}

async fn mount(server: &MockServer, api_method: &str, status: u16, body: Value, times: u64) {
    Mock::given(method("POST"))
        .and(path(format!("/{api_method}")))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .up_to_n_times(times)
        .expect(times)
        .mount(server)
        .await;
}

fn me() -> Value {
    json!({"ok": true, "result": {"id": 1, "is_bot": true, "username": "MyBot"}})
}

async fn accepted_texts(adapter: &TelegramAdapter) -> Vec<String> {
    let updates = adapter.get_updates().await.expect("updates");
    updates
        .iter()
        .filter(|update| adapter.should_process_update(update))
        .filter_map(|update| update.message.as_ref()?.text.clone())
        .collect()
}

#[tokio::test]
async fn messages_that_mention_the_bot_are_answered_in_a_group() {
    let server = MockServer::start().await;
    let texts = [
        "@mybot hello",
        "/status@mybot",
        "ordinary chatter",
        "@otherbot hello",
        "/status@otherbot",
        "/status",
    ];
    let updates: Vec<_> = (1i64..)
        .zip(texts)
        .map(|(id, text)| json!({"update_id": id, "message": group_message(id, text)}))
        .collect();
    let batch = json!({"ok": true, "result": updates});
    mount(&server, "getMe", 200, me(), 2).await;
    mount(&server, "getUpdates", 200, batch, 3).await;

    let mention_only = adapter(&server, json!({"require_mention": true}));
    for _ in 0..2 {
        assert_eq!(
            accepted_texts(&mention_only).await,
            ["@mybot hello", "/status@mybot"]
        );
    }
    // A guest chat is one outside the allowed chats: only a mention opens it.
    let guest = adapter(
        &server,
        json!({"guest_mode": true, "allowed_chats": ["-1"]}),
    );
    assert_eq!(
        accepted_texts(&guest).await,
        ["@mybot hello", "/status@mybot", "/status"]
    );
    server.verify().await;
}

#[tokio::test]
async fn nothing_is_fetched_until_telegram_gives_the_name() {
    let server = MockServer::start().await;
    let adapter = adapter(&server, json!({"require_mention": true}));
    let refusals = [
        (503, json!({"ok": false, "description": "outage"})),
        (200, json!({"ok": false, "description": "refused"})),
        (
            200,
            json!({"ok": true, "result": {"id": 1, "is_bot": true}}),
        ),
        (
            200,
            json!({"ok": true, "result": {"id": 1, "is_bot": true, "username": " @ "}}),
        ),
    ];
    for (failures, (status, body)) in (1..).zip(refusals) {
        mount(&server, "getMe", status, body, 1).await;
        let result = adapter.poll_with_backoff().await;
        assert!(matches!(result, PollResult::Backoff { .. }), "{result:?}");
        assert_eq!(adapter.consecutive_error_count(), failures);
    }
    server.verify().await;

    mount(&server, "getMe", 200, me(), 1).await;
    mount(
        &server,
        "getUpdates",
        200,
        json!({"ok": true, "result": []}),
        1,
    )
    .await;
    let result = adapter.poll_with_backoff().await;
    assert!(matches!(result, PollResult::Updates(_)), "{result:?}");
    assert_eq!(adapter.consecutive_error_count(), 0);
    server.verify().await;
}

#[tokio::test]
async fn the_learned_name_is_used_wherever_the_bot_looks_for_itself() {
    let server = MockServer::start().await;
    mount(&server, "getMe", 200, me(), 1).await;
    mount(
        &server,
        "getUpdates",
        200,
        json!({"ok": true, "result": []}),
        1,
    )
    .await;
    let adapter = adapter(&server, json!({}));
    let parse = |message: Value| -> TelegramMessage {
        serde_json::from_value(message).expect("fixture message")
    };
    let mut own = group_message(1, "an earlier reply");
    own["from"] = json!({"id": 1, "is_bot": true, "username": "MyBot"});
    let mut reply = group_message(2, "thanks");
    reply["reply_to_message"] = group_message(1, "an earlier reply");
    reply["reply_to_message"]["from"] = json!({"id": 1, "username": "MyBot"});
    let (own, reply) = (parse(own), parse(reply));
    assert!(adapter.should_process_message(&own, false));
    assert!(!adapter.is_reply_to_bot(&reply));

    adapter.get_updates().await.expect("updates");
    assert!(!adapter.should_process_message(&own, false));
    assert!(adapter.is_reply_to_bot(&reply));
    assert!(adapter.is_mentioned_in("@mybot"));
    assert!(adapter.is_mentioned_in("hello @MyBot"));
    assert!(adapter.is_mentioned_in("hello @mybot"));
    assert!(!adapter.is_mentioned_in("hello @MyBotHelper"));
    assert!(!adapter.is_mentioned_in("hello"));
    assert_eq!(adapter.strip_mention("@mybot hello"), "hello");
    assert_eq!(adapter.strip_mention("hi @mybot bye"), "hi  bye");
    assert_eq!(adapter.strip_mention("@mybot hi @mybot"), "hi");
    assert_eq!(
        adapter.strip_mention("@MyBotHelper hello"),
        "@MyBotHelper hello"
    );
    server.verify().await;
}

#[tokio::test]
async fn blank_configured_username_ignores_bare_at_until_get_me_runs() {
    assert_eq!(TelegramAdapter::clean_bot_username("@ mybot"), None);
    assert_eq!(TelegramAdapter::clean_bot_username("my bot"), None);
    assert_eq!(TelegramAdapter::clean_bot_username("@ @"), None);
    assert!(TelegramAdapter::bot_mention_spans("@mybot hi", " @ ").is_empty());
    for non_mention in ["foo@mybot", "a_@mybot", "@@mybot", "@mybot_helper"] {
        assert!(
            TelegramAdapter::bot_mention_spans(non_mention, "mybot").is_empty(),
            "{non_mention}"
        );
    }

    let server = MockServer::start().await;
    let blank_cfg = self::adapter(
        &server,
        json!({"bot_username": " @ ", "require_mention": true}),
    );
    let bare_at: TelegramMessage =
        serde_json::from_value(group_message(99, "ping @ now")).expect("group msg");
    assert!(!blank_cfg.should_process_message(&bare_at, false));
    mount(&server, "getMe", 200, me(), 1).await;
    mount(
        &server,
        "getUpdates",
        200,
        json!({"ok": true, "result": []}),
        1,
    )
    .await;
    blank_cfg.get_updates().await.expect("updates");
    assert!(blank_cfg.is_mentioned_in("ping @mybot"));
    server.verify().await;
}
