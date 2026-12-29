// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Opening the app without Keep running whilst a shared gateway has the profile but not its lock.

use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::sync::mpsc::Sender;
use std::sync::mpsc::channel;
use std::time::Duration;

use super::counted;
use super::hold_lock;
use super::loopback;
use super::next;
use super::ticket;
use crate::attach::claimed;
use crate::engine::Clock;
use crate::engine::EngineState;
use crate::engine::Event;
use crate::engine::Resolve;
use crate::engine::Supervisor;
use crate::engine::launch_tests::CHILD_WAIT;
use crate::engine::launch_tests::FastClock;

const PRIVATE_PORT: u16 = 1234;

/// Claims `home` as a shared gateway does at the beginning of its start. Dropping it lets go.
#[cfg(unix)]
pub(super) fn claim(home: &Path) -> super::HeldLock {
    super::hold_file(&home.join("gateway.lock"))
}

#[cfg(windows)]
pub(super) fn claim(
    home: &Path,
) -> (
    hermes_config::owner_only::local_pipe::Listener,
    tokio::runtime::Runtime,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let entered = runtime.enter();
    let pipe = hermes_config::owner_only::local_pipe::bind(home).expect("claim the profile");
    drop(entered);
    (pipe, runtime)
}

#[test]
fn a_profile_is_claimed_only_whilst_a_gateway_has_it() {
    let home = tempfile::tempdir().expect("profile");
    assert!(!claimed(home.path()));
    let gateway = claim(home.path());
    assert!(claimed(home.path()));
    drop(gateway);
    assert!(!claimed(home.path()));
    assert!(!claimed(&home.path().join("absent")));
}

#[cfg(unix)]
#[test]
fn a_profile_is_not_claimed_through_a_symlink() {
    let owner = tempfile::tempdir().expect("gateway profile");
    let other = tempfile::tempdir().expect("other profile");
    let _gateway = claim(owner.path());
    let lock = "gateway.lock";
    std::os::unix::fs::symlink(owner.path().join(lock), other.path().join(lock))
        .expect("link to the held lock");
    assert!(!claimed(other.path()));
}

#[cfg(unix)]
#[test]
fn a_profile_is_not_blocked_by_a_pipe_in_place_of_the_lock() {
    let home = tempfile::tempdir().expect("profile");
    let made = std::process::Command::new("mkfifo")
        .arg(home.path().join("gateway.lock"))
        .status()
        .expect("mkfifo");
    assert!(made.success(), "mkfifo failed");
    let path = home.path().to_owned();
    let (send, answer) = channel();
    std::thread::spawn(move || send.send(claimed(&path)));
    assert_eq!(answer.recv_timeout(Duration::from_secs(10)), Ok(false));
}

/// Whether the app joined the shared gateway, and the states that it went through.
struct Opened {
    supervisor: Supervisor,
    states: Receiver<EngineState>,
    joined: Receiver<()>,
}

impl Opened {
    fn new(home: &Path, resolve: Resolve, clock: Arc<dyn Clock>) -> Self {
        let config = crate::engine::launch_tests::fake_engine_config(
            home,
            "ready",
            PRIVATE_PORT,
            env!("CARGO_PKG_VERSION"),
            &[],
            Arc::new(Mutex::new(Vec::new())),
        );
        let (tx, states) = channel();
        let (moved, joined) = channel();
        let supervisor = Supervisor::private_or_join(
            config,
            resolve,
            clock,
            Arc::new(move |state: &EngineState| {
                let _ = tx.send(state.clone());
            }),
            Box::new(move || moved.send(()).expect("joined")),
        );
        Self {
            supervisor,
            states,
            joined,
        }
    }

    /// The port that the app dials, and whether it joined the shared gateway.
    fn dialled(&self) -> (u16, bool) {
        let (addr, ..) = std::iter::repeat_with(|| next(&self.states))
            .find_map(|state| state.dial_target())
            .expect("a gateway to dial");
        (addr.port(), self.joined.try_recv().is_ok())
    }
}

/// A clock whose waits last until the test ends them, so that the gateway can get further.
struct HeldClock {
    waiting: Sender<()>,
    go_on: Mutex<Receiver<()>>,
}

impl Clock for HeldClock {
    fn now(&self) -> Duration {
        Duration::ZERO
    }

    fn wait(&self, events: &Receiver<Event>, _: Duration) -> Option<Event> {
        let _ = self.waiting.send(());
        let _ = self.go_on.lock().expect("go on").recv_timeout(CHILD_WAIT);
        events.try_recv().ok()
    }
}

/// Opens the app beside a gateway that is starting, lets that gateway become `ready` or go away
/// once the app waits for it, and returns what the app dialled then.
fn after_the_start(ready: bool) -> (u16, bool) {
    let home = tempfile::tempdir().expect("profile");
    let mut claimed = Some(claim(home.path()));
    let (resolve, _) = counted(move |n| match n {
        1 => Err("no answer yet".to_owned()),
        _ => Ok((loopback(), ticket(n))),
    });
    let (waiting, waits) = channel();
    let (go_on, held) = channel();
    let clock = Arc::new(HeldClock {
        waiting,
        go_on: Mutex::new(held),
    });
    let opened = Opened::new(home.path(), resolve, clock);
    waits.recv_timeout(CHILD_WAIT).expect("the app to wait");
    let _lock = ready.then(|| hold_lock(home.path()));
    if !ready {
        claimed = None;
    }
    go_on.send(()).expect("go on");
    let dialled = opened.dialled();
    drop(claimed);
    dialled
}

/// The shared gateway takes the lock at the end of its start. A private one that took it first
/// would leave the shared one without safe storage for its messages.
#[test]
fn a_shared_gateway_that_is_still_starting_is_joined_once_it_is_ready() {
    assert_eq!(after_the_start(true), (loopback().port(), true));
}

#[test]
fn a_private_gateway_starts_once_the_shared_one_is_gone() {
    assert_eq!(after_the_start(false), (PRIVATE_PORT, false));
}

/// A gateway that found the lock taken when it started never takes it, so there is nothing to
/// wait for.
#[test]
fn a_ready_gateway_without_the_lock_does_not_hold_up_a_private_one() {
    let home = tempfile::tempdir().expect("profile");
    let _claimed = claim(home.path());
    let (resolve, _) = counted(|n| Ok((loopback(), ticket(n))));
    let clock = Arc::new(FastClock::default());
    let opened = Opened::new(home.path(), resolve, clock.clone());
    assert_eq!(opened.dialled(), (PRIVATE_PORT, false));
    assert!(clock.waits.lock().expect("waits").is_empty());
}

#[test]
fn a_claimed_gateway_that_refuses_permanently_is_not_still_starting() {
    let home = tempfile::tempdir().expect("profile");
    let _claimed = claim(home.path());
    let (resolve, calls) = counted(|_| Err("permanent: another profile".to_owned()));
    let clock = Arc::new(FastClock::default());
    let opened = Opened::new(home.path(), resolve, clock.clone());
    let reason = super::stopped_reason(&opened.states);
    assert!(reason.starts_with("another profile. "), "{reason}");
    assert!(reason.contains("Stop that gateway"));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(clock.waits.lock().expect("waits").is_empty());
    assert!(opened.joined.try_recv().is_err());
}

#[test]
fn a_shared_gateway_that_never_finishes_its_start_is_named() {
    let home = tempfile::tempdir().expect("profile");
    let _claimed = claim(home.path());
    let (resolve, calls) = counted(|_| Err("no answer yet".to_owned()));
    let clock = Arc::new(FastClock::default());
    let opened = Opened::new(home.path(), resolve, clock.clone());
    assert_eq!(
        next(&opened.states).message(),
        "The shared gateway did not finish starting. Stop that gateway with `reformed gateway stop`, then close and reopen the app to try again."
    );
    assert_eq!(calls.load(Ordering::SeqCst), 7);
    assert_eq!(clock.waits.lock().expect("waits").len(), 6);
}

#[test]
fn closing_the_app_ends_the_wait_for_a_shared_gateway() {
    let home = tempfile::tempdir().expect("profile");
    let _claimed = claim(home.path());
    let (resolve, _) = counted(|_| Err("no answer yet".to_owned()));
    let clock = Arc::new(FastClock {
        waits: Mutex::new(Vec::new()),
        stop_on_wait: true,
    });
    let mut opened = Opened::new(home.path(), resolve, clock.clone());
    opened.supervisor.stop();
    assert!(opened.states.try_recv().is_err(), "started a gateway");
    assert_eq!(clock.waits.lock().expect("waits").len(), 1);
}
