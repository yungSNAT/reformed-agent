// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Answers to a waiting command through IPC: each confirms only the request it names, and a
//! gateway that stays silent holds nothing up.

use std::time::Duration;

use serde_json::json;
use tauri::Manager;
use tempfile::TempDir;

use crate::rpc::RpcClient;
use crate::rpc::RpcConfig;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::rpc::resolve_loopback_target;
use crate::state::AppState;

use super::recovery_tests::SEEDED_SESSION;
use super::recovery_tests::attached_app;
use super::tests::invoke_ok;
use super::tests::invoke_raw;

#[test]
fn a_silent_gateway_cannot_hold_the_next_card() {
    let home = TempDir::new().expect("profile");
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let app = attached_app(home.path(), &server);
    tauri::async_runtime::block_on(async {
        let target = resolve_loopback_target(&server.url).expect("loopback");
        let config = RpcConfig {
            request_timeout: Duration::from_millis(200),
            ..RpcConfig::default()
        };
        let (client, _events, _) = RpcClient::connect(&target, None, config)
            .await
            .expect("connect");
        app.state::<AppState>()
            .install_client(client, server.url.clone())
            .await;
        let answer = |id: &str| {
            super::answer_approval(
                app.app_handle().clone(),
                super::ApprovalArgs {
                    session_id: SEEDED_SESSION.to_owned(),
                    request_id: id.to_owned(),
                    allow: false,
                },
            )
        };
        let result = tokio::time::timeout(Duration::from_secs(3), answer("silent")).await;
        assert!(result.expect("approval deadline").is_err());
        assert_eq!(
            answer("live").await.expect("next answer"),
            json!({"status":"refused"})
        );
    });
}

#[test]
fn approval_replies_confirm_only_the_answered_request() {
    let home = TempDir::new().expect("profile directory");
    let server = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let webview = attached_app(home.path(), &server);
    invoke_raw(&webview, "connect_gateway", json!({})).expect("connected");
    for (request, allow, status) in [
        ("live", true, "allowed"),
        ("live", false, "refused"),
        ("old", true, "ended"),
    ] {
        let reply: serde_json::Value = invoke_ok(
            &webview,
            "answer_approval",
            json!({"sessionId":SEEDED_SESSION, "requestId":request, "allow":allow}),
        );
        assert_eq!(reply, json!({"status":status}));
    }
    let unknown = json!({"sessionId":SEEDED_SESSION, "requestId":"bad", "allow":true});
    assert!(invoke_raw(&webview, "answer_approval", unknown).is_err());
}
