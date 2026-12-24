use std::sync::Arc;

use super::*;
use crate::platforms::slack::{SocketModeAction, SocketModeEnvelope, SocketModeSession};

pub(super) fn sample_request(
    session_key: &str,
    request_id: &str,
    command: &str,
) -> GatewayApprovalRequest {
    GatewayApprovalRequest {
        request_id: request_id.to_owned(),
        session_key: session_key.to_owned(),
        command: command.to_owned(),
        description: "Test approval".to_owned(),
        pattern_key: "test".to_owned(),
        pattern_keys: vec!["test".to_owned()],
        allow_permanent: true,
    }
}

pub(super) fn build_callback_json(
    action_id: &str,
    value: &str,
    user_id: &str,
    channel_id: &str,
    message_ts: &str,
    thread_ts: Option<&str>,
    bot_id: Option<&str>,
) -> InteractivePayload {
    let mut message = serde_json::json!({ "ts": message_ts });
    let mut container = serde_json::json!({
        "type": "message",
        "message_ts": message_ts,
        "channel_id": channel_id,
    });
    if let Some(thread) = thread_ts {
        message["thread_ts"] = serde_json::json!(thread);
        container["thread_ts"] = serde_json::json!(thread);
    }
    if let Some(bot) = bot_id {
        message["bot_id"] = serde_json::json!(bot);
    }
    let env = SocketModeEnvelope {
        envelope_type: "interactive".into(),
        envelope_id: Some("env-1".into()),
        payload: Some(serde_json::json!({
            "type": "block_actions",
            "user": { "id": user_id },
            "channel": { "id": channel_id },
            "message": message,
            "container": container,
            "response_url": "https://hooks.slack.test/actions/1",
            "actions": [{ "action_id": action_id, "type": "button", "value": value }],
        })),
    };
    let mut session = SocketModeSession::new();
    match session.handle_envelope(&env) {
        SocketModeAction::InteractiveEvent(payload) => payload,
        other => panic!("expected InteractiveEvent, got {other:?}"),
    }
}

#[test]
fn valid_callback_verifies_once_and_rejects_replay() {
    let store = SlackApprovalCardStore::default();
    let req = sample_request("slack:C1:U_OP", "req-1", "rm -rf /tmp/demo");
    let card = render_slack_approval_card(&req, &SlackApprovalCardOptions::default());
    let target = SlackApprovalTarget::new("C1", "U_OP")
        .with_thread_ts("1700.001")
        .with_authorized_actor("U_BACKUP")
        .with_authorized_actor("   ")
        .with_expected_bot_id("B_SELF")
        .with_ttl_ms(60_000);
    store
        .register(&card, &target, "1700.002", &req, 1_000)
        .expect("register card");
    let secret = card
        .button_tokens
        .get(&SlackApprovalChoice::Once)
        .expect("once token");
    let payload = build_callback_json(
        SlackApprovalChoice::Once.action_id(),
        &format!("{}:{secret}", card.prompt_id),
        "U_BACKUP",
        "C1",
        "1700.002",
        Some("1700.001"),
        Some("B_SELF"),
    );

    let verified = store.verify_interaction(&payload, 60_999).expect("verify");
    assert_eq!(
        verified,
        SlackApprovalVerification::Verified(SlackVerifiedApprovalAction {
            prompt_id: card.prompt_id.clone(),
            session_key: "slack:C1:U_OP".to_owned(),
            request_id: "req-1".to_owned(),
            choice: ApprovalChoice::Once,
            actor_id: "U_BACKUP".to_owned(),
            channel_id: "C1".to_owned(),
            thread_ts: Some("1700.001".to_owned()),
            message_ts: "1700.002".to_owned(),
        })
    );
    assert_eq!(store.pending_count().expect("count"), 0);
    assert_eq!(
        store.verify_interaction(&payload, 60_999).expect("replay"),
        SlackApprovalVerification::Rejected(SlackApprovalRejection::UnknownOrReplayedPrompt)
    );
}

fn registered_deny_only_card() -> (SlackApprovalCardStore, SlackApprovalCard, String) {
    let store = SlackApprovalCardStore::new();
    let req = sample_request("slack:C1:U_OP", "req-deny", "echo ```breakout```");
    let card = render_slack_approval_card(&req, &SlackApprovalCardOptions::default());
    assert!(card.is_deny_only());
    let target = SlackApprovalTarget::new("C1", "U_OP")
        .with_thread_ts("1700.001")
        .with_expected_bot_id("B_SELF")
        .with_ttl_ms(60_000);
    store
        .register(&card, &target, "1700.002", &req, 1_000)
        .expect("register deny-only");
    let secret = card
        .button_tokens
        .get(&SlackApprovalChoice::Deny)
        .expect("deny secret");
    let deny_val = format!("{}:{secret}", card.prompt_id);
    (store, card, deny_val)
}

fn deny_card_cb(action_id: &str, value: &str) -> InteractivePayload {
    build_callback_json(
        action_id,
        value,
        "U_OP",
        "C1",
        "1700.002",
        Some("1700.001"),
        Some("B_SELF"),
    )
}

#[test]
fn forged_approve_and_bad_tokens_on_deny_only_card_are_rejected() {
    let (store, card, deny_val) = registered_deny_only_card();
    let deny = SlackApprovalChoice::Deny.action_id();
    let once = SlackApprovalChoice::Once.action_id();
    let same_len_wrong = format!("{}:{}", card.prompt_id, "0".repeat(32));
    let short_wrong = format!("{}:short", card.prompt_id);

    for (cb, expected) in [
        (
            deny_card_cb(once, &deny_val),
            SlackApprovalRejection::UnofferedChoice,
        ),
        (
            deny_card_cb(deny, &same_len_wrong),
            SlackApprovalRejection::InvalidToken,
        ),
        (
            deny_card_cb(deny, &short_wrong),
            SlackApprovalRejection::InvalidToken,
        ),
    ] {
        assert_eq!(
            store.verify_interaction(&cb, 2_000).expect("verify"),
            SlackApprovalVerification::Rejected(expected)
        );
        assert_eq!(store.pending_count().expect("count"), 1);
    }

    let valid = deny_card_cb(deny, &deny_val);
    assert!(matches!(
        store.verify_interaction(&valid, 2_000).expect("verify"),
        SlackApprovalVerification::Verified(action) if action.choice == ApprovalChoice::Deny
    ));
}

fn assert_binding_rejection(
    store: &SlackApprovalCardStore,
    cb: &InteractivePayload,
    expected: SlackApprovalRejection,
) {
    assert_eq!(
        store.verify_interaction(cb, 2_000).expect("verify"),
        SlackApprovalVerification::Rejected(expected)
    );
    assert_eq!(store.pending_count().expect("count"), 1);
}

#[test]
fn unauthorized_actor_channel_and_bot_mismatches_leave_prompt_pending() {
    let (store, _card, val) = registered_deny_only_card();
    let deny = SlackApprovalChoice::Deny.action_id();
    let wrong_actor = build_callback_json(
        deny,
        &val,
        "U_INTRUDER",
        "C1",
        "1700.002",
        Some("1700.001"),
        Some("B_SELF"),
    );
    let wrong_channel = build_callback_json(
        deny,
        &val,
        "U_OP",
        "C_OTHER",
        "1700.002",
        Some("1700.001"),
        Some("B_SELF"),
    );
    let wrong_bot = build_callback_json(
        deny,
        &val,
        "U_OP",
        "C1",
        "1700.002",
        Some("1700.001"),
        Some("B_OTHER"),
    );

    assert_binding_rejection(
        &store,
        &wrong_actor,
        SlackApprovalRejection::UnauthorizedActor,
    );
    assert_binding_rejection(
        &store,
        &wrong_channel,
        SlackApprovalRejection::ChannelMismatch,
    );
    assert_binding_rejection(&store, &wrong_bot, SlackApprovalRejection::BotMismatch);
}

#[test]
fn cross_thread_and_message_ts_mismatches_leave_prompt_pending() {
    let (store, _card, val) = registered_deny_only_card();
    let deny = SlackApprovalChoice::Deny.action_id();
    let wrong_thread = build_callback_json(
        deny,
        &val,
        "U_OP",
        "C1",
        "1700.002",
        Some("1700.999"),
        Some("B_SELF"),
    );
    let missing_thread =
        build_callback_json(deny, &val, "U_OP", "C1", "1700.002", None, Some("B_SELF"));
    let wrong_ts = build_callback_json(
        deny,
        &val,
        "U_OP",
        "C1",
        "1700.888",
        Some("1700.001"),
        Some("B_SELF"),
    );

    assert_binding_rejection(
        &store,
        &wrong_thread,
        SlackApprovalRejection::ThreadMismatch,
    );
    assert_binding_rejection(
        &store,
        &missing_thread,
        SlackApprovalRejection::ThreadMismatch,
    );
    assert_binding_rejection(&store, &wrong_ts, SlackApprovalRejection::MessageTsMismatch);
}

#[test]
fn malformed_and_non_approval_payloads_are_rejected() {
    let store = SlackApprovalCardStore::new();
    let base = build_callback_json(
        SlackApprovalChoice::Once.action_id(),
        "pid:sec",
        "U1",
        "C1",
        "1.1",
        Some("1.0"),
        None,
    );

    let mut wrong_type = base.clone();
    wrong_type.payload_type = "view_submission".into();
    let mut other_action = base.clone();
    other_action.actions[0].action_id = Some("feedback_yes".into());
    let mut unknown_choice = base.clone();
    unknown_choice.actions[0].action_id = Some("hermes_approval:sudo".into());
    let mut no_actions = base.clone();
    no_actions.actions.clear();
    let mut bad_value = base.clone();
    bad_value.actions[0].value = Some("no-colon".into());
    let mut bad_msg_type = base.clone();
    bad_msg_type.message = Some(serde_json::json!({ "ts": "1.1", "thread_ts": 42 }));
    let mut empty_msg_thread = base;
    empty_msg_thread.message = Some(serde_json::json!({ "ts": "1.1", "thread_ts": "  " }));

    for (payload, expected) in [
        (wrong_type, SlackApprovalRejection::NotApprovalAction),
        (other_action, SlackApprovalRejection::NotApprovalAction),
        (unknown_choice, SlackApprovalRejection::UnofferedChoice),
        (no_actions, SlackApprovalRejection::InvalidPayload),
        (bad_value, SlackApprovalRejection::InvalidPayload),
        (bad_msg_type, SlackApprovalRejection::InvalidPayload),
        (empty_msg_thread, SlackApprovalRejection::InvalidPayload),
    ] {
        assert_eq!(
            store.verify_interaction(&payload, 0).expect("verify"),
            SlackApprovalVerification::Rejected(expected)
        );
    }
}

#[test]
fn container_mismatches_are_rejected() {
    let store = SlackApprovalCardStore::new();
    let base = build_callback_json(
        SlackApprovalChoice::Once.action_id(),
        "pid:sec",
        "U1",
        "C1",
        "1.1",
        Some("1.0"),
        None,
    );
    let mut missing = base.clone();
    missing.container = None;
    let mut wrong_ts = base.clone();
    wrong_ts.container = Some(serde_json::json!({
        "message_ts": "9.9", "channel_id": "C1", "thread_ts": "1.0"
    }));
    let mut wrong_channel = base.clone();
    wrong_channel.container = Some(serde_json::json!({
        "message_ts": "1.1", "channel_id": "C_OTHER", "thread_ts": "1.0"
    }));
    let mut wrong_thread = base.clone();
    wrong_thread.container = Some(serde_json::json!({
        "message_ts": "1.1", "channel_id": "C1", "thread_ts": "9.9"
    }));
    let mut missing_thread = base.clone();
    missing_thread.container = Some(serde_json::json!({
        "message_ts": "1.1", "channel_id": "C1"
    }));
    let mut bad_thread_type = base;
    bad_thread_type.container = Some(serde_json::json!({
        "message_ts": "1.1", "channel_id": "C1", "thread_ts": 123
    }));

    for payload in [
        missing,
        wrong_ts,
        wrong_channel,
        wrong_thread,
        missing_thread,
        bad_thread_type,
    ] {
        assert_eq!(
            store.verify_interaction(&payload, 0).expect("verify"),
            SlackApprovalVerification::Rejected(SlackApprovalRejection::ContainerMismatch)
        );
    }
}

fn register_simple(
    store: &SlackApprovalCardStore,
    id: &str,
    ts: &str,
    ttl_ms: i64,
    now_ms: i64,
) -> SlackApprovalCard {
    let req = sample_request(id, id, "echo ok");
    let card = render_slack_approval_card(&req, &SlackApprovalCardOptions::default());
    let target = SlackApprovalTarget::new("C1", "U1").with_ttl_ms(ttl_ms);
    store
        .register(&card, &target, ts, &req, now_ms)
        .expect("register");
    card
}

#[test]
fn registration_removes_a_default_prompt_at_exactly_five_minutes() {
    let store = SlackApprovalCardStore::new();
    let req = sample_request("first", "first", "echo ok");
    let card = render_slack_approval_card(&req, &SlackApprovalCardOptions::default());
    let target = SlackApprovalTarget::new("C1", "U1");
    store.register(&card, &target, "1.1", &req, 100).unwrap();
    assert_eq!(store.prune_expired(300_099).unwrap(), 0);
    assert_eq!(store.pending_count().unwrap(), 1);

    let second = register_simple(&store, "second", "1.2", 100, 300_100);
    assert_eq!(store.pending_count().unwrap(), 1);
    assert!(store
        .lock_entries()
        .unwrap()
        .contains_key(&second.prompt_id));
    assert_eq!(store.prune_expired(300_199).unwrap(), 0);
    assert_eq!(store.prune_expired(300_200).unwrap(), 1);
}

#[test]
fn expiry_eviction_and_pruning_enforce_bounds() {
    let store = SlackApprovalCardStore::with_max_pending(2);
    let _c1 = register_simple(&store, "r1", "1.1", 10, 100);
    let c2 = register_simple(&store, "r2", "1.2", 50, 100);
    let _c3 = register_simple(&store, "r3", "1.3", 100, 100);
    assert_eq!(store.prune_expired(149).expect("both still live"), 0);
    assert_eq!(store.pending_count().expect("count"), 2);

    let sec2 = c2
        .button_tokens
        .get(&SlackApprovalChoice::Once)
        .expect("tok2");
    let expired = build_callback_json(
        SlackApprovalChoice::Once.action_id(),
        &format!("{}:{sec2}", c2.prompt_id),
        "U1",
        "C1",
        "1.2",
        None,
        None,
    );
    assert_eq!(
        store.verify_interaction(&expired, 150).expect("verify"),
        SlackApprovalVerification::Rejected(SlackApprovalRejection::ExpiredPrompt)
    );
    assert_eq!(store.prune_expired(200).expect("prune"), 1);
    assert_eq!(store.pending_count().expect("count"), 0);
}

#[test]
fn rejection_display_and_poisoned_lock_behave_safely() {
    for rejection in [
        SlackApprovalRejection::NotApprovalAction,
        SlackApprovalRejection::InvalidPayload,
        SlackApprovalRejection::ContainerMismatch,
        SlackApprovalRejection::BotMismatch,
        SlackApprovalRejection::UnknownOrReplayedPrompt,
        SlackApprovalRejection::ExpiredPrompt,
        SlackApprovalRejection::ChannelMismatch,
        SlackApprovalRejection::ThreadMismatch,
        SlackApprovalRejection::MessageTsMismatch,
        SlackApprovalRejection::UnauthorizedActor,
        SlackApprovalRejection::UnofferedChoice,
        SlackApprovalRejection::InvalidToken,
    ] {
        assert!(!rejection.to_string().is_empty());
    }

    let poisoned = Arc::new(SlackApprovalCardStore::new());
    let clone = Arc::clone(&poisoned);
    let _ = std::thread::spawn(move || {
        let _guard = clone.entries.lock().expect("lock");
        panic!("intentional poison test");
    })
    .join();
    assert!(poisoned.pending_count().is_err());
}

#[test]
fn target_validation_rejects_empty_actor_zero_ttl_and_blank_fields() {
    let store = SlackApprovalCardStore::new();
    let req = sample_request("s1", "r1", "echo 1");
    let card = render_slack_approval_card(&req, &SlackApprovalCardOptions::default());
    for target in [
        SlackApprovalTarget::new(" ", "U1"),
        SlackApprovalTarget::new("C1", " "),
        SlackApprovalTarget::new("C1", "*"),
        SlackApprovalTarget::new("C1", "U1").with_ttl_ms(0),
        SlackApprovalTarget::new("C1", "U1").with_ttl_ms(-1),
        SlackApprovalTarget::new("C1", "U1").with_thread_ts(" "),
        SlackApprovalTarget::new("C1", "U1").with_expected_bot_id(" "),
    ] {
        assert!(store.register(&card, &target, "1.1", &req, 0).is_err());
    }
    assert!(store
        .register(&card, &SlackApprovalTarget::new("C1", "U1"), " ", &req, 0)
        .is_err());
}
