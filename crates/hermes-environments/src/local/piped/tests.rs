// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Signal actions belong to the whole process, so each test runs in a child
//! copy of this test binary.

use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::process::{getpid, getsid, kill_process, Pid, Signal};
use tokio::process::Command;
use tokio::signal::unix::{signal, SignalKind};

use super::interrupt::{kill_group_then_self, present_action, SIGNALS};
use super::PipedChild;
use crate::local::tests::{child_passed, child_test_command};

const SCRIPT_DIR: &str = "REFORMED_TEST_SCRIPT_DIR";

/// Writes `marker` soon after `release` appears, unless it is killed first. A
/// background process writes it, so killing only the shell is not enough.
const LATE_MARKER_SCRIPT: &str = "(echo > started; n=0; \
    until [ -e release ] || [ $n -ge 300 ]; do n=$((n+1)); sleep 0.1; done; \
    echo > marker) & wait";

fn script(text: &str) -> PipedChild {
    PipedChild::spawn(Command::new("/bin/sh").args(["-c", text])).unwrap()
}

fn set_action(signal: libc::c_int, action: libc::sighandler_t) {
    // SAFETY: callers pass SIG_DFL, SIG_IGN or `own_handler`, which does nothing.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let previous = unsafe { libc::signal(signal, action) };
    assert_ne!(previous, libc::SIG_ERR);
}

extern "C" fn own_handler(_signal: libc::c_int) {}

fn wait_for_file(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !path.exists() {
        assert!(Instant::now() < deadline, "no {}", path.display());
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[tokio::test]
async fn an_interrupt_kills_the_script_and_ends_this_process() {
    if let Some(dir) = std::env::var_os(SCRIPT_DIR) {
        let dir = Path::new(&dir);
        set_action(libc::SIGINT, libc::SIG_DFL);
        let mut command = Command::new("/bin/sh");
        command.args(["-c", LATE_MARKER_SCRIPT]).current_dir(dir);
        let child = PipedChild::spawn(&mut command).unwrap();
        std::fs::write(dir.join("guarded"), "").unwrap();
        child.wait().await.unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut child = child_test_command(
        "local::piped::tests::an_interrupt_kills_the_script_and_ends_this_process",
        &[(SCRIPT_DIR.into(), dir.path().into())],
    )
    .stdout(std::process::Stdio::null())
    .spawn()
    .unwrap();
    wait_for_file(&dir.path().join("started"));
    wait_for_file(&dir.path().join("guarded"));
    kill_process(Pid::from_child(&child), Signal::INT).unwrap();
    let status = child.wait().unwrap();
    std::fs::write(dir.path().join("release"), "").unwrap();
    assert_eq!(status.signal(), Some(libc::SIGINT), "{status}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!dir.path().join("marker").exists(), "the script ran on");
}

#[tokio::test]
async fn the_default_actions_are_back_once_a_script_ends() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_none() {
        assert!(child_passed(child_test_command(
            "local::piped::tests::the_default_actions_are_back_once_a_script_ends",
            &[],
        )));
        return;
    }
    let defaults = || {
        SIGNALS
            .into_iter()
            .filter(|&signal| present_action(signal) == Some(libc::SIG_DFL))
            .count()
    };
    for signal in SIGNALS {
        set_action(signal, libc::SIG_DFL);
    }
    let guarded = script("exit 3");
    let unguarded = script("exit 0");
    assert_eq!(defaults(), 0);
    assert!(unguarded.wait().await.unwrap().success());
    assert_eq!(defaults(), 0, "the first script lost its guard");
    assert_eq!(guarded.wait().await.unwrap().code(), Some(3));
    assert_eq!(defaults(), SIGNALS.len());

    let cancelled = script("sleep 30");
    assert_eq!(defaults(), 0);
    // A session of its own, so opening /dev/tty fails instead of stopping it.
    let pid = Pid::from_raw(cancelled.child.id().unwrap() as i32);
    assert_eq!(getsid(pid).ok(), pid);
    drop(cancelled);
    assert_eq!(defaults(), SIGNALS.len());
}

#[tokio::test]
async fn a_listener_added_during_a_script_gets_the_signal_once() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_none() {
        assert!(child_passed(child_test_command(
            "local::piped::tests::a_listener_added_during_a_script_gets_the_signal_once",
            &[],
        )));
        return;
    }
    // A signal raised without end would hang this process, so SIGALRM ends it.
    // SAFETY: alarm takes no pointer.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { libc::alarm(20) };
    set_action(libc::SIGINT, libc::SIG_DFL);
    let guarded = script("sleep 30");
    let mut interrupts = signal(SignalKind::interrupt()).unwrap();
    kill_process(getpid(), Signal::INT).unwrap();
    interrupts.recv().await.unwrap();
    let status = guarded.wait().await.unwrap();
    assert_eq!(status.signal(), Some(libc::SIGKILL), "{status}");
    let again = tokio::time::timeout(Duration::from_millis(200), interrupts.recv()).await;
    assert!(again.is_err(), "the signal came again");
}

#[tokio::test]
async fn a_handled_or_ignored_signal_keeps_its_action() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_none() {
        assert!(child_passed(child_test_command(
            "local::piped::tests::a_handled_or_ignored_signal_keeps_its_action",
            &[],
        )));
        return;
    }
    let own = own_handler as *const () as libc::sighandler_t;
    for action in [own, libc::SIG_IGN] {
        set_action(libc::SIGINT, action);
        let child = script("exit 0");
        assert_eq!(present_action(libc::SIGINT), Some(action));
        child.wait().await.unwrap();
        assert_eq!(present_action(libc::SIGINT), Some(action));
    }
}

#[test]
fn a_signal_with_its_default_action_is_raised_again() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_none() {
        assert!(child_passed(child_test_command(
            "local::piped::tests::a_signal_with_its_default_action_is_raised_again",
            &[],
        )));
        return;
    }
    // SAFETY: an all-zero signal set is valid, and every pointer is to a local.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let mut only: libc::sigset_t = std::mem::zeroed();
        let mut pending: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut only);
        libc::sigaddset(&mut only, libc::SIGTERM);
        // Blocked, the signal waits instead of ending this process.
        let blocked = libc::pthread_sigmask(libc::SIG_BLOCK, &only, std::ptr::null_mut());
        assert_eq!(blocked, 0);
        kill_group_then_self(libc::SIGTERM);
        libc::sigpending(&mut pending);
        assert_eq!(libc::sigismember(&pending, libc::SIGTERM), 1);
    }
}
