// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Headless Tauri v2 tests for `--attach-gateway`: the shared gateway's one-use ticket is the
//! only credential sent, a lost connection reattaches with a fresh ticket, and closing the app
//! ends only the attach loop.

use std::fs::File;
use std::net::SocketAddr;
use std::net::TcpStream;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Sender;
use std::sync::mpsc::channel;
use std::thread::JoinHandle;
use std::time::Duration;
use std::time::Instant;

use tauri::Listener;
use tauri::Manager;
use tauri::test::MockRuntime;
use tempfile::TempDir;

use crate::background::Choice;
use crate::engine::Config;
use crate::engine::EngineState;
use crate::engine::Resolve;
use crate::engine::Supervisor;
use crate::engine::launch_tests::CHILD_WAIT;
use crate::engine::launch_tests::FastClock;
use crate::engine::launch_tests::fake_engine_config;
use crate::gateway::GatewayMode;
use crate::rpc::GatewayToken;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockBehavior;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::sessions::CHAT_STREAM_EVENT;
use crate::state::AppState;

use super::OwnedGateway;
use super::attach_loop_takes_connect;
use super::joinable;
use super::record_join;
use super::shutdown;
use super::start_attached_with_clock;
use super::start_owned_with_discovery;
use super::start_private_or_join;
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

fn ticket_gateway() -> (BlockingMockGateway, SocketAddr) {
    let server = BlockingMockGateway::start_with_behavior(
        MockBehavior::Ticket,
        Some(TICKET.to_owned()),
        SetupMode::Ready,
        MockFaults::default(),
        true,
    );
    let addr = url::Url::parse(&server.url)
        .expect("mock url")
        .socket_addrs(|| None)
        .expect("mock addr")[0];
    (server, addr)
}

fn fake_engine(home: &Path, port: u16) -> Config {
    fake_engine_config(
        home,
        "ready",
        port,
        env!("CARGO_PKG_VERSION"),
        &[],
        Arc::new(Mutex::new(Vec::new())),
    )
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
    let (server, addr) = ticket_gateway();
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
    let config = background.then(|| fake_engine(temp.path(), addr.port()));
    start_attached_with_clock(
        app.handle(),
        resolve,
        Some(Arc::new(FastClock::default())),
        config,
    );
    (server, temp, app, calls, statuses)
}

/// Holds the lock that a gateway keeps for as long as it serves `home`.
fn hold_lock(home: &Path) -> File {
    let lock = File::create(home.join("desktop_admissions.lock")).expect("create the lock file");
    lock.try_lock().expect("hold the lock");
    lock
}

/// Starts the app as a person does, with no choice about a shared gateway made yet, on a home
/// whose gateway answers at `addr`. Returns how often that gateway was looked for.
fn start_as_a_person(home: &Path, addr: SocketAddr) -> (tauri::App<MockRuntime>, Arc<AtomicUsize>) {
    let mut state = AppState::with_home(false, false, None, Some(home.to_path_buf()));
    state.background = Some(Choice::Ask);
    let app = build_app(state);
    let looked = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&looked);
    let resolve: Resolve = Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok((
            addr,
            GatewayToken::ticket(TICKET.to_owned()).expect("ticket"),
        ))
    });
    let config = fake_engine(home, addr.port());
    start_private_or_join(
        app.handle(),
        config,
        resolve,
        Some(Arc::new(FastClock::default())),
    );
    (app, looked)
}

#[test]
fn a_gateway_that_already_runs_is_joined_and_left_running() {
    let (server, addr) = ticket_gateway();
    let home = TempDir::new().expect("tempdir");
    let _lock = hold_lock(home.path());
    let (app, looked) = start_as_a_person(home.path(), addr);
    let state = || app.state::<AppState>().gateway_status();
    wait_for("the window to join", || state().state == "connected");
    assert_eq!(state().mode, GatewayMode::Attached);
    assert_eq!(state().endpoint.as_deref(), Some(server.url.as_str()));
    assert!(with_owned_slot(&app, |slot| slot.attach.is_some()));

    app.state::<AppState>().close_active_client_now();
    wait_for("a fresh ticket", || looked.load(Ordering::SeqCst) == 2);
    wait_for("the window to join again", || state().state == "connected");
    shutdown(app.handle());
    TcpStream::connect(addr).expect("closing the app leaves the gateway running");
}

#[test]
fn a_chosen_gateway_that_answers_late_is_tried_again_and_not_replaced() {
    let (_server, addr) = ticket_gateway();
    let home = TempDir::new().expect("tempdir");
    let _lock = hold_lock(home.path());
    let state = AppState::with_home(true, false, None, Some(home.path().to_path_buf()));
    let app = build_app(state);
    let looked = AtomicUsize::new(0);
    let resolve: Resolve = Arc::new(move || match looked.fetch_add(1, Ordering::SeqCst) {
        0 => Err("the gateway is still starting".to_owned()),
        _ => Ok((
            addr,
            GatewayToken::ticket(TICKET.to_owned()).expect("ticket"),
        )),
    });
    start_attached_with_clock(
        app.handle(),
        resolve,
        Some(Arc::new(FastClock::default())),
        Some(fake_engine(home.path(), addr.port())),
    );
    let state = || app.state::<AppState>().gateway_status();
    wait_for("the second look", || {
        matches!(state().state.as_str(), "connected" | "stopped")
    });
    assert_eq!(state().state, "connected", "{:?}", state().detail);
    assert_eq!(state().mode, GatewayMode::Attached);
    assert_eq!(state().background_error, None);
    shutdown(app.handle());
}

#[test]
fn a_window_that_was_retired_during_the_look_up_does_not_join() {
    let app = build_app(AppState::with_home(false, false, None, None));
    let resolve: Resolve = Arc::new(|| Err("not looked for".to_owned()));
    assert!(
        app.state::<OwnedGateway>()
            .retire_supervisor_slot()
            .is_none()
    );
    record_join(app.handle(), (resolve, Arc::new(FastClock::default())));
    assert!(with_owned_slot(&app, |slot| slot.attach.is_none()));
    assert!(app.state::<AppState>().is_owned_mode());
}

#[test]
fn only_a_private_engine_never_joins() {
    let home = || PathBuf::from("home");
    assert!(joinable(None, home()).is_none(), "--private-engine");
    for choice in [Choice::Ask, Choice::Keep, Choice::Stop] {
        assert!(joinable(Some(choice), home()).is_some(), "{choice:?}");
    }
}

#[test]
fn with_no_gateway_running_the_app_starts_its_own_and_looks_for_none() {
    let (_server, addr) = ticket_gateway();
    let home = TempDir::new().expect("tempdir");
    let (app, looked) = start_as_a_person(home.path(), addr);
    let state = || app.state::<AppState>().gateway_status();
    wait_for("the private engine to start", || {
        !matches!(state().state.as_str(), "standby" | "starting")
    });
    assert_eq!(state().mode, GatewayMode::Owned);
    assert_eq!(looked.load(Ordering::SeqCst), 0);
    shutdown(app.handle());
}

#[test]
fn a_lock_with_no_gateway_behind_it_stops_with_advice_that_works() {
    let home = TempDir::new().expect("tempdir");
    let _lock = hold_lock(home.path());
    let mut state = AppState::with_home(false, false, None, Some(home.path().to_path_buf()));
    state.background = Some(Choice::Stop);
    let app = build_app(state);
    start_owned_with_discovery(app.handle(), &mut |home| Ok(fake_engine(home, 9)));
    let state = || app.state::<AppState>().gateway_status();
    wait_for("the refusal", || state().state == "stopped");
    let reason = state().detail.expect("a reason");
    assert!(reason.contains("reformed gateway stop"), "{reason}");
    assert_eq!(state().mode, GatewayMode::Owned);
    shutdown(app.handle());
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
    assert!(
        refused.starts_with("The app connects to the shared gateway by itself"),
        "{refused}"
    );
    assert_eq!(state().state, "connected");

    app.state::<AppState>().close_active_client_now();
    wait_for("a fresh ticket", || calls.load(Ordering::SeqCst) == 2);
    wait_for("the second attachment", || state().state == "connected");

    shutdown(app.handle());
    assert!(with_owned_slot(&app, |slot| slot.stopped && slot.supervisor.is_none()));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn closing_the_app_retires_the_loop_before_the_connection_closes() {
    let (_server, _temp, app, _, statuses) = attach_fixture(TICKET, 0, false);
    // Said once the app has kept the connection, not as soon as it is there.
    wait_for("attached", || {
        let statuses = statuses.lock().expect("status lock");
        statuses.iter().any(|status| status.state == "connected")
    });
    let (sender, closed) = channel();
    app.listen(CHAT_STREAM_EVENT, move |event| {
        let _ = sender.send(event.payload().to_owned());
    });
    let closing = with_owned_slot(&app, |_| {
        let handle = app.handle().clone();
        let closing = std::thread::spawn(move || shutdown(&handle));
        // The loop cannot be retired yet, so it would take this for a lost connection.
        let early = closed.recv_timeout(Duration::from_millis(100));
        assert!(early.is_err(), "{early:?}");
        closing
    });
    closing.join().expect("the app closes");
    closed
        .recv_timeout(CHILD_WAIT)
        .expect("the connection closes");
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
    assert!(state().can_reattach);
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

#[test]
fn a_refused_window_says_how_to_stop_a_gateway_that_still_holds_the_profile() {
    let home = TempDir::new().expect("tempdir");
    let _lock = hold_lock(home.path());
    let profile = Some(home.path().to_path_buf());
    let app = build_app(AppState::with_home(true, false, None, profile));
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let resolve: Resolve = Arc::new(move || {
        counted.fetch_add(1, Ordering::SeqCst);
        Err("permanent: refused".to_owned())
    });
    let clock = Arc::new(FastClock::default());
    start_attached_with_clock(app.handle(), resolve, Some(clock), None);
    for look in [1, 2] {
        wait_for("the refusal", || {
            calls.load(Ordering::SeqCst) == look
                && app.state::<AppState>().gateway_status().state == "stopped"
        });
        let detail = app.state::<AppState>().gateway_status().detail;
        let detail = detail.expect("a reason");
        assert!(detail.contains("`reformed gateway stop`"), "{detail}");
        // Connect starts the stopped loop again.
        let connected = connect_gateway(app.handle().clone(), None);
        tauri::async_runtime::block_on(connected).expect_err("the loop connects by itself");
    }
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
        None,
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
    let statuses = statuses.lock().expect("status lock");
    assert!(
        statuses.iter().any(|status| {
            let detail = status.detail.as_deref().unwrap_or_default();
            status.state == "restarting" && detail.starts_with("Could not connect to the gateway")
        }),
        "{statuses:?}"
    );
    assert!(
        !statuses
            .iter()
            .any(|status| ["connected", "disconnected"].contains(&status.state.as_str())),
        "{statuses:?}"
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
