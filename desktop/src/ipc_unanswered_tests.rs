// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A message that the gateway does not answer in time is neither lost nor offered twice.

use std::path::Path;
use std::time::Duration;

use tauri::Manager;
use tempfile::TempDir;

use crate::ipc::SendMessageArgs;
use crate::ipc::send_message;
use crate::recovery::RecoveryView;
use crate::rpc::RpcClient;
use crate::rpc::RpcConfig;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockBehavior;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::rpc::resolve_loopback_target;
use crate::sessions::SendMessageAck;
use crate::state::AppState;

use super::SEEDED_SESSION;
use super::SHARED_RECORD;
use super::attached_app;
use super::dismiss;
use super::notice;

/// Sends a message that gets no answer in time, on a connection that stays up.
fn send_unanswered(
    home: &Path,
    faults: MockFaults,
) -> (
    tauri::WebviewWindow<tauri::test::MockRuntime>,
    Result<SendMessageAck, String>,
) {
    let (webview, sent, _server) = send_unanswered_with_mode(home, faults, MockBehavior::Standard);
    (webview, sent)
}

fn send_unanswered_with_mode(
    home: &Path,
    faults: MockFaults,
    behavior: MockBehavior,
) -> (
    tauri::WebviewWindow<tauri::test::MockRuntime>,
    Result<SendMessageAck, String>,
    BlockingMockGateway,
) {
    let faults = MockFaults {
        ignore_submit: true,
        ..faults
    };
    let server =
        BlockingMockGateway::start_with_behavior(behavior, None, SetupMode::Ready, faults, true);
    let webview = attached_app(home, &server);
    let sent = tauri::async_runtime::block_on(async {
        let target = resolve_loopback_target(&server.url).expect("loopback");
        let config = RpcConfig {
            request_timeout: Duration::from_millis(200),
            ..RpcConfig::default()
        };
        let (client, _events, _) = RpcClient::connect(&target, None, config)
            .await
            .expect("connects");
        assert_eq!(
            client.has_session_authority(),
            behavior == MockBehavior::Standard
        );
        let state = webview.state::<AppState>();
        state.install_client(client, server.url.clone()).await;
        let sid = Some(SEEDED_SESSION.to_owned());
        let msg = SendMessageArgs {
            session_id: sid,
            text: "hello".to_owned(),
            images: Vec::new(),
            waited: false,
            message_id: None,
            unsent_revision: 0,
        };
        send_message(webview.app_handle().clone(), msg).await
    });
    (webview, sent, server)
}

#[test]
fn a_message_the_gateway_holds_counts_as_sent_without_its_answer() {
    for (submitted, status, admission_id) in [
        ("started", "started", Some("adm-1")),
        ("completed", "terminal", None),
        ("failed", "terminal", None),
    ] {
        let home = TempDir::new().expect("tempdir");
        let faults = MockFaults {
            submitted: Some(submitted),
            ..MockFaults::default()
        };
        let (webview, sent) = send_unanswered(home.path(), faults);
        // An error would put the text back in the box, and it could be sent twice.
        let sent = sent.expect("the gateway holds the message");
        assert_eq!(sent.session_id, SEEDED_SESSION);
        assert_eq!(sent.status, status);
        assert_eq!(sent.admission_id.as_deref(), admission_id);

        let waits = home.path().join(SHARED_RECORD).exists();
        assert_eq!(waits, submitted == "started");
        let lines = notice(&webview).lines.concat();
        assert_eq!(
            lines.contains("The previous reply failed."),
            submitted == "failed"
        );
    }
}

#[test]
fn a_message_the_gateway_does_not_accept_in_time_can_be_dismissed() {
    for drop_on_resume in [false, true] {
        let home = TempDir::new().expect("tempdir");
        let faults = MockFaults {
            drop_on_resume,
            ..MockFaults::default()
        };
        let (webview, sent) = send_unanswered(home.path(), faults);
        // An error would put the text back in the box, and it could be sent twice.
        let sent = sent.expect("the gateway may hold the message");
        assert_eq!(sent.status, "unconfirmed");
        assert_eq!(sent.session_id, SEEDED_SESSION);

        // Only the next connection can ask about a message sent on one that closed.
        let view = notice(&webview);
        assert_eq!(view.dismissible, !drop_on_resume, "{view:?}");
        if !drop_on_resume {
            assert!(view.lines[0].contains("could not tell whether your last message arrived"));
            assert_eq!(dismiss(&webview), RecoveryView::default());
            assert!(!home.path().join(SHARED_RECORD).exists());
        }
    }
}

#[test]
fn a_shared_token_gateway_does_not_probe_an_unanswered_submit() {
    let home = TempDir::new().expect("tempdir");
    let faults = MockFaults {
        drop_on_resume: true,
        ..MockFaults::default()
    };
    let (webview, sent, _server) =
        send_unanswered_with_mode(home.path(), faults, MockBehavior::SharedToken);
    let sent = sent.expect("the gateway may hold the message");
    assert_eq!(sent.status, "unconfirmed");
    assert_eq!(sent.admission_id, None);
    assert!(notice(&webview).lines.is_empty());
    let still_open = tauri::async_runtime::block_on(async {
        let client = webview
            .state::<AppState>()
            .active_client()
            .await
            .expect("still connected");
        client
            .request::<serde_json::Value>("setup.status", serde_json::Value::Null)
            .await
    });
    assert!(
        still_open.is_ok(),
        "shared-token timeout must not call session.resume: {still_open:?}"
    );
}
