// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::Arc;

use hermes_config::SessionConfig;
use hermes_core::types::Message;

use super::SessionManager;
use crate::gateway::{Gateway, GatewayConfig};

#[tokio::test]
async fn message_count_matches_get_messages_len_across_session_lifecycle() {
    let manager = SessionManager::new(SessionConfig::default());
    let key = manager.compose_session_key("telegram", "chat-count", "user-1");

    assert_eq!(manager.message_count(&key).await, 0);
    assert_eq!(manager.get_messages(&key).await.len(), 0);

    manager
        .get_or_create_session("telegram", "chat-count", "user-1")
        .await;
    assert_eq!(manager.message_count(&key).await, 0);

    for idx in 0..5 {
        manager
            .add_message(&key, Message::user(format!("turn {idx}")))
            .await;
        assert_eq!(
            manager.message_count(&key).await,
            manager.get_messages(&key).await.len()
        );
    }
    assert_eq!(manager.message_count(&key).await, 5);

    assert!(manager.pop_last_message(&key).await.is_some());
    assert_eq!(manager.message_count(&key).await, 4);

    assert!(
        manager
            .replace_messages(&key, vec![Message::user("a"), Message::assistant("b")])
            .await
    );
    assert_eq!(manager.message_count(&key).await, 2);

    manager.reset_session(&key).await;
    assert_eq!(manager.message_count(&key).await, 0);

    manager.remove_session(&key).await;
    assert_eq!(manager.message_count(&key).await, 0);
}

#[tokio::test]
async fn gateway_session_transcript_len_matches_message_count_for_dm_and_isolated_groups() {
    let manager = Arc::new(SessionManager::with_group_isolation(
        SessionConfig::default(),
        true,
    ));
    let gateway = Gateway::with_defaults(Arc::clone(&manager), GatewayConfig::default());

    assert_eq!(
        gateway
            .session_transcript_len("telegram", "dm-1", "alice")
            .await,
        0
    );

    manager
        .get_or_create_session("telegram", "group-9", "alice")
        .await;
    manager
        .get_or_create_session("telegram", "group-9", "bob")
        .await;
    let alice_key = manager.compose_session_key("telegram", "group-9", "alice");
    let bob_key = manager.compose_session_key("telegram", "group-9", "bob");
    for idx in 0..3 {
        manager
            .add_message(&alice_key, Message::user(format!("alice {idx}")))
            .await;
    }
    manager.add_message(&bob_key, Message::user("bob 0")).await;

    assert_eq!(
        gateway
            .session_transcript_len("telegram", "group-9", "alice")
            .await,
        manager.get_messages(&alice_key).await.len()
    );
    assert_eq!(
        gateway
            .session_transcript_len("telegram", "group-9", "alice")
            .await,
        3
    );
    assert_eq!(
        gateway
            .session_transcript_len("telegram", "group-9", "bob")
            .await,
        1
    );
}
