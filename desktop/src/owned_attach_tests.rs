//! Headless Tauri v2 tests for `--attach-gateway`: the shared gateway's one-use ticket is the
//! only credential sent, a lost connection reattaches with a fresh ticket, and closing the app
//! ends only the attach loop.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

use tauri::Manager;
use tempfile::TempDir;

use crate::engine::EngineState;
use crate::engine::Resolve;
use crate::engine::Supervisor;
use crate::engine::launch_tests::CHILD_WAIT;
use crate::engine::launch_tests::FastClock;
use crate::rpc::GatewayToken;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockBehavior;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::state::AppState;

use super::attach_loop_takes_connect;
use super::shutdown;
use super::start_attached_with_clock;
use super::tests::StatusLog;
use super::tests::build_app;
use super::tests::collect_owned_events;
use super::tests::with_owned_slot;
use crate::ipc::connect_gateway;

const TICKET: &str = "fedcba9876543210fedcba9876543210";

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + CHILD_WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// A ticket-only mock gateway and an attach-mode app whose resolver permanently refuses the
/// first `refusals` discoveries and then hands out `ticket`, counting each discovery and logging
/// every published status.
fn attach_fixture(
    ticket: &str,
    refusals: usize,
    background: bool,
) -> (
    BlockingMockGateway,
    TempDir,
    tauri::App<tauri::test::MockRuntime>,
    Arc<AtomicUsize>,
    StatusLog,
) {
    let server = BlockingMockGateway::start_with_behavior(
        MockBehavior::Ticket,
        Some(TICKET.to_owned()),
        SetupMode::Ready,
        MockFaults::default(),
        true,
    );
    let addr: SocketAddr = url::Url::parse(&server.url)
        .expect("mock url")
        .socket_addrs(|| None)
        .expect("mock addr")[0];
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let ticket = ticket.to_owned();
    let resolve: Resolve = Arc::new(move || {
        if counted.fetch_add(1, Ordering::SeqCst) < refusals {
            return Err("permanent: no shared gateway yet".to_owned());
        }
        Ok((addr, GatewayToken::ticket(ticket.clone()).expect("ticket")))
    });
    let temp = TempDir::new().expect("tempdir");
    let home = Some(temp.path().to_path_buf());
    let app = build_app(AppState::with_home(true, false, None, home));
    let (statuses, _) = collect_owned_events(&app);
    let config = background.then(|| {
        crate::engine::launch_tests::fake_engine_config(
            temp.path(),
            "ready",
            addr.port(),
            env!("CARGO_PKG_VERSION"),
            &[],
            Arc::new(Mutex::new(Vec::new())),
        )
    });
    start_attached_with_clock(
        app.handle(),
        resolve,
        Some(Arc::new(FastClock::default())),
        config,
    );
    (server, temp, app, calls, statuses)
}

#[test]
fn opted_in_startup_ensures_once_and_reconnects_with_fresh_tickets_only() {
    let (_server, temp, app, calls, _) = attach_fixture(TICKET, 0, true);
    let state = app.state::<AppState>();
    wait_for("attached", || state.gateway_status().state == "connected");
    state.close_active_client_now();
    wait_for("reattached", || {
        calls.load(Ordering::SeqCst) == 2 && state.gateway_status().state == "connected"
    });
    shutdown(app.handle());
    assert_eq!(
        std::fs::read_to_string(temp.path().join("ensure.calls"))
            .expect("ensure")
            .lines()
            .count(),
        1
    );
}

#[test]
fn attach_mode_connects_with_the_ticket_and_reattaches_after_a_loss() {
    let (server, _temp, app, calls, _) = attach_fixture(TICKET, 0, false);
    let state = || app.state::<AppState>().gateway_status();
    wait_for("the first attachment", || state().state == "connected");
    assert_eq!(state().endpoint.as_deref(), Some(server.url.as_str()));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let manual = tauri::async_runtime::block_on(connect_gateway(app.handle().clone(), None));
    let refused = manual
        .map(|_| ())
        .expect_err("never dialled with the profile token");
    assert!(refused.starts_with("Attach mode connects"), "{refused}");
    assert_eq!(state().state, "connected");

    app.state::<AppState>().close_active_client_now();
    wait_for("a fresh ticket", || calls.load(Ordering::SeqCst) == 2);
    wait_for("the second attachment", || state().state == "connected");

    shutdown(app.handle());
    assert!(with_owned_slot(&app, |slot| slot.stopped && slot.supervisor.is_none()));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_state_without_a_gateway_cannot_claim_a_run_or_publish_connecting() {
    let app = build_app(AppState::new(true, false, None));
    let status = app.state::<AppState>().gateway_status();
    with_owned_slot(&app, |slot| {
        slot.active_run = 7;
        slot.connected_gen = 3;
        assert!(super::begin_connect(app.handle(), slot, &EngineState::Starting).is_none());
        assert_eq!((slot.active_run, slot.connected_gen), (7, 3));
    });
    assert_eq!(app.state::<AppState>().gateway_status(), status);
}

#[test]
fn a_stopped_attach_loop_restarts_on_connect() {
    let (server, _temp, app, calls, _) = attach_fixture(TICKET, 1, false);
    let state = || app.state::<AppState>().gateway_status();
    wait_for("the refusal to stop the loop", || {
        state().state == "stopped"
    });
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let manual = tauri::async_runtime::block_on(connect_gateway(app.handle().clone(), None));
    let restarted = manual
        .map(|_| ())
        .expect_err("never dialled with the profile token");
    assert!(restarted.starts_with("Reconnecting"), "{restarted}");
    wait_for("the reattachment", || state().state == "connected");
    assert_eq!(state().endpoint.as_deref(), Some(server.url.as_str()));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    shutdown(app.handle());
}

/// Hold the old loop's final callback so another command can race the join.
fn pause_restart(
    app: &tauri::App<tauri::test::MockRuntime>,
) -> (Sender<()>, JoinHandle<Option<bool>>) {
    wait_for("the initial refusal", || {
        app.state::<AppState>().gateway_status().state == "stopped"
    });
    let (waiting, ready) = channel();
    let (release, paused) = channel();
    let paused = Mutex::new(paused);
    let old = Supervisor::attach(
        Arc::new(|| Err("permanent: stopped".to_owned())),
        Arc::new(FastClock::default()),
        Arc::new(move |state| {
            if matches!(state, EngineState::Stopped { .. }) {
                waiting.send(()).expect("waiting");
                let _ = paused
                    .lock()
                    .expect("pause")
                    .recv_timeout(Duration::from_secs(8));
            }
        }),
    );
    ready.recv_timeout(Duration::from_secs(4)).expect("stopped");
    drop(with_owned_slot(app, |slot| slot.supervisor.replace(old)));
    let handle = app.handle().clone();
    let first = std::thread::spawn(move || attach_loop_takes_connect(&handle));
    wait_for("the reserved restart", || {
        with_owned_slot(app, |slot| slot.supervisor.is_none())
    });
    (release, first)
}

#[test]
fn shutdown_during_a_restart_prevents_a_new_attach_loop() {
    let (_server, _temp, app, calls, _) = attach_fixture(TICKET, 1, false);
    let (release, first) = pause_restart(&app);
    shutdown(app.handle());
    release.send(()).expect("release");
    assert_eq!(first.join().expect("first Connect"), Some(false));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(with_owned_slot(&app, |slot| {
        slot.stopped && slot.supervisor.is_none() && slot.attach.is_none()
    }));
}

#[test]
fn another_window_cannot_dial_while_a_stopped_loop_is_being_joined() {
    let (_server, _temp, app, calls, _) = attach_fixture(TICKET, 1, false);
    let (release, first) = pause_restart(&app);
    let second = attach_loop_takes_connect(app.handle());
    release.send(()).expect("release");
    assert_eq!(first.join().expect("first Connect"), Some(true));
    assert_eq!(second, Some(false));
    wait_for("one reattachment", || {
        app.state::<AppState>().gateway_status().state == "connected"
    });
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    shutdown(app.handle());
}

#[test]
fn a_refused_ticket_is_reported_and_retried_not_connected() {
    let (_server, _temp, app, calls, statuses) =
        attach_fixture("0123456789abcdef0123456789abcdef", 0, false);
    wait_for("a retry", || calls.load(Ordering::SeqCst) >= 2);
    shutdown(app.handle());
    let states: Vec<String> = statuses
        .lock()
        .expect("status lock")
        .iter()
        .map(|status| status.state.clone())
        .collect();
    assert!(
        states.iter().any(|state| state == "disconnected"),
        "{states:?}"
    );
    assert!(
        !states.iter().any(|state| state == "connected"),
        "{states:?}"
    );
}

#[test]
fn a_smoke_run_neither_attaches_nor_starts_a_gateway() {
    let temp = TempDir::new().expect("tempdir");
    for attach in [true, false] {
        let app = build_app(AppState::with_home(
            attach,
            true,
            None,
            Some(temp.path().to_path_buf()),
        ));
        super::start_owned_for_app(app.handle());
        assert_eq!(app.state::<AppState>().gateway_status().state, "standby");
        assert!(with_owned_slot(&app, |slot| slot.supervisor.is_none()));
    }
}
