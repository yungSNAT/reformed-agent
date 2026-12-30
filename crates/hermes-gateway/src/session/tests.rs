// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashMap;

use jiff::Timestamp;

use hermes_config::session::{
    DailyReset, IdleReset, SessionConfig, SessionResetPolicy, SessionType,
};
use hermes_core::types::Message;

use super::{Session, SessionBoundary, SessionContext, SessionManager, SessionTransition};

#[test]
fn session_new_and_touch() {
    let mut session = Session::new(
        "telegram",
        "chat123",
        "user456",
        SessionType::Dm,
        SessionResetPolicy::default(),
    );
    assert_eq!(session.platform, "telegram");
    assert_eq!(session.chat_id, "chat123");
    assert_eq!(session.user_id, "user456");
    assert!(session.messages.is_empty());

    let before = session.last_active_at;
    session.touch();
    assert!(session.last_active_at >= before);
}

#[test]
fn session_daily_and_combined_reset_policies() {
    let mut daily = Session::new(
        "fixture",
        "chat",
        "user",
        SessionType::Dm,
        SessionResetPolicy::Daily { at_hour: 6 },
    );
    daily.last_active_at = "2026-11-29T23:55:00Z".parse().expect("valid ts");
    let reset_at: Timestamp = "2026-11-30T06:00:00Z".parse().expect("valid ts");
    assert!(!daily.should_reset_at("2026-11-30T05:59:59Z".parse().expect("valid ts")));
    assert!(daily.should_reset_at(reset_at));
    daily.last_active_at = "2026-11-30T00:01:00Z".parse().expect("valid ts");
    assert!(!daily.should_reset_at(reset_at));

    let mut both = Session::new(
        "fixture",
        "chat",
        "user",
        SessionType::Dm,
        SessionResetPolicy::Both {
            daily: DailyReset { at_hour: 6 },
            idle: IdleReset {
                timeout_minutes: 1440,
            },
        },
    );
    both.last_active_at = "2026-11-29T23:55:00Z".parse().expect("valid ts");
    assert!(both.should_reset_at(reset_at));
    assert!(!both.should_reset_at("2026-11-30T23:54:59Z".parse().expect("valid ts")));
    assert!(both.should_reset_at("2026-11-30T23:55:00Z".parse().expect("valid ts")));
    both.reset_policy = SessionResetPolicy::None;
    assert!(!both.should_reset());
}

#[tokio::test]
async fn session_admission_respects_reset_policy_precedence() {
    let daily = SessionResetPolicy::Daily { at_hour: 6 };
    let config = SessionConfig {
        platform_overrides: HashMap::from([("fixture".to_owned(), daily.clone())]),
        session_type_overrides: HashMap::from([(SessionType::Group, SessionResetPolicy::None)]),
        ..SessionConfig::default()
    };
    let manager = SessionManager::new(config);

    for (platform, chat_id, expected) in [
        ("fixture", "group1", SessionResetPolicy::None),
        ("fixture", "chat1", daily),
        ("other", "chat2", SessionResetPolicy::default()),
    ] {
        let session = manager
            .get_or_create_session(platform, chat_id, "user")
            .await;
        assert_eq!(session.reset_policy, expected);
    }
}

#[tokio::test]
async fn replacing_and_popping_messages_updates_the_session() {
    let manager = SessionManager::new(SessionConfig::default());
    let key = "telegram:transcript-fixture";
    let prompt = Message::user("First prompt");
    let answer = Message::assistant("Replacement answer");
    assert!(!manager.replace_messages(key, vec![prompt.clone()]).await);
    assert!(manager.pop_last_message(key).await.is_none());

    manager
        .get_or_create_session("telegram", "transcript-fixture", "user1")
        .await;
    assert!(manager.pop_last_message(key).await.is_none());
    manager
        .add_message(key, Message::assistant("Superseded answer"))
        .await;
    assert!(
        manager
            .replace_messages(key, vec![prompt.clone(), answer.clone()])
            .await
    );
    assert_eq!(
        manager.get_messages(key).await,
        [prompt.clone(), answer.clone()]
    );

    let stale: Timestamp = "2000-01-01T00:00:00Z".parse().expect("valid stale ts");
    manager
        .sessions
        .write()
        .await
        .get_mut(key)
        .expect("session present")
        .session
        .last_active_at = stale;
    assert_eq!(manager.pop_last_message(key).await, Some(answer));
    assert_eq!(manager.get_messages(key).await, [prompt]);
    assert!(
        manager
            .get_session(key)
            .await
            .expect("session exists")
            .last_active_at
            > stale
    );
}

#[tokio::test]
async fn removing_a_group_session_only_removes_its_users_messages_from_that_chat() {
    let manager = SessionManager::with_group_isolation(SessionConfig::default(), true);
    let first = Message::user("First user's group message");
    let other = Message::user("Second user's group message");
    let dm = Message::user("First user's direct message");
    for (platform, chat, user, key, message) in [
        ("telegram", "-42", "first", "telegram:-42:first", &first),
        ("telegram", "-42", "other", "telegram:-42:other", &other),
        ("discord", "dm", "first", "discord:dm", &dm),
    ] {
        manager.get_or_create_session(platform, chat, user).await;
        assert_eq!(manager.compose_session_key(platform, chat, user), key);
        manager.add_message(key, message.clone()).await;
    }
    assert_eq!(
        manager.get_cross_platform_messages("first").await,
        [first, dm.clone()]
    );

    manager.remove_session("telegram:-42:first").await;
    manager.remove_session("telegram:-42:first").await;
    assert!(manager.get_session("telegram:-42:first").await.is_none());
    assert_eq!(manager.get_cross_platform_messages("first").await, [dm]);
    assert_eq!(manager.get_cross_platform_messages("other").await, [other]);
}

#[tokio::test]
async fn checking_an_idle_session_clears_the_transcript_and_rotates_its_generation() {
    let manager = SessionManager::new(SessionConfig::default());
    let key = "telegram:idle-fixture";
    assert!(!manager.check_and_reset_if_needed(key).await);
    let admission = manager
        .admit_session("telegram", "idle-fixture", "user1", None)
        .await
        .expect("admit session");
    let stale: Timestamp = "2000-01-01T00:00:00Z".parse().expect("valid stale ts");
    manager
        .sessions
        .write()
        .await
        .get_mut(key)
        .expect("session exists")
        .session
        .created_at = stale;
    manager
        .add_message(key, Message::user("Previous transcript"))
        .await;
    assert!(!manager.check_and_reset_if_needed(key).await);

    manager
        .sessions
        .write()
        .await
        .get_mut(key)
        .expect("session exists")
        .session
        .last_active_at = stale;
    assert!(manager.check_and_reset_if_needed(key).await);
    let reset = manager.get_session(key).await.expect("reset session");
    assert_eq!(reset.id, admission.session.id);
    assert!(reset.messages.is_empty());
    assert!(reset.created_at > stale);
    assert!(reset.last_active_at >= reset.created_at);
    assert!(manager
        .turn_messages(key, &admission.generation)
        .await
        .is_none());
    assert_eq!(manager.expire_idle_sessions().await, 0);
}

#[tokio::test]
async fn session_manager_add_flush_and_context() {
    let manager = SessionManager::new(SessionConfig::default());
    let session = manager
        .get_or_create_session("telegram", "chat1", "user1")
        .await;
    assert_eq!(session.platform, "telegram");
    assert_eq!(session.chat_id, "chat1");
    let sid = format!("{}:{}", session.platform, session.chat_id);
    manager.add_message(&sid, Message::user("hello")).await;
    manager
        .add_message(&sid, Message::assistant("hi there"))
        .await;
    assert_eq!(manager.get_messages(&sid).await.len(), 2);

    let ctx = manager
        .build_session_context(&sid)
        .await
        .expect("context exists");
    assert_eq!(ctx.platform, "telegram");
    assert_eq!(ctx.user_id, "user1");

    manager
        .get_or_create_session("discord", "chat2", "user2")
        .await;
    assert_eq!(manager.session_count().await, 2);
    assert_eq!(manager.flush_memories().await.len(), 2);
    assert_eq!(manager.session_count().await, 0);
}

#[test]
fn test_session_context_build_prompt() {
    let session = Session::new(
        "telegram",
        "chat1",
        "user1",
        SessionType::Dm,
        SessionResetPolicy::default(),
    );
    let mut ctx = SessionContext::new(&session);
    ctx.add_prompt_part("You are a helpful assistant.");
    ctx.add_prompt_part("Always be concise.");
    ctx.set_metadata("language", "en".to_string());

    let prompt = ctx.build_session_context_prompt();
    assert!(prompt.contains("telegram"));
    assert!(prompt.contains("user1"));
    assert!(prompt.contains("helpful assistant"));
    assert!(prompt.contains("concise"));
    assert!(prompt.contains("language: en"));
}

#[tokio::test]
async fn session_manager_reset_snapshots_and_policy_reset() {
    let manager = SessionManager::new(SessionConfig::default());
    let session = manager
        .get_or_create_session("telegram", "chat-reset-id", "user1")
        .await;
    let sid = manager.compose_session_key(&session.platform, &session.chat_id, &session.user_id);
    manager.add_message(&sid, Message::user("hello")).await;

    let (old_session, new_session) = manager
        .reset_session_with_snapshots(&sid)
        .await
        .expect("session should reset");
    assert_eq!(old_session.id, session.id);
    assert_ne!(new_session.id, old_session.id);
    assert!(new_session.messages.is_empty());

    manager.add_message(&sid, Message::user("again")).await;
    manager.reset_session(&sid).await;
    assert!(manager.get_messages(&sid).await.is_empty());

    let idle_mgr = SessionManager::new(SessionConfig {
        reset_policy: SessionResetPolicy::Idle { timeout_minutes: 0 },
        ..SessionConfig::default()
    });
    let created = idle_mgr
        .admit_session("telegram", "policy", "user1", None)
        .await
        .expect("admit created");
    assert!(matches!(created.transition, SessionTransition::Created));
    idle_mgr
        .add_message("telegram:policy", Message::user("old message"))
        .await;
    let reset = idle_mgr
        .admit_session("telegram", "policy", "user1", None)
        .await
        .expect("admit policy reset");
    assert!(matches!(
        reset.transition,
        SessionTransition::PolicyReset(ref previous)
            if previous.id == created.session.id && previous.messages.len() == 1
    ));
    assert_eq!(reset.session.id, created.session.id);
    assert!(reset.session.messages.is_empty());
}

#[tokio::test]
async fn session_manager_sets_clears_and_copies_title_metadata() {
    let manager = SessionManager::new(SessionConfig::default());
    let session = manager
        .get_or_create_session("telegram", "chat-title", "user1")
        .await;
    let sid = manager.compose_session_key(&session.platform, &session.chat_id, &session.user_id);

    let title = manager
        .set_title(&sid, "  Release readiness  ")
        .await
        .expect("session exists");
    assert_eq!(title, "Release readiness");
    assert_eq!(
        manager.get_title(&sid).await.as_deref(),
        Some("Release readiness")
    );
    let ctx = manager
        .build_session_context(&sid)
        .await
        .expect("session context");
    assert_eq!(
        ctx.metadata.get("title").map(String::as_str),
        Some("Release readiness")
    );
    assert!(
        manager
            .replace_messages_and_title(
                &sid,
                vec![Message::user("hello")],
                Some("Copied title".to_string()),
            )
            .await
    );
    assert_eq!(
        manager.get_messages(&sid).await,
        vec![Message::user("hello")]
    );
    assert_eq!(
        manager.get_title(&sid).await.as_deref(),
        Some("Copied title")
    );
    assert!(manager.set_title(&sid, "   ").await.is_none());
    assert!(manager.get_title(&sid).await.is_none());
}

#[tokio::test]
async fn session_manager_searches_titles_ids_and_keys_without_cross_user_leakage() {
    let manager = SessionManager::new(SessionConfig::default());
    let target = manager
        .get_or_create_session("telegram", "chat-target", "user1")
        .await;
    let target_key =
        manager.compose_session_key(&target.platform, &target.chat_id, &target.user_id);
    manager
        .set_title(&target_key, "AN-94 Prestige Barrel Build #2")
        .await;
    manager
        .get_or_create_session("telegram", "chat-other", "user2")
        .await;
    let other_key = manager.compose_session_key("telegram", "chat-other", "user2");
    manager.set_title(&other_key, "AN-94 other user").await;

    let by_title = manager.search_user_sessions("user1", "an94", 10).await;
    assert_eq!(by_title.len(), 1);
    assert_eq!(by_title[0].chat_id, "chat-target");

    let by_id = manager.search_user_sessions("user1", &target.id, 10).await;
    assert_eq!(by_id.len(), 1);
    assert_eq!(by_id[0].id, target.id);

    let by_key = manager
        .search_user_sessions("user1", "telegram:chat-target", 10)
        .await;
    assert_eq!(by_key.len(), 1);
    assert!(manager
        .search_user_sessions("user1", "other user", 10)
        .await
        .is_empty());
}

#[tokio::test]
async fn expire_snapshots_and_slack_keys_clean_user_index() {
    let manager = SessionManager::new(SessionConfig {
        reset_policy: SessionResetPolicy::Idle { timeout_minutes: 0 },
        ..SessionConfig::default()
    });
    assert_eq!(
        manager.compose_session_key("slack", "C123ABC", "U999"),
        "slack:C123ABC:U999"
    );
    assert_eq!(
        manager.compose_session_key("slack", "G123ABC", "U999"),
        "slack:G123ABC:U999"
    );
    assert_eq!(
        manager.compose_session_key("slack", "D123ABC", "U999"),
        "slack:D123ABC"
    );

    let session = manager
        .get_or_create_session("telegram", "chat-expire", "user1")
        .await;
    let sid = manager.compose_session_key(&session.platform, &session.chat_id, &session.user_id);
    let expired = manager.expire_idle_session_snapshots().await;
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0].0, sid);
    assert_eq!(expired[0].1.id, session.id);
    assert!(manager.get_session(&sid).await.is_none());
    assert!(manager.get_user_sessions("user1").await.is_empty());

    let ctx = SessionContext::new(&session);
    assert!(!ctx
        .build_session_context_prompt()
        .contains("[Context metadata]"));
    let mut guard = SessionBoundary::new(None);
    guard.wait_for_slot().await.expect("none browser wait");
}

#[tokio::test]
async fn conversation_spend_persists_until_command_or_idle_reset() {
    let spend_mgr = SessionManager::new(SessionConfig::default());
    let admit = || spend_mgr.admit_session("telegram", "spend", "user1", None);
    admit()
        .await
        .expect("admit spend")
        .generation
        .add_spent_usd(0.4);
    assert_eq!(admit().await.expect("re-admit").generation.spent_usd(), 0.4);
    spend_mgr
        .reset_session_for_command("telegram", "spend", "user1", None)
        .await
        .expect("reset spend");
    assert_eq!(
        admit().await.expect("after reset").generation.spent_usd(),
        0.0
    );

    let idle_mgr = SessionManager::new(SessionConfig {
        reset_policy: SessionResetPolicy::Idle { timeout_minutes: 0 },
        ..SessionConfig::default()
    });
    idle_mgr
        .admit_session("telegram", "idle-spend", "user1", None)
        .await
        .expect("admit idle spend")
        .generation
        .add_spent_usd(0.4);
    let reset = idle_mgr
        .admit_session("telegram", "idle-spend", "user1", None)
        .await
        .expect("idle reset spend");
    assert!(matches!(
        reset.transition,
        SessionTransition::PolicyReset(_)
    ));
    assert_eq!(reset.generation.spent_usd(), 0.0);
}

#[test]
fn infer_session_type_requires_group_prefix_boundary_or_suffix() {
    for chat_id in [
        "-1001234567",
        "120363012345@g.us",
        "group",
        "group1",
        "group:ops",
        "group_eng",
        "group-alerts",
        "group/team",
        "GROUP:42",
        "  group.1  ",
    ] {
        assert_eq!(
            SessionManager::infer_session_type(chat_id),
            SessionType::Group,
            "expected group for {chat_id:?}"
        );
    }
    for chat_id in [
        "my-group-project",
        "workgroup",
        "alice_group",
        "grouped",
        "subgrouping",
        "group\u{00e9}",
        "dm-12345",
        "grou",
        "",
    ] {
        assert_eq!(
            SessionManager::infer_session_type(chat_id),
            SessionType::Dm,
            "expected dm for {chat_id:?}"
        );
    }
}

#[test]
fn compose_session_key_only_isolates_real_groups_per_user() {
    let mgr = SessionManager::with_group_isolation(SessionConfig::default(), true);
    assert_eq!(
        mgr.compose_session_key("webhook", "my-group-project", "alice"),
        "webhook:my-group-project"
    );
    assert_eq!(
        mgr.compose_session_key("webhook", "group:ops", "alice"),
        "webhook:group:ops:alice"
    );
    assert_eq!(
        mgr.compose_session_key("telegram", "-100123", "alice"),
        "telegram:-100123:alice"
    );
}
