//! Unit IPC tests covering shared token-mode, ticket-mode, disconnect-during-init,
//! and lock-serialized stream emission.

use std::fs;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde_json::Value;
use serde_json::json;
use tauri::Listener;
use tauri::Manager;
use tauri::WebviewWindowBuilder;
use tauri::ipc::CallbackFn;
use tauri::ipc::InvokeBody;
use tauri::ipc::InvokeResponseBody;
use tauri::test::INVOKE_KEY;
use tauri::test::MockRuntime;
use tauri::test::get_ipc_response;
use tauri::test::mock_builder;
use tauri::test::mock_context;
use tauri::test::noop_assets;
use tauri::webview::InvokeRequest;
use tempfile::TempDir;

use crate::gateway::GATEWAY_PROTOCOL;
use crate::gateway::SHARED_GATEWAY_PROTOCOL;
use crate::rpc::GatewayToken;
use crate::rpc::RpcClient;
use crate::rpc::RpcConfig;
use crate::rpc::TOKEN_FILE_NAME;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockBehavior;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::rpc::resolve_loopback_target;
use crate::sessions::CHAT_STREAM_EVENT;
use crate::sessions::ConnectOutcome;
use crate::sessions::MessageStatus;
use crate::sessions::SendMessageAck;
use crate::sessions::StreamEvent;
use crate::state::AppState;

use super::configure_builder;
use super::finish_connect_init;

fn build_webview(state: AppState) -> tauri::WebviewWindow<MockRuntime> {
    let app = configure_builder(mock_builder(), state)
        .build(mock_context(noop_assets()))
        .expect("mock tauri app should build");
    WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
        .build()
        .expect("mock main webview should build")
}

fn invoke_raw(
    webview: &tauri::WebviewWindow<MockRuntime>,
    cmd: &str,
    body: Value,
) -> Result<InvokeResponseBody, Value> {
    let request = InvokeRequest {
        cmd: cmd.to_owned(),
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url: webview.url().expect("mock webview should expose url"),
        body: InvokeBody::Json(body),
        headers: Default::default(),
        invoke_key: INVOKE_KEY.to_owned(),
    };
    get_ipc_response(webview, request)
}

fn invoke_ok<T: DeserializeOwned>(
    webview: &tauri::WebviewWindow<MockRuntime>,
    cmd: &str,
    body: Value,
) -> T {
    invoke_raw(webview, cmd, body)
        .expect("ipc command should succeed")
        .deserialize()
        .expect("ipc JSON response should deserialize")
}

fn listen_stream(webview: &tauri::WebviewWindow<MockRuntime>) -> Arc<Mutex<Vec<StreamEvent>>> {
    let captured = Arc::new(Mutex::new(Vec::<StreamEvent>::new()));
    let sink = Arc::clone(&captured);
    webview.app_handle().listen(CHAT_STREAM_EVENT, move |evt| {
        if let Ok(parsed) = serde_json::from_str::<StreamEvent>(evt.payload()) {
            sink.lock().expect("test mutex").push(parsed);
        }
    });
    captured
}

fn wait_for_stream_events(
    captured: &Arc<Mutex<Vec<StreamEvent>>>,
    min_count: usize,
) -> Vec<StreamEvent> {
    for _ in 0..80 {
        let snapshot = captured.lock().expect("lock").clone();
        if snapshot.len() >= min_count {
            return snapshot;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    captured.lock().expect("lock").clone()
}

#[test]
fn connects_and_streams_over_shared_token_mode_gateway() {
    let token = "0123456789abcdef0123456789abcdef".to_owned();
    let temp = TempDir::new().expect("tempdir");
    fs::write(temp.path().join(TOKEN_FILE_NAME), &token).expect("write token file");
    let server = BlockingMockGateway::start_with_behavior(
        MockBehavior::SharedToken,
        Some(token),
        SetupMode::Ready,
        MockFaults::default(),
        true,
    );
    let webview = build_webview(AppState::with_home(
        true,
        false,
        Some(server.url.clone()),
        Some(temp.path().to_path_buf()),
    ));
    let captured = listen_stream(&webview);

    let outcome: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    assert_eq!(outcome.status.state, "connected");
    assert_eq!(outcome.status.protocol, SHARED_GATEWAY_PROTOCOL);
    assert_eq!(outcome.replay_epoch, "epoch-shared-1");
    assert_eq!(outcome.next_offset, None);

    let ack: SendMessageAck = invoke_ok(
        &webview,
        "send_message",
        json!({ "sessionId": null, "text": "Shared turn" }),
    );
    assert_eq!(ack.status, "streaming");
    assert!(ack.admission_id.is_none());

    let events = wait_for_stream_events(&captured, 4);
    let start_id = events.iter().find_map(|ev| match ev {
        StreamEvent::MessageStart { message_id, .. } => Some(message_id.clone()),
        _ => None,
    });
    let complete_id = events.iter().find_map(|ev| match ev {
        StreamEvent::MessageComplete {
            message_id,
            status: MessageStatus::Complete,
            reply_saved: true,
            ..
        } => Some(message_id.clone()),
        _ => None,
    });
    assert!(start_id.is_some());
    assert_eq!(start_id, complete_id);
}

#[test]
fn connects_using_one_use_ticket_and_consumes_it() {
    let ticket_raw = "fedcba9876543210fedcba9876543210".to_owned();
    let server = BlockingMockGateway::start_with_behavior(
        MockBehavior::Ticket,
        Some(ticket_raw.clone()),
        SetupMode::Ready,
        MockFaults::default(),
        true,
    );
    let state = AppState::new(true, false, Some(server.url.clone()));
    tauri::async_runtime::block_on(
        state.set_pending_ticket(GatewayToken::ticket(ticket_raw).expect("valid ticket")),
    );
    let webview = build_webview(state);

    let outcome: ConnectOutcome = invoke_ok(&webview, "connect_gateway", json!({}));
    assert_eq!(outcome.status.state, "connected");
    assert_eq!(outcome.status.protocol, GATEWAY_PROTOCOL);
    assert_eq!(outcome.replay_epoch, "epoch-mock-1");

    assert!(
        invoke_raw(&webview, "connect_gateway", json!({})).is_err(),
        "consumed one-use ticket must not be replayed on reconnect"
    );
}

#[test]
fn fails_connect_when_gateway_drops_during_history_load_and_guards_live_status() {
    let server = BlockingMockGateway::start_with_behavior(
        MockBehavior::Standard,
        None,
        SetupMode::Ready,
        MockFaults {
            drop_on_resume: true,
            ..MockFaults::default()
        },
        true,
    );
    let webview = build_webview(AppState::new(true, false, Some(server.url.clone())));
    assert!(
        invoke_raw(&webview, "connect_gateway", json!({})).is_err(),
        "disconnect during load_latest_session must not report connected"
    );

    let state = webview.state::<AppState>();
    tauri::async_runtime::block_on(async {
        assert!(state.live_status_for(1).await.is_none());
        let mut emitted = false;
        assert!(
            !state
                .with_current_connection(99, || {
                    emitted = true;
                })
                .await
        );
        assert!(!emitted);
    });
}

#[test]
fn stale_connect_init_does_not_overwrite_active_onboarding() {
    let healthy = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), false);
    let stale_unconfigured =
        BlockingMockGateway::start(None, SetupMode::Unconfigured, MockFaults::default(), false);
    let webview = build_webview(AppState::new(false, false, None));
    let connected: ConnectOutcome =
        invoke_ok(&webview, "connect_gateway", json!({ "url": healthy.url }));
    assert!(!connected.onboarding.needs_setup);
    assert_eq!(connected.onboarding.reason, "ready");

    let state = webview.state::<AppState>();
    tauri::async_runtime::block_on(async {
        assert!(state.live_status_for(999).await.is_none());
        let stale_target =
            resolve_loopback_target(&stale_unconfigured.url).expect("stale target should resolve");
        let (stale_client, _events, _) =
            RpcClient::connect(&stale_target, None, RpcConfig::default())
                .await
                .expect("stale client should connect");
        let stale_init = finish_connect_init(
            webview.app_handle(),
            &state,
            &stale_client,
            999,
            "ep-stale".to_owned(),
        )
        .await;
        stale_client.close();
        assert!(
            stale_init.is_err(),
            "superseded generation must fail initialization instead of returning stale status"
        );
        let preserved = state.onboarding_status();
        assert!(
            !preserved.needs_setup && preserved.reason == "ready",
            "stale setup.status must not overwrite the active connection's onboarding state"
        );
    });
}
