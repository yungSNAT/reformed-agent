//! Concurrency and generation-guard regression tests for owned child gateway transitions.

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::mpsc::channel;
use std::time::Duration;

use tauri::Manager;
use tempfile::TempDir;
use tokio::sync::Notify;

use crate::engine::EngineState;
use crate::engine::Supervisor;
use crate::engine::launch_tests::fake_engine_config;
use crate::ipc;
use crate::rpc::GatewayToken;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::state::AppState;

use super::OwnedGateway;
use super::connect_owned_run;
use super::finalize_owned_connect;
use super::handle_connect_failure;
use super::is_active_run;
use super::record_active_run;
use super::tests::build_app;
use super::tests::start_paused_owned_gateway;
use super::tests::with_owned_slot;

fn test_token() -> GatewayToken {
    GatewayToken::bearer("0123456789abcdef0123456789abcdef".to_owned()).expect("valid token")
}

#[test]
fn stale_connect_error_does_not_clobber_newer_connected_run() {
    let app = build_app(AppState::new(false, false, None));
    let live = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let live_url = live.url.clone();
    let tok = test_token();

    tauri::async_runtime::block_on(async {
        let entered = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let paused_url =
            start_paused_owned_gateway(Arc::clone(&entered), Arc::clone(&resume)).await;
        record_active_run(app.handle(), 1);
        assert!(is_active_run(app.handle(), 1));
        assert!(!is_active_run(app.handle(), 2));

        let run1 = connect_owned_run(app.handle().clone(), paused_url, tok.clone(), 1);
        let run2 = async {
            tokio::time::timeout(Duration::from_secs(3), entered.notified())
                .await
                .expect("run 1 should reach paused gateway");
            record_active_run(app.handle(), 2);
            connect_owned_run(app.handle().clone(), live_url.clone(), tok.clone(), 2).await;
            resume.notify_one();
        };
        tokio::join!(run1, run2);

        let st = app.state::<AppState>().gateway_status();
        assert_eq!(st.state, "connected");
        assert_eq!(st.endpoint.as_deref(), Some(live_url.as_str()));
        assert!(
            ipc::list_sessions(app.handle().clone(), None, None)
                .await
                .is_ok()
        );
    });
}

#[test]
fn handle_connect_failure_and_is_active_run_enforce_stopped_and_run_guards() {
    let app = build_app(AppState::new(false, false, None));
    record_active_run(app.handle(), 5);
    assert!(is_active_run(app.handle(), 5));

    handle_connect_failure(app.handle(), 4, "stale mismatch".to_owned());
    assert_eq!(app.state::<AppState>().gateway_status().state, "standby");

    with_owned_slot(&app, |s| s.stopped = true);
    assert!(!is_active_run(app.handle(), 5));
    handle_connect_failure(app.handle(), 5, "stopped app".to_owned());
    assert_eq!(app.state::<AppState>().gateway_status().state, "standby");

    with_owned_slot(&app, |s| s.stopped = false);
    handle_connect_failure(app.handle(), 5, "active failure".to_owned());
    let st = app.state::<AppState>().gateway_status();
    assert_eq!(st.state, "disconnected");
    assert_eq!(st.detail.as_deref(), Some("active failure"));
}

#[test]
fn stale_connect_ok_preserves_newer_generation_and_generation_close_only_closes_match() {
    let app = build_app(AppState::new(false, false, None));
    let live = BlockingMockGateway::start(None, SetupMode::Ready, MockFaults::default(), true);
    let tok = test_token();

    tauri::async_runtime::block_on(async {
        assert!(!app.state::<AppState>().close_client_for_generation(1).await);

        let (gen1, outcome1) = ipc::connect_gateway_with_credential(
            app.handle().clone(),
            Some(live.url.clone()),
            Some(tok.clone()),
        )
        .await
        .expect("gen 1 connect");
        record_active_run(app.handle(), 2);
        let (gen2, _) = ipc::connect_gateway_with_credential(
            app.handle().clone(),
            Some(live.url.clone()),
            Some(tok),
        )
        .await
        .expect("gen 2 connect");
        assert_ne!(gen1, gen2);

        finalize_owned_connect(app.handle(), 1, gen1, outcome1).await;
        assert_eq!(app.state::<AppState>().gateway_status().state, "connected");
        assert!(
            ipc::list_sessions(app.handle().clone(), None, None)
                .await
                .is_ok()
        );

        assert!(
            !app.state::<AppState>()
                .close_client_for_generation(gen1)
                .await
        );
        assert!(app.state::<AppState>().active_client().await.is_ok());
        assert!(
            app.state::<AppState>()
                .close_client_for_generation(gen2)
                .await
        );
        assert!(app.state::<AppState>().active_client().await.is_err());
    });
}

#[test]
fn install_supervisor_stops_newly_started_supervisor_when_already_stopped() {
    let temp = TempDir::new().expect("tempdir");
    let log = Arc::new(Mutex::new(Vec::new()));
    let ver = env!("CARGO_PKG_VERSION");
    let cfg = fake_engine_config(temp.path(), "ready", 43221, ver, &[], Arc::clone(&log));
    let (tx, rx) = channel();
    let sup = Supervisor::start(cfg, Arc::new(move |s: &EngineState| _ = tx.send(s.clone())));

    let stopped_slot = OwnedGateway::new();
    stopped_slot.shutdown_supervisor();
    assert!(!stopped_slot.install_supervisor(sup));
    let has_stopped_sup = stopped_slot
        .inner
        .lock()
        .expect("lock")
        .supervisor
        .is_some();
    assert!(!has_stopped_sup);

    let events: Vec<EngineState> = rx.try_iter().collect();
    assert!(
        events
            .iter()
            .any(|s| matches!(s, EngineState::Stopped { .. }))
    );

    let cfg2 = fake_engine_config(temp.path(), "ready", 43222, ver, &[], log);
    let active_slot = OwnedGateway::new();
    let sup2 = Supervisor::start(cfg2, Arc::new(|_: &EngineState| {}));
    assert!(active_slot.install_supervisor(sup2));
    assert!(active_slot.inner.lock().expect("lock").supervisor.is_some());
    active_slot.shutdown_supervisor();
}
