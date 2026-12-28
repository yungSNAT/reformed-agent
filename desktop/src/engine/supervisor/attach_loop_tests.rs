// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Shared-gateway attach loop: fresh tickets per attempt, stale-loss immunity, loopback-only
//! targets, permanent refusals and the restart backoff.

use std::fs::File;
use std::net::SocketAddr;
use std::path::Path;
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

#[path = "attach_loop_waiting_tests.rs"]
mod waiting;

/// Closes the app whilst it looks for the gateway that serves its profile, as with Keep running or
/// (`join`) without it. Returns whether the app then started its own gateway or joined that one.
fn closed_during_discovery(join: bool, mode: &str) -> bool {
    let profile = tempfile::tempdir().expect("profile");
    let config = crate::engine::launch_tests::fake_engine_config(
        profile.path(),
        mode,
        1234,
        env!("CARGO_PKG_VERSION"),
        &[],
        Arc::new(Mutex::new(Vec::new())),
    );
    let lock = (join || mode == "starting").then(|| hold_lock(profile.path()));
    let (entered, resolving) = channel();
    let (release, hold) = channel();
    let hold = Mutex::new(hold);
    let (moved, observed) = channel();
    let resolve: Resolve = Arc::new(move || {
        entered.send(()).expect("entered");
        hold.lock()
            .expect("lock")
            .recv_timeout(CHILD_WAIT)
            .expect("release");
        if join {
            Ok((SocketAddr::from(([127, 0, 0, 1], 9)), ticket(1)))
        } else {
            Err("no peer".to_owned())
        }
    });
    let clock = Arc::new(FastClock::default());
    let on_change = Arc::new(|_: &EngineState| {});
    let mut supervisor = if join {
        let joined = Box::new(move || moved.send(()).expect("joined"));
        Supervisor::private_or_join(config, resolve, clock, on_change, joined)
    } else {
        let fallback = Box::new(move |_: &str| moved.send(()).expect("fallback"));
        Supervisor::background(config, resolve, clock, on_change, fallback)
    };
    resolving.recv_timeout(CHILD_WAIT).expect("resolving");
    supervisor.events.send(Event::Stop).expect("stop");
    drop(lock);
    release.send(()).expect("release");
    supervisor.stop();
    observed.try_recv().is_ok()
}

#[test]
fn closing_during_discovery_neither_launches_a_private_engine_nor_joins_another() {
    assert!(!closed_during_discovery(true, "ready"));
    assert!(!closed_during_discovery(false, "ready"));
    assert!(!closed_during_discovery(false, "starting"));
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
        None,
        resolve,
        clock.clone(),
        Arc::new(move |state: &EngineState| {
            let _ = tx.send(state.clone());
        }),
    );
    (sup, rx, clock)
}

fn next(rx: &Receiver<EngineState>) -> EngineState {
    rx.recv_timeout(CHILD_WAIT).expect("state in time")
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
    assert_eq!(reason, "The connection to the shared gateway ended");
    assert!(matches!(next(&rx), EngineState::Starting));
    let EngineState::Attached(second) = next(&rx) else {
        panic!("expected the second attachment");
    };
    assert_eq!(second.run, 2);
    assert_eq!(second.ticket, ticket(2));

    sup.stop();
    assert_eq!(stopped_reason(&rx), "Disconnected from the shared gateway.");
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
    assert_eq!(
        reason,
        "The shared gateway is not on this computer, so the app did not connect."
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_permanent_refusal_stops_without_retrying() {
    let (resolve, calls) = counted(|_| Err("permanent: gateway does not match".to_owned()));
    let (_sup, rx, clock) = start(resolve, false);
    assert_eq!(
        stopped_reason(&rx),
        "gateway does not match. Close and reopen the app to try again."
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(clock.waits.lock().expect("waits").is_empty());
}

/// A parallel test can spawn a child that briefly inherits the open file on Unix.
/// Release the lock explicitly before the next probe, even if that child still has a copy.
struct HeldLock(File);

impl Drop for HeldLock {
    fn drop(&mut self) {
        self.0.unlock().expect("release the test lock");
    }
}

fn hold_file(path: &Path) -> HeldLock {
    let lock = File::create(path).expect("create the lock file");
    lock.try_lock().expect("hold the lock");
    HeldLock(lock)
}

/// Holds the lock that a gateway keeps for as long as it serves `home`.
fn hold_lock(home: &Path) -> HeldLock {
    hold_file(&home.join("desktop_admissions.lock"))
}

/// Starts as the app does on a profile whose gateway holds the lock and is refused with
/// `refusal`, `background` as with Keep running. Returns why it stopped, how often the gateway
/// was looked for, and whether the window joined it or fell back to a private one.
fn refused_start(refusal: &'static str, background: bool) -> (String, usize, bool) {
    let home = tempfile::tempdir().expect("profile");
    let _lock = hold_lock(home.path());
    let config = crate::engine::launch_tests::fake_engine_config(
        home.path(),
        "ready",
        1234,
        env!("CARGO_PKG_VERSION"),
        &[],
        Arc::new(Mutex::new(Vec::new())),
    );
    let (resolve, calls) = counted(move |_| Err(refusal.to_owned()));
    let clock = Arc::new(FastClock::default());
    let (tx, rx) = channel();
    let on_change = Arc::new(move |state: &EngineState| {
        let _ = tx.send(state.clone());
    });
    let (moved, observed) = channel();
    let _supervisor = if background {
        let fallback = Box::new(move |_: &str| moved.send(()).expect("fallback"));
        Supervisor::background(config, resolve, clock, on_change, fallback)
    } else {
        let joined = Box::new(move || moved.send(()).expect("joined"));
        Supervisor::private_or_join(config, resolve, clock, on_change, joined)
    };
    let reason = stopped_reason(&rx);
    (
        reason,
        calls.load(Ordering::SeqCst),
        observed.try_recv().is_ok(),
    )
}

#[test]
fn a_running_gateway_of_another_version_is_named_instead_of_the_held_lock() {
    for background in [false, true] {
        assert_eq!(
            refused_start(
                "permanent: The shared gateway is version 0.0.1, but",
                background
            ),
            (
                "The shared gateway is version 0.0.1, but".to_owned(),
                1,
                false
            ),
            "background: {background}"
        );
    }
}

/// A shared gateway takes the lock at the end of its start. A private one that took it first would
/// leave the shared one without safe storage for its messages.
#[test]
fn a_gateway_that_is_still_starting_is_joined_even_though_it_holds_no_lock() {
    assert_waits_for_gateway("starting", false);
}

#[test]
fn a_failed_ensure_cannot_take_the_lock_from_a_gateway_that_claimed_the_profile() {
    assert_waits_for_gateway("refused", true);
}

fn background_start(
    home: &Path,
    mode: &str,
    resolve: Resolve,
) -> (Supervisor, Receiver<EngineState>, Receiver<()>) {
    let config = crate::engine::launch_tests::fake_engine_config(
        home,
        mode,
        1234,
        env!("CARGO_PKG_VERSION"),
        &[],
        Arc::new(Mutex::new(Vec::new())),
    );
    let (tx, rx) = channel();
    let (moved, observed) = channel();
    let supervisor = Supervisor::background(
        config,
        resolve,
        Arc::new(FastClock::default()),
        Arc::new(move |state: &EngineState| {
            let _ = tx.send(state.clone());
        }),
        Box::new(move |_: &str| moved.send(()).expect("fallback")),
    );
    (supervisor, rx, observed)
}

fn assert_waits_for_gateway(mode: &str, claimed: bool) {
    let home = tempfile::tempdir().expect("profile");
    let _claim = claimed.then(|| waiting::claim(home.path()));
    let (resolve, calls) = counted(|n| match n {
        1 | 2 => Err("no answer yet".to_owned()),
        _ => Ok((loopback(), ticket(n))),
    });
    let (_supervisor, rx, observed) = background_start(home.path(), mode, resolve);
    let found = std::iter::repeat_with(|| next(&rx))
        .find_map(|state| state.dial_target())
        .expect("a gateway to dial");
    assert_eq!(found, (loopback(), ticket(3), 3));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(observed.try_recv().is_err(), "fell back to a private one");
}

#[test]
fn a_background_start_falls_back_when_the_shared_gateway_disappears() {
    for (mode, held, attempts) in [
        ("starting", true, 2),
        ("refused", true, 2),
        ("starting", false, 7),
    ] {
        let home = tempfile::tempdir().expect("profile");
        let claim = Mutex::new(held.then(|| waiting::claim(home.path())));
        let (resolve, calls) = counted(move |n| {
            if n == 2 {
                drop(claim.lock().expect("claim").take());
            }
            Err("no answer".to_owned())
        });
        let (_supervisor, rx, observed) = background_start(home.path(), mode, resolve);
        let state = std::iter::repeat_with(|| next(&rx))
            .find(|s| s.dial_target().is_some() || matches!(s, EngineState::Stopped { .. }))
            .expect("startup result");
        assert_eq!(
            state.dial_target().map(|(a, ..)| a.port()),
            Some(1234),
            "{mode}"
        );
        observed.try_recv().expect("switched to a private gateway");
        assert_eq!(calls.load(Ordering::SeqCst), attempts);
    }
}

#[test]
fn a_background_start_never_takes_a_claimed_profile() {
    let home = tempfile::tempdir().expect("profile");
    let _claim = waiting::claim(home.path());
    let (resolve, _) = counted(|_| Err("no answer".to_owned()));
    let (_supervisor, rx, observed) = background_start(home.path(), "starting", resolve);
    assert!(stopped_reason(&rx).contains("Stop that gateway"));
    assert!(observed.try_recv().is_err());
}

#[test]
fn losing_an_attached_gateway_does_not_launch_a_private_one() {
    let home = tempfile::tempdir().expect("profile");
    let (resolve, _) = counted(|n| match n {
        1 => Ok((loopback(), ticket(n))),
        _ => Err("no answer".to_owned()),
    });
    let (supervisor, rx, observed) = background_start(home.path(), "starting", resolve);
    let (addr, _, run) = std::iter::repeat_with(|| next(&rx))
        .find_map(|s| s.dial_target())
        .expect("shared gateway");
    assert_eq!(addr, loopback());
    supervisor.events.send(Event::Lost(run)).expect("lost");
    assert!(stopped_reason(&rx).contains("Could not connect"));
    assert!(observed.try_recv().is_err());
}

#[test]
fn any_other_refusal_of_a_running_gateway_keeps_the_advice_to_stop_it() {
    let (reason, looked, joined) = refused_start("permanent: another profile", false);
    assert!(
        reason.starts_with("Another gateway is already using this profile"),
        "{reason}"
    );
    assert_eq!((looked, joined), (1, false));
}

#[test]
fn a_loop_that_ends_whilst_the_profile_is_held_says_how_to_stop_the_gateway() {
    for (error, start) in [
        ("permanent: another profile", "another profile. "),
        (
            "no answer",
            "Could not connect to the shared gateway after 7 attempts. Last problem: no answer. ",
        ),
    ] {
        for held in [true, false] {
            let home = tempfile::tempdir().expect("profile");
            let lock = hold_lock(home.path());
            if !held {
                // Keep the file present. Dropping the guard explicitly unlocks it.
                drop(lock);
            }
            let (tx, rx) = channel();
            let _sup = Supervisor::attach(
                Some(home.path().to_path_buf()),
                Arc::new(|| Err(error.to_owned())),
                Arc::new(FastClock::default()),
                Arc::new(move |state: &EngineState| {
                    let _ = tx.send(state.clone());
                }),
            );
            let advice = if held {
                "Stop that gateway with `reformed gateway stop`, then close and reopen the app to try again."
            } else {
                "Close and reopen the app to try again."
            };
            assert_eq!(stopped_reason(&rx), format!("{start}{advice}"));
        }
    }
}

#[test]
fn a_missing_gateway_is_retried_with_backoff_then_given_up() {
    let (resolve, calls) =
        counted(|_| Err("No shared gateway was found for this profile".to_owned()));
    let (_sup, rx, clock) = start(resolve, false);
    assert_eq!(
        stopped_reason(&rx),
        "Could not connect to the shared gateway after 7 attempts. Last problem: No shared gateway was found for this profile. Close and reopen the app to try again."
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
    assert_eq!(stopped_reason(&rx), "Disconnected from the shared gateway.");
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
        None,
        resolve,
        clock.clone(),
        Arc::new(move |state: &EngineState| {
            let _ = tx.send(state.clone());
        }),
    );
    assert_eq!(
        stopped_reason(&rx),
        "stop. Close and reopen the app to try again."
    );
    let waits = clock.waits.lock().expect("waits").clone();
    assert_eq!(waits, [1, 2, 4].map(Duration::from_secs));
}

#[test]
fn only_a_connected_run_can_reset_the_backoff() {
    let (resolve, _) = counted(|n| Ok((loopback(), ticket(n))));
    let clock = Arc::new(SteadyClock::default());
    let (tx, rx) = channel();
    let mut sup = Supervisor::attach(
        None,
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
