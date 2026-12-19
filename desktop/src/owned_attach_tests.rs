//! Headless Tauri v2 tests for `--attach-gateway`: the shared gateway's one-use ticket is the
//! only credential sent, a lost connection reattaches with a fresh ticket, and closing the app
//! ends only the attach loop.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use tauri::Manager;
use tempfile::TempDir;

use crate::engine::Resolve;
use crate::engine::launch_tests::FastClock;
use crate::rpc::GatewayToken;
use crate::rpc::mock_server::BlockingMockGateway;
use crate::rpc::mock_server::MockBehavior;
use crate::rpc::mock_server::MockFaults;
use crate::rpc::mock_server::SetupMode;
use crate::state::AppState;

use super::shutdown;
use super::start_attached_with_clock;
use super::tests::StatusLog;
use super::tests::build_app;
use super::tests::collect_owned_events;
use super::tests::with_owned_slot;
use crate::ipc::connect_gateway;

const TICKET: &str = "fedcba9876543210fedcba9876543210";

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// A ticket-only mock gateway and an attach-mode app whose resolver hands out `ticket`,
/// counting each discovery and logging every published status.
fn attach_fixture(
    ticket: &str,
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
        counted.fetch_add(1, Ordering::SeqCst);
        Ok((addr, GatewayToken::ticket(ticket.clone()).expect("ticket")))
    });
    let temp = TempDir::new().expect("tempdir");
    let home = Some(temp.path().to_path_buf());
    let app = build_app(AppState::with_home(true, false, None, home));
    let (statuses, _) = collect_owned_events(&app);
    start_attached_with_clock(app.handle(), resolve, Some(Arc::new(FastClock::default())));
    (server, temp, app, calls, statuses)
}

#[test]
fn attach_mode_connects_with_the_ticket_and_reattaches_after_a_loss() {
    let (server, _temp, app, calls, _) = attach_fixture(TICKET);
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
fn a_refused_ticket_is_reported_and_retried_not_connected() {
    let (_server, _temp, app, calls, statuses) = attach_fixture("0123456789abcdef0123456789abcdef");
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
