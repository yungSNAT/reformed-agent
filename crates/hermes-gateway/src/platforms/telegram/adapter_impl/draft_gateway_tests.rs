// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::tests::{draft_adapter, mount_json, requests_for};
use super::*;
use crate::gateway::{GatewayConfig, IncomingMessage};
use crate::{DmManager, Gateway, SessionManager};
use hermes_config::session::SessionConfig;
use wiremock::MockServer;

fn private_topic(message_id: &str) -> IncomingMessage {
    IncomingMessage {
        platform: "telegram".into(),
        chat_id: "42:17".into(),
        user_id: "42".into(),
        text: "Draft the timetable".into(),
        message_id: Some(message_id.into()),
        thread_id: Some("17".into()),
        is_dm: true,
    }
}

async fn streaming_gateway(server: &MockServer) -> (Gateway, Arc<TelegramAdapter>) {
    let mut dm = DmManager::with_ignore_behavior();
    dm.authorize_user_for_platform("telegram", "42");
    let gateway = Gateway::new(
        Arc::new(SessionManager::new(SessionConfig::default())),
        dm,
        GatewayConfig {
            streaming_enabled: true,
            ..GatewayConfig::default()
        },
    );
    let adapter = Arc::new(draft_adapter(server.uri(), false));
    gateway.register_adapter("telegram", adapter.clone()).await;
    mount_json(
        server,
        "/sendMessage",
        200,
        serde_json::json!({"ok": true, "result": {"message_id": 33}}),
    )
    .await;
    (gateway, adapter)
}

async fn wait_for_drafts(server: &MockServer, count: usize) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while requests_for(server, "/sendMessageDraft").await.len() < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("draft reached the Telegram adapter during the turn");
}

#[tokio::test]
async fn private_telegram_turn_drafts_in_order_and_commits_only_the_actual_answer() {
    let server = Arc::new(MockServer::start().await);
    let (gateway, _) = streaming_gateway(&server).await;
    mount_json(
        &server,
        "/sendMessageDraft",
        200,
        serde_json::json!({"ok": true, "result": true}),
    )
    .await;
    let observed = server.clone();
    let first = "First, check the equipment. ";
    let second = "Then prepare the workshop.";
    gateway
        .set_streaming_handler(Arc::new(move |_, emit| {
            let server = observed.clone();
            Box::pin(async move {
                emit(first.into());
                wait_for_drafts(&server, 1).await;
                emit(second.into());
                wait_for_drafts(&server, 2).await;
                assert!(requests_for(&server, "/sendMessage").await.is_empty());
                Ok("The timetable is ready.".into())
            })
        }))
        .await;
    gateway.route_message(&private_topic("152")).await.unwrap();
    let drafts = requests_for(&server, "/sendMessageDraft").await;
    assert_eq!(drafts.len(), 2);
    assert_eq!(drafts[0]["text"], first);
    assert_eq!(drafts[1]["text"], format!("{first}{second}"));
    assert_eq!(drafts[0]["draft_id"], drafts[1]["draft_id"]);
    assert!(drafts[0]["draft_id"].as_i64().unwrap() > 0);
    let sent = requests_for(&server, "/sendMessage").await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["text"], "The timetable is ready.");
    for body in drafts.iter().chain(&sent) {
        assert_eq!(body["chat_id"], "42");
        assert_eq!(body["message_thread_id"], 17);
    }
    assert_eq!(gateway.stream_manager().active_stream_count().await, 0);
}

#[tokio::test]
async fn unsupported_private_topic_never_turns_a_draft_into_a_permanent_post() {
    let server = MockServer::start().await;
    let (gateway, adapter) = streaming_gateway(&server).await;
    super::tests::mount_status_once(
        &server,
        "/sendMessageDraft",
        400,
        "Bad Request: DRAFT_PEER_INVALID",
    )
    .await;
    let current = adapter.clone();
    gateway
        .set_streaming_handler(Arc::new(move |_, emit| {
            let current = current.clone();
            Box::pin(async move {
                emit("The outline is still incomplete.".into());
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !current.is_draft_fallback_active("42", Some(17)) {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
                .expect("the topic remembered the unsupported method");
                Ok("Ready".into())
            })
        }))
        .await;
    for message_id in ["152", "153"] {
        gateway
            .route_message(&private_topic(message_id))
            .await
            .unwrap();
    }
    let remembered = adapter
        .direct_reply_draft("42:17", Some("17"))
        .expect("remembered fallback still opens a no-op preview");
    (remembered.on_chunk)("ignored".into());
    drop(remembered.on_chunk);
    remembered.run.await;
    assert!(!adapter.is_draft_fallback_active("42", None));
    assert_eq!(requests_for(&server, "/sendMessageDraft").await.len(), 1);
    let sent = requests_for(&server, "/sendMessage").await;
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|body| body["text"] == "Ready"));
    assert!(requests_for(&server, "/editMessageText").await.is_empty());
}

#[tokio::test]
async fn failed_turn_drops_its_draft_and_does_not_commit_partial_text() {
    let server = Arc::new(MockServer::start().await);
    let (gateway, _) = streaming_gateway(&server).await;
    super::tests::mount_status_once(&server, "/sendMessageDraft", 500, "temporary outage").await;
    let observed = server.clone();
    gateway
        .set_streaming_handler_with_context(Arc::new(move |_, _, emit| {
            let server = observed.clone();
            Box::pin(async move {
                emit("This answer will be discarded.".into());
                wait_for_drafts(&server, 1).await;
                Err(GatewayError::Platform("turn failed".into()))
            })
        }))
        .await;
    let err = gateway
        .route_message(&private_topic("152"))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("turn failed"));
    let sent = requests_for(&server, "/sendMessage").await;
    assert_eq!(sent.len(), 1);
    let notice = sent[0]["text"].as_str().unwrap_or_default();
    assert!(notice.contains("turn failed"), "{notice}");
    assert!(
        !notice.contains("This answer will be discarded."),
        "{notice}"
    );
    assert_eq!(gateway.stream_manager().active_stream_count().await, 0);
}

#[tokio::test]
async fn only_numeric_private_chats_and_matching_topics_can_open_drafts() {
    let server = MockServer::start().await;
    let adapter = draft_adapter(server.uri(), false);
    for (chat, hint) in [
        ("0", None),
        ("-1", None),
        ("@public", None),
        ("42:0", None),
        ("42:-1", None),
        ("42:9", Some("10")),
        ("42", Some("9")),
        ("42:9", Some("bad")),
    ] {
        assert!(adapter.direct_reply_draft(chat, hint).is_none(), "{chat}");
    }
    let draft = adapter.direct_reply_draft("1", None).unwrap();
    mount_json(
        &server,
        "/sendMessageDraft",
        200,
        serde_json::json!({"ok": true, "result": true}),
    )
    .await;
    let prefix = "☎".repeat(MAX_MESSAGE_LENGTH - 1);
    (draft.on_chunk)(prefix.clone());
    (draft.on_chunk)("✅excess".into());
    (draft.on_chunk)("later".into());
    drop(draft.on_chunk);
    draft.run.await;
    let sent = requests_for(&server, "/sendMessageDraft").await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0]["text"], format!("{prefix}✅"));
    assert!(sent[0].get("message_thread_id").is_none());
}
