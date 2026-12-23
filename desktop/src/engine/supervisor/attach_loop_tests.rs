//! Shared-gateway attach loop: fresh tickets per attempt, stale-loss immunity, loopback-only
//! targets, permanent refusals and the restart backoff.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::channel;
use std::time::Duration;

use crate::engine::Clock;
use crate::engine::EngineState;
use crate::engine::Event;
use crate::engine::Resolve;
use crate::engine::Supervisor;
use crate::engine::launch_tests::CHILD_WAIT;
use crate::engine::launch_tests::FastClock;
use crate::rpc::GatewayToken;

#[test]
fn closing_during_discovery_does_not_launch_a_private_engine() {
    let profile = tempfile::tempdir().expect("profile");
    let config = crate::engine::launch_tests::fake_engine_config(
        profile.path(),
        "ready",
        1234,
        env!("CARGO_PKG_VERSION"),
        &[],
        Arc::new(Mutex::new(Vec::new())),
    );
    let (entered, resolving) = channel();
    let (release, hold) = channel();
    let hold = Mutex::new(hold);
    let (fallback, observed) = channel();
    let resolve: Resolve = Arc::new(move || {
        entered.send(()).expect("entered");
        hold.lock()
            .expect("lock")
            .recv_timeout(Duration::from_secs(5))
            .expect("release");
        Err("no peer".to_owned())
    });
    let mut supervisor = Supervisor::background(
        config,
        resolve,
        Arc::new(FastClock::default()),
        Arc::new(|_| {}),
        Box::new(move |_| {
            let _ = fallback.send(());
        }),
    );
    resolving.recv_timeout(CHILD_WAIT).expect("resolving");
    supervisor.events.send(Event::Stop).expect("stop");
    release.send(()).expect("release");
    supervisor.stop();
    assert!(observed.try_recv().is_err());
}

fn ticket(n: usize) -> GatewayToken {
    GatewayToken::ticket(format!("{n:0>40}")).expect("valid ticket")
}

/// Calls `answer` with the 1-based attempt number, counting calls.
fn counted(
    answer: impl Fn(usize) -> Result<(SocketAddr, GatewayToken), String> + Send + Sync + 'static,
) -> (Resolve, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let resolve: Resolve = Arc::new(move || answer(seen.fetch_add(1, Ordering::SeqCst) + 1));
    (resolve, calls)
}

fn start(
    resolve: Resolve,
    stop_on_wait: bool,
) -> (Supervisor, Receiver<EngineState>, Arc<FastClock>) {
    let clock = Arc::new(FastClock {
        waits: Mutex::new(Vec::new()),
        stop_on_wait,
    });
    let (tx, rx) = channel();
    let sup = Supervisor::attach(
        resolve,
        clock.clone(),
        Arc::new(move |state: &EngineState| {
            let _ = tx.send(state.clone());
        }),
    );
    (sup, rx, clock)
}

fn next(rx: &Receiver<EngineState>) -> EngineState {
    rx.recv_timeout(Duration::from_secs(3))
        .expect("state in time")
}

fn stopped_reason(rx: &Receiver<EngineState>) -> String {
    loop {
        if let EngineState::Stopped { reason } = next(rx) {
            return reason;
        }
    }
}

fn loopback() -> SocketAddr {
    "127.0.0.1:9191".parse().expect("addr")
}

#[test]
fn attaches_ignores_stale_loss_and_reattaches_with_a_fresh_ticket() {
    let (resolve, calls) = counted(|n| Ok((loopback(), ticket(n))));
    let (mut sup, rx, _clock) = start(resolve, false);
    assert!(matches!(next(&rx), EngineState::Starting));
    let EngineState::Attached(first) = next(&rx) else {
        panic!("expected the first attachment");
    };
    assert_eq!((first.addr, first.run), (loopback(), 1));
    assert_eq!(first.ticket, ticket(1));

    sup.connection_lost(999);
    std::thread::sleep(Duration::from_millis(50));
    assert!(rx.try_recv().is_err(), "a stale loss must not reconnect");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    sup.connection_lost(1);
    let EngineState::Restarting { retry_in, reason } = next(&rx) else {
        panic!("expected a reconnect");
    };
    assert_eq!(retry_in, Duration::from_secs(1));
    assert_eq!(reason, "Connection to the shared gateway ended");
    assert!(matches!(next(&rx), EngineState::Starting));
    let EngineState::Attached(second) = next(&rx) else {
        panic!("expected the second attachment");
    };
    assert_eq!(second.run, 2);
    assert_eq!(second.ticket, ticket(2));

    sup.stop();
    assert_eq!(stopped_reason(&rx), "Detached from the shared gateway.");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_non_loopback_target_is_refused_and_never_attached() {
    let remote: SocketAddr = "10.0.0.1:9191".parse().expect("addr");
    let (resolve, calls) = counted(move |n| Ok((remote, ticket(n))));
    let (_sup, rx, _clock) = start(resolve, false);
    assert!(matches!(next(&rx), EngineState::Starting));
    let EngineState::Stopped { reason } = next(&rx) else {
        panic!("expected a refusal, never an attachment");
    };
    assert_eq!(reason, "Refused non-loopback shared gateway address.");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_permanent_refusal_stops_without_retrying() {
    let (resolve, calls) = counted(|_| Err("permanent: gateway does not match".to_owned()));
    let (_sup, rx, clock) = start(resolve, false);
    assert_eq!(stopped_reason(&rx), "gateway does not match");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(clock.waits.lock().expect("waits").is_empty());
}

#[test]
fn a_missing_gateway_is_retried_with_backoff_then_given_up() {
    let (resolve, calls) =
        counted(|_| Err("no running local gateway control socket found".to_owned()));
    let (_sup, rx, clock) = start(resolve, false);
    assert_eq!(
        stopped_reason(&rx),
        "Could not reconnect to the shared gateway after 7 attempts. Last: no running local gateway control socket found."
    );
    assert_eq!(calls.load(Ordering::SeqCst), 7);
    let waits: Vec<u64> = clock
        .waits
        .lock()
        .expect("waits")
        .iter()
        .map(Duration::as_secs)
        .collect();
    assert_eq!(waits, [1, 2, 4, 8, 16, 30]);
}

#[test]
fn closing_during_the_backoff_wait_detaches() {
    let (resolve, calls) = counted(|_| Err("cannot connect to gateway.sock".to_owned()));
    let (_sup, rx, _clock) = start(resolve, true);
    assert!(matches!(next(&rx), EngineState::Starting));
    assert!(matches!(next(&rx), EngineState::Restarting { .. }));
    assert_eq!(stopped_reason(&rx), "Detached from the shared gateway.");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn only_ready_states_have_a_dial_target() {
    let attached = EngineState::Attached(crate::engine::Attached {
        addr: loopback(),
        ticket: ticket(3),
        run: 3,
    });
    assert_eq!(attached.dial_target(), Some((loopback(), ticket(3), 3)));
    assert_eq!(attached.message(), "Found the shared gateway");
    assert_eq!(EngineState::Starting.dial_target(), None);
}

/// A clock on which every attempt lasts long enough to count as stable.
#[derive(Default)]
struct SteadyClock {
    ticks: AtomicU64,
    waits: Mutex<Vec<Duration>>,
}

impl Clock for SteadyClock {
    fn now(&self) -> Duration {
        Duration::from_secs(60 * self.ticks.fetch_add(1, Ordering::SeqCst))
    }

    fn wait(&self, _events: &Receiver<Event>, delay: Duration) -> Option<Event> {
        self.waits.lock().expect("waits").push(delay);
        None
    }
}

#[test]
fn slow_unsuccessful_discovery_does_not_reset_the_backoff() {
    let (resolve, _calls) = counted(|n| match n {
        1..=3 => Err("cannot connect to gateway.sock".to_owned()),
        _ => Err("permanent: stop".to_owned()),
    });
    let clock = Arc::new(SteadyClock::default());
    let (tx, rx) = channel();
    let _sup = Supervisor::attach(
        resolve,
        clock.clone(),
        Arc::new(move |state: &EngineState| {
            let _ = tx.send(state.clone());
        }),
    );
    assert_eq!(stopped_reason(&rx), "stop");
    let waits = clock.waits.lock().expect("waits").clone();
    assert_eq!(waits, [1, 2, 4].map(Duration::from_secs));
}

#[test]
fn only_a_connected_run_can_reset_the_backoff() {
    let (resolve, _) = counted(|n| Ok((loopback(), ticket(n))));
    let clock = Arc::new(SteadyClock::default());
    let (tx, rx) = channel();
    let mut sup = Supervisor::attach(
        resolve,
        clock.clone(),
        Arc::new(move |state| {
            let _ = tx.send(state.clone());
        }),
    );
    for (run, seconds) in [(1, 1), (2, 2), (3, 1), (4, 2)] {
        assert!(matches!(next(&rx), EngineState::Starting));
        assert!(matches!(next(&rx), EngineState::Attached(a) if a.run == run));
        sup.connection_established(run - 1);
        if run == 3 {
            sup.connection_established(run);
        }
        sup.connection_lost(run);
        assert!(matches!(
            next(&rx),
            EngineState::Restarting { retry_in, .. } if retry_in == Duration::from_secs(seconds)
        ));
    }
    sup.stop();
    assert_eq!(clock.ticks.load(Ordering::SeqCst), 2);
}
