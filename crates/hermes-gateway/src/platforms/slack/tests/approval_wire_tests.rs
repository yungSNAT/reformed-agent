use std::time::Duration;

use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::tests::{build_callback_json, sample_request};
use super::*;
use crate::adapter::AdapterProxyConfig;
use crate::platforms::slack::{
    SlackConfig, SlackSenderAllowlist, SlackThreadContextOptions, SocketModeAction,
    SocketModeEnvelope, SocketModeSession,
};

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
    .expect("slack adapter");
    adapter.api_base = api_base;
    adapter.client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("no-proxy client");
    adapter
}

async fn mount_approval_post_and_update(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .and(header("authorization", "Bearer xoxb-test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "channel": "C_APPROVE",
            "ts": "1700.500",
            "message": { "thread_ts": "1700.100" }
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/chat.update"))
        .and(body_json(serde_json::json!({
            "channel": "C_APPROVE",
            "ts": "1700.500",
            "text": "Approved by &lt;@U_OP&gt;",
            "blocks": []
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true
        })))
        .expect(1)
        .mount(server)
        .await;
}

fn spawn_gateway_approval_guard(
    session: &'static str,
) -> (
    std::thread::JoinHandle<approval::CommandGuardResult>,
    GatewayApprovalRequest,
) {
    approval::clear_session(session);
    let (tx, rx) = std::sync::mpsc::channel();
    approval::register_gateway_notify(session, move |request| {
        tx.send(request).expect("send approval request");
    });
    let guard = std::thread::spawn(move || {
        approval::check_all_command_guards_with_context(
            "rm -rf /tmp/slack-approval-e2e",
            "local",
            approval::CommandGuardContext {
                gateway: true,
                ask: true,
                session_key: Some(session.to_owned()),
                gateway_approval_timeout: Duration::from_secs(10),
                tirith_result: Ok(Some(approval::TirithResult::allow())),
                ..approval::CommandGuardContext::default()
            },
            None,
        )
        .expect("approval guard")
    });
    let pending = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("pending gateway approval");
    (guard, pending)
}

async fn extract_first_button_value(server: &MockServer) -> String {
    let body: serde_json::Value = server
        .received_requests()
        .await
        .expect("requests")
        .first()
        .expect("postMessage")
        .body_json()
        .expect("json body");
    assert_eq!(body["parse"], "none");
    assert_eq!(body["unfurl_links"], false);
    assert_eq!(body["unfurl_media"], false);
    let actions = body["blocks"]
        .as_array()
        .expect("blocks")
        .iter()
        .find(|b| b["type"] == "actions")
        .expect("actions");
    actions["elements"][0]["value"]
        .as_str()
        .expect("button value")
        .to_owned()
}

fn approval_cb(actor: &str, value: &str) -> InteractivePayload {
    build_callback_json(
        SlackApprovalChoice::Once.action_id(),
        value,
        actor,
        "C_APPROVE",
        "1700.500",
        Some("1700.100"),
        None,
    )
}

#[tokio::test]
async fn send_handle_and_retire_approval_card_end_to_end() {
    let server = MockServer::start().await;
    mount_approval_post_and_update(&server).await;

    let session = "slack-approval-e2e";
    let (guard, pending) = spawn_gateway_approval_guard(session);
    let adapter = test_adapter(server.uri());
    let store = SlackApprovalCardStore::new();
    let target = SlackApprovalTarget::new("C_APPROVE", "U_OP").with_thread_ts("1700.100");
    let opts = SlackApprovalCardOptions::default();
    let sent = adapter
        .send_approval_card(&store, &target, &pending, &opts, 1_000)
        .await
        .expect("send approval card");
    assert_eq!(sent.message_ts, "1700.500");

    let once_val = extract_first_button_value(&server).await;
    assert_eq!(
        store
            .handle_interaction(&approval_cb("U_OTHER", &once_val), 2_000)
            .expect("handle"),
        SlackApprovalInteractionOutcome::Rejected(SlackApprovalRejection::UnauthorizedActor)
    );
    assert!(matches!(
        store
            .handle_interaction(&approval_cb("U_OP", &once_val), 2_000)
            .expect("handle ok"),
        SlackApprovalInteractionOutcome::Resolved {
            resolved_count: 1,
            ..
        }
    ));
    let result = guard.join().expect("guard join");
    assert!(result.approved && result.user_approved);
    adapter
        .retire_approval_card("C_APPROVE", "1700.500", "Approved by <@U_OP>")
        .await
        .expect("retire card");
    assert!(adapter
        .retire_approval_card(" ", "1700.500", "x")
        .await
        .is_err());
    assert!(adapter
        .retire_approval_card("C_APPROVE", " ", "x")
        .await
        .is_err());
    approval::unregister_gateway_notify(session);
    approval::clear_session(session);
}

#[test]
fn interactive_approvals_acknowledge_but_reject_incomplete_button_values() {
    let store = SlackApprovalCardStore::new();
    let mut session = SocketModeSession::new();
    for (id, value) in [("first", ":secret"), ("second", "prompt:")] {
        let envelope = SocketModeEnvelope {
            envelope_type: "interactive".into(),
            envelope_id: Some(id.into()),
            payload: Some(serde_json::to_value(approval_cb("U_OP", value)).unwrap()),
        };
        let SocketModeAction::InteractiveEvent(payload) = session.handle_envelope(&envelope) else {
            panic!("expected an interactive approval");
        };
        assert_eq!(
            store.verify_interaction(&payload, 0).unwrap(),
            SlackApprovalVerification::Rejected(SlackApprovalRejection::InvalidPayload),
        );
    }
    assert_eq!(session.envelopes_acked(), 2);
}

#[test]
fn malformed_controls_still_receive_one_acknowledgement_each() {
    let mut session = SocketModeSession::new();
    for kind in ["interactive", "slash_commands"] {
        let envelope = SocketModeEnvelope {
            envelope_type: kind.into(),
            envelope_id: Some(kind.into()),
            payload: None,
        };
        assert_eq!(session.handle_envelope(&envelope), SocketModeAction::Ack);
    }
    assert_eq!(session.envelopes_acked(), 2);
}

#[tokio::test]
async fn send_approval_card_rejects_mismatched_slack_receipt_metadata() {
    for response in [
        serde_json::json!({ "ok": true, "ts": "1.1", "message": { "thread_ts": "1.0" } }),
        serde_json::json!({ "ok": true, "channel": "C_WRONG", "ts": "1.1" }),
        serde_json::json!({ "ok": true, "channel": "C1", "ts": "1.1" }),
        serde_json::json!({ "ok": true, "channel": "C1", "ts": "1.1", "message": { "thread_ts": "9.9" } }),
        serde_json::json!({ "ok": true, "channel": "C1", "ts": "1.1", "message": { "thread_ts": "1.0" } }),
        serde_json::json!({ "ok": true, "channel": "C1", "ts": "1.1", "message": { "thread_ts": "1.0", "bot_id": 123 } }),
        serde_json::json!({ "ok": true, "channel": "C1", "ts": "1.1", "message": { "thread_ts": "1.0", "bot_id": "   " } }),
        serde_json::json!({ "ok": true, "channel": "C1", "ts": "1.1", "message": { "thread_ts": "1.0", "bot_id": "B_WRONG" } }),
        serde_json::json!({ "ok": true, "channel": "C1", "message": { "thread_ts": "1.0", "bot_id": "B_EXPECTED" } }),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat.postMessage"))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .mount(&server)
            .await;
        let adapter = test_adapter(server.uri());
        let store = SlackApprovalCardStore::new();
        let req = sample_request("s1", "r1", "echo ok");
        let target = SlackApprovalTarget::new("C1", "U1")
            .with_thread_ts("1.0")
            .with_expected_bot_id("B_EXPECTED");
        assert!(adapter
            .send_approval_card(
                &store,
                &target,
                &req,
                &SlackApprovalCardOptions::default(),
                0
            )
            .await
            .is_err());
        assert_eq!(store.pending_count().expect("count"), 0);
    }
}

#[tokio::test]
async fn send_approval_card_binds_response_bot_id_and_rejects_non_null_root_thread_ts() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "channel": "C1", "ts": "2.1", "message": { "bot_id": "B_AUTO" }
        })))
        .mount(&server)
        .await;
    let adapter = test_adapter(server.uri());
    let store = SlackApprovalCardStore::new();
    let req = sample_request("s1", "r1", "echo ok");
    let target = SlackApprovalTarget::new("C1", "U1");
    let sent = adapter
        .send_approval_card(
            &store,
            &target,
            &req,
            &SlackApprovalCardOptions::default(),
            0,
        )
        .await
        .expect("send binds bot_id");
    assert_eq!(sent.message_ts, "2.1");
    let val = extract_first_button_value(&server).await;
    let wrong_bot = build_callback_json(
        SlackApprovalChoice::Once.action_id(),
        &val,
        "U1",
        "C1",
        "2.1",
        None,
        Some("B_OTHER"),
    );
    assert_eq!(
        store.verify_interaction(&wrong_bot, 1).expect("verify"),
        SlackApprovalVerification::Rejected(SlackApprovalRejection::BotMismatch)
    );
}

#[tokio::test]
async fn send_approval_card_rejects_non_null_root_thread_ts() {
    let store = SlackApprovalCardStore::new();
    let req = sample_request("s1", "r1", "echo ok");
    let target = SlackApprovalTarget::new("C1", "U1");
    let bad_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "channel": "C1", "ts": "2.2", "message": { "thread_ts": 123 }
        })))
        .mount(&bad_server)
        .await;
    assert!(test_adapter(bad_server.uri())
        .send_approval_card(
            &store,
            &target,
            &req,
            &SlackApprovalCardOptions::default(),
            0
        )
        .await
        .is_err());
    let bad_bot = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "channel": "C1", "ts": "2.3", "message": { "bot_id": "  " }
        })))
        .mount(&bad_bot)
        .await;
    assert!(test_adapter(bad_bot.uri())
        .send_approval_card(
            &store,
            &target,
            &req,
            &SlackApprovalCardOptions::default(),
            0
        )
        .await
        .is_err());
}

#[test]
fn register_validates_card_invariants_and_replaces_duplicate_without_eviction() {
    let store = SlackApprovalCardStore::with_max_pending(2);
    let req = sample_request("s1", "r1", "echo ok");
    let target = SlackApprovalTarget::new("C1", "U1");
    let c1 = render_slack_approval_card(&req, &SlackApprovalCardOptions::default());
    let c2 = render_slack_approval_card(&req, &SlackApprovalCardOptions::default());
    store.register(&c1, &target, "1.1", &req, 0).expect("c1");
    store.register(&c2, &target, "1.2", &req, 0).expect("c2");
    store.register(&c1, &target, "1.3", &req, 10).expect("dup");
    assert_eq!(store.pending_count().expect("count"), 2);
    let tok2 = c2.button_tokens.get(&SlackApprovalChoice::Once).expect("t");
    let cb2 = build_callback_json(
        SlackApprovalChoice::Once.action_id(),
        &format!("{}:{tok2}", c2.prompt_id),
        "U1",
        "C1",
        "1.2",
        None,
        None,
    );
    assert!(matches!(
        store.verify_interaction(&cb2, 10).expect("c2 intact"),
        SlackApprovalVerification::Verified(_)
    ));
}

#[test]
fn register_rejects_invalid_card_invariants_and_blank_request_ids() {
    let store = SlackApprovalCardStore::new();
    let req = sample_request("s1", "r1", "echo ok");
    let target = SlackApprovalTarget::new("C1", "U1");
    let c1 = render_slack_approval_card(&req, &SlackApprovalCardOptions::default());
    let mut bad_colon = c1.clone();
    bad_colon.prompt_id = "bad:id".into();
    let mut bad_tokens = c1.clone();
    bad_tokens.button_tokens.clear();
    let mut bad_colon_tok = c1.clone();
    bad_colon_tok
        .button_tokens
        .insert(SlackApprovalChoice::Once, "tok:bad".into());
    let mut bad_ws_tok = c1.clone();
    bad_ws_tok
        .button_tokens
        .insert(SlackApprovalChoice::Once, " tok ".into());
    let mut no_deny = c1.clone();
    no_deny.offered_choices.remove(&SlackApprovalChoice::Deny);
    no_deny.button_tokens.remove(&SlackApprovalChoice::Deny);
    let mut bad_deny_only = c1.clone();
    bad_deny_only.render_mode = SlackApprovalRenderMode::DenyOnlyTruncated { total_chars: 10 };
    for invalid in [
        bad_colon,
        bad_tokens,
        bad_colon_tok,
        bad_ws_tok,
        no_deny,
        bad_deny_only,
    ] {
        assert!(store.register(&invalid, &target, "1.4", &req, 0).is_err());
    }
    for bad_req in [
        sample_request(" ", "r1", "echo ok"),
        sample_request("s1", " ", "echo ok"),
    ] {
        assert!(store.register(&c1, &target, "1.4", &bad_req, 0).is_err());
    }
}

#[tokio::test]
async fn send_approval_card_rejects_blank_request_and_non_object_message_before_binding() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat.postMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true, "channel": "C1", "ts": "2.4", "message": "not-an-object"
        })))
        .mount(&server)
        .await;
    let adapter = test_adapter(server.uri());
    let store = SlackApprovalCardStore::new();
    let target = SlackApprovalTarget::new("C1", "U1");
    let blank_req = sample_request(" ", "r1", "echo ok");
    assert!(adapter
        .send_approval_card(
            &store,
            &target,
            &blank_req,
            &SlackApprovalCardOptions::default(),
            0
        )
        .await
        .is_err());
    assert!(server.received_requests().await.expect("reqs").is_empty());
    let req = sample_request("s1", "r1", "echo ok");
    assert!(adapter
        .send_approval_card(
            &store,
            &target,
            &req,
            &SlackApprovalCardOptions::default(),
            0
        )
        .await
        .is_err());
}

#[tokio::test]
async fn fetch_thread_context_rejects_repeated_cursor_and_bad_metadata_and_redacts_url() {
    let allowlist = SlackSenderAllowlist::from_user_ids(["U_OWNER"]);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/conversations.replies"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "messages": [{"ts": "10.000", "user": "U_OWNER", "text": "Start"}],
            "response_metadata": { "next_cursor": "stuck-cursor" }
        })))
        .mount(&server)
        .await;
    let err = test_adapter(server.uri())
        .fetch_thread_context(
            "C1",
            "10.000",
            "10.005",
            &allowlist,
            &SlackThreadContextOptions::default(),
        )
        .await
        .expect_err("repeated cursor must fail fast");
    assert!(err.to_string().contains("repeated cursor"), "{err}");
    assert_eq!(server.received_requests().await.expect("reqs").len(), 2);

    let opts = SlackThreadContextOptions::default();
    for body in [
        serde_json::json!({ "ok": true, "messages": [], "response_metadata": "not-an-object" }),
        serde_json::json!({ "ok": true, "messages": [], "has_more": "true" }),
    ] {
        let bad_meta = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/conversations.replies"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&bad_meta)
            .await;
        let res = test_adapter(bad_meta.uri())
            .fetch_thread_context("C1", "10.000", "10.005", &allowlist, &opts)
            .await;
        assert!(res.is_err());
    }
    let err = test_adapter("http://127.0.0.1:1/secret-path".into())
        .fetch_thread_context("C1", "10.000", "10.005", &allowlist, &opts)
        .await
        .expect_err("unreachable endpoint must fail");
    assert!(!err.to_string().contains("secret-path"), "{err}");
}
