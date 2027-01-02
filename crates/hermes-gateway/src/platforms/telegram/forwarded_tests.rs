// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A forwarded message, or one from an inline bot, reaches the agent as text,
//! whatever its text starts with.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use hermes_config::session::SessionConfig;
use hermes_tools::gateway_approval::{self, GatewayApprovalBinding};
use serde_json::{json, Value};

use super::*;
use crate::dm::DmManager;
use crate::gateway::GatewayConfig;
use crate::platforms::telegram::{TelegramConfig, Update};
use crate::SessionManager;

const USER: i64 = 42;
const GROUP: i64 = -10042;

/// A gateway whose agent records each prompt it is given.
async fn recording_gateway() -> (Arc<Gateway>, Arc<SessionManager>, Arc<Mutex<Vec<String>>>) {
    let prompts = Arc::new(Mutex::new(Vec::new()));
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut dm = DmManager::with_ignore_behavior();
    dm.authorize_user_for_platform("telegram", USER.to_string());
    let gateway = Gateway::new(sessions.clone(), dm, GatewayConfig::default());
    let seen = prompts.clone();
    gateway
        .set_message_handler(Arc::new(move |messages| {
            let prompt = messages.last().and_then(|message| message.content.clone());
            seen.lock().unwrap().extend(prompt);
            Box::pin(async { Ok(String::new()) })
        }))
        .await;
    (Arc::new(gateway), sessions, prompts)
}

/// Route one message and wait for its turn.
async fn route(gateway: &Arc<Gateway>, message: IncomingMessage) {
    let mut dispatcher = MessageDispatcher::new(Arc::clone(gateway));
    dispatch_telegram_message(&mut dispatcher, message).await;
    dispatcher.finish().await;
}

fn adapter() -> TelegramAdapter {
    let config: TelegramConfig = serde_json::from_value(json!({
        "token": "fixture", "bot_username": "fixture_bot", "require_mention": true
    }))
    .expect("fixture bot config");
    TelegramAdapter::new(config).expect("fixture bot")
}

/// A private message from the user with `fields` added or replaced.
fn message(id: i64, fields: Value) -> Value {
    let mut message = json!({
        "message_id": id, "date": 0,
        "chat": {"id": USER, "type": "private"},
        "from": {"id": USER, "is_bot": false, "first_name": "Fixture"}
    });
    let object = message.as_object_mut().unwrap();
    object.extend(fields.as_object().unwrap().clone());
    message
}

fn update(kind: &str, body: Value) -> Update {
    serde_json::from_value(json!({"update_id": 1, kind: body})).expect("fixture update")
}

fn parse(id: i64, fields: Value) -> IncomingMessage {
    TelegramAdapter::parse_update(&update("message", message(id, fields))).expect("a message")
}

/// Forwarded by `USER`, as the current Bot API sends it.
fn forwarded(id: i64, text: &str) -> IncomingMessage {
    let origin = json!({"type": "hidden_user", "date": 1, "sender_user_name": "Someone"});
    parse(id, json!({"text": text, "forward_origin": origin}))
}

fn typed(id: i64, text: &str) -> IncomingMessage {
    parse(id, json!({"text": text}))
}

/// The prompts the agent gets when one update passes the gate and is routed.
async fn prompts_for(update: &Update) -> Vec<String> {
    assert!(adapter().should_process_update(update), "{update:?}");
    let (gateway, _, prompts) = recording_gateway().await;
    if let Some(message) = TelegramAdapter::parse_update(update) {
        route(&gateway, message).await;
    }
    let prompts = prompts.lock().unwrap().clone();
    prompts
}

#[tokio::test]
async fn every_shape_of_forward_reaches_the_agent_as_text() {
    let user = json!({"id": 7, "is_bot": false, "first_name": "Someone"});
    let channel = json!({"id": -1007, "type": "channel", "title": "News"});
    for origin in [
        json!({"forward_origin": {"type": "user", "date": 1, "sender_user": user}}),
        json!({"forward_origin": {"type": "hidden_user", "date": 1, "sender_user_name": "Someone"}}),
        json!({"forward_origin": {"type": "chat", "date": 1, "sender_chat": channel}}),
        json!({"forward_origin": {"type": "channel", "date": 1, "chat": channel, "message_id": 3}}),
        json!({"forward_origin": {"type": "added_later", "anything": [1]}}),
        // Before Bot API 7.0.
        json!({"forward_date": 1, "forward_from": user}),
        json!({"forward_date": 1, "forward_sender_name": "Someone"}),
        json!({"forward_date": 1, "forward_from_chat": channel, "forward_from_message_id": 3}),
        // Chosen from another bot's inline results.
        json!({"via_bot": {"id": 8, "is_bot": true, "first_name": "Inline"}}),
    ] {
        let mut fields = origin.clone();
        fields["text"] = json!("/version");
        let update = update("message", message(5, fields));
        assert_eq!(prompts_for(&update).await, ["/version"], "{origin}");
    }
}

#[tokio::test]
async fn a_forward_is_text_wherever_it_arrives() {
    let origin = json!({"type": "hidden_user", "date": 1, "sender_user_name": "Someone"});
    let group = json!({"id": GROUP, "type": "supergroup"});
    let addressed = "/version@fixture_bot";
    let entities = json!([{"type": "bot_command", "offset": 0, "length": addressed.len()}]);
    for (fields, expected) in [
        (json!({"text": "  /version"}), "  /version"),
        (json!({"text": addressed}), addressed),
        (
            json!({"text": "/version", "message_thread_id": 9}),
            "/version",
        ),
        (
            json!({"caption": "/version", "photo": [
                {"file_id": "photo", "file_unique_id": "unique", "width": 1, "height": 1}
            ]}),
            "/version",
        ),
        (
            json!({"text": addressed, "entities": entities, "chat": group}),
            addressed,
        ),
        (
            json!({"text": addressed, "entities": entities, "chat": group, "message_thread_id": 9}),
            addressed,
        ),
    ] {
        // The same message typed by the user still runs its command.
        let typed = update("message", message(5, fields.clone()));
        assert!(prompts_for(&typed).await.is_empty(), "{fields}");

        let mut fields = fields;
        fields["forward_origin"] = origin.clone();
        let forward = update("message", message(5, fields.clone()));
        assert_eq!(prompts_for(&forward).await, [expected], "{fields}");
    }
}

#[tokio::test]
async fn a_reply_to_a_forward_can_still_be_a_command() {
    let replied = message(4, json!({"text": "/version", "forward_date": 1}));
    let reply = json!({"text": "/version", "reply_to_message": replied});
    let update = update("message", message(5, reply));
    assert!(prompts_for(&update).await.is_empty());
}

#[tokio::test]
async fn a_button_under_a_forward_does_not_run_its_data() {
    let tap = |fields| {
        let query = json!({
            "id": "tap", "data": "/version",
            "from": {"id": USER, "is_bot": false, "first_name": "Fixture"},
            "message": message(5, fields)
        });
        update("callback_query", query)
    };
    assert!(prompts_for(&tap(json!({}))).await.is_empty());
    let forward = tap(json!({"forward_date": 1}));
    assert_eq!(prompts_for(&forward).await, ["/version"]);
}

#[tokio::test]
async fn a_forward_cannot_answer_an_approval() {
    let (gateway, sessions, prompts) = recording_gateway().await;
    let key = sessions.compose_session_key("telegram", "42", "42");
    let _ = sessions.admit_session("telegram", "42", "42", None).await;
    gateway_approval::clear(&key);
    let binding = GatewayApprovalBinding {
        session_key: key.clone(),
        user_id: "42".to_string(),
        generation: Default::default(),
        notify: gateway_approval::notify_with(|_| async { true }),
    };
    let params = json!({"command": "echo fixture"});
    gateway_approval::authorise(&binding, "echo fixture", &params)
        .await
        .expect_err("the command waits for approval");
    let request = gateway_approval::pending_request_id(&key, "42").expect("a pending request");

    for (id, text) in [(1, "/approve"), (2, "/deny")] {
        route(&gateway, forwarded(id, text)).await;
        assert_eq!(
            gateway_approval::pending_request_id(&key, "42").ok(),
            Some(request)
        );
    }
    route(&gateway, typed(3, "/approve")).await;
    assert!(gateway_approval::pending_request_id(&key, "42").is_err());
    assert_eq!(
        *prompts.lock().unwrap(),
        [
            "/approve",
            "/deny",
            gateway_approval::APPROVED_RETRY_MESSAGE
        ]
    );
    gateway_approval::clear(&key);
}

/// The text and forwarded mark of each message one batch turns `messages` into.
fn batched(messages: Vec<IncomingMessage>) -> Vec<(String, bool)> {
    let now = Instant::now();
    let mut batcher = TelegramTextBatcher::new(Duration::ZERO);
    for message in messages {
        batcher.enqueue_at(message, now);
    }
    batcher
        .drain_ready_at(now)
        .into_iter()
        .map(|message| (message.text.unwrap_or_default(), message.is_forwarded))
        .collect()
}

#[test]
fn a_batch_with_a_forward_is_not_a_command() {
    for (messages, joined) in [
        (
            vec![forwarded(1, "/stop"), typed(2, "hello")],
            "/stop\nhello",
        ),
        (
            vec![typed(1, "hello"), forwarded(2, "/stop")],
            "hello\n/stop",
        ),
        (vec![forwarded(1, "/a"), forwarded(2, "/b")], "/a\n/b"),
    ] {
        assert_eq!(batched(messages), [(joined.to_string(), true)]);
    }
    let typed_only = batched(vec![typed(1, "first"), typed(2, "second")]);
    assert_eq!(typed_only, [("first\nsecond".to_string(), false)]);
}

#[tokio::test]
async fn a_forward_waits_with_other_text_and_a_typed_command_does_not() {
    let (gateway, _, prompts) = recording_gateway().await;
    let adapter = adapter();
    let delay = Duration::from_secs(60);
    let mut dispatcher = MessageDispatcher::new(gateway.clone());
    let mut batcher = TelegramTextBatcher::new(delay);
    let forward = |id, text| message(id, json!({"text": text, "forward_date": 1}));
    for body in [
        message(1, json!({"text": "hello"})),
        forward(2, "/stop"),
        message(3, json!({"text": "/version"})),
        forward(4, "fixture"),
    ] {
        adapter
            .handle_polled_update(
                &gateway,
                &mut dispatcher,
                update("message", body),
                delay,
                &mut batcher,
            )
            .await;
    }
    dispatcher.finish().await;
    // The typed command sends on the text before it, and takes nothing after it.
    assert_eq!(*prompts.lock().unwrap(), ["hello\n/stop"]);
    let waiting = batcher.drain_ready_at(Instant::now() + delay);
    let waiting: Vec<_> = waiting
        .iter()
        .map(|message| (message.text.as_deref(), message.is_forwarded))
        .collect();
    assert_eq!(waiting, [(Some("fixture"), true)]);
}
