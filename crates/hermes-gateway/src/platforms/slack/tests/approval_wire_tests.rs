// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::time::Duration;

use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::tests::{build_callback_json, sample_request};
use super::*;
use crate::adapter::AdapterProxyConfig;
use crate::platforms::slack::{
    SlackConfig, SocketModeAction, SocketModeEnvelope, SocketModeSession,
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
        serde_json::json!({ "ok": true, "channel": "C_WRONG", "ts": "1.1" }),
        serde_json::json!({ "ok": true, "channel": "C1", "ts": "1.1", "message": { "thread_ts": "9.9" } }),
        serde_json::json!({ "ok": true, "channel": "C1" }),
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
        let target = SlackApprovalTarget::new("C1", "U1").with_thread_ts("1.0");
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
