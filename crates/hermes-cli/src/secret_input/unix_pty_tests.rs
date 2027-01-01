// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::process::ExitStatusExt;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use super::super::{read_line_interruptible, HiddenTyping, SAVED_FD, SIGNALS, SIGNAL_INTERRUPTED};
use super::{
    get_termios, open_pty, record_signal, set_echo_on, ActionGuard, CUSTOM_HITS, TEST_LOCK,
};

const CHILD_ENV: &str = "REFORMED_SECRET_ECHO_CHILD";
const READY_LINE: &str = "READY_SECRET_ECHO";

fn reset_termination_signals_to_default() {
    // SAFETY: An all-zero `sigaction` with `SIG_DFL` restores default termination
    // dispositions so inherited `SIG_IGN` from a parent test runner cannot hang the child.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_sigaction = libc::SIG_DFL;
        for &signal in &SIGNALS {
            assert_eq!(
                libc::sigaction(signal, &action, std::ptr::null_mut()),
                0,
                "reset child signal {signal} to SIG_DFL failed"
            );
        }
    }
}

fn spawn_child_waiting_on_pty(slave: &OwnedFd) -> (Child, BufReader<ChildStdout>) {
    let exe = std::env::current_exe().expect("current_exe");
    let child_slave = slave.try_clone().expect("clone PTY slave");
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "--nocapture",
            "secret_input::unix::tests::pty_tests::child_hide_and_wait",
        ])
        .env(CHILD_ENV, "1")
        .stdin(Stdio::from(File::from(child_slave)))
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("spawn child");

    let mut stdout = BufReader::new(child.stdout.take().expect("child stdout"));
    let mut line = String::new();
    let mut saw_ready = false;
    while stdout.read_line(&mut line).expect("read child stdout") > 0 {
        if line.trim() == READY_LINE {
            saw_ready = true;
            break;
        }
        line.clear();
    }
    assert!(saw_ready, "child must signal ready");
    (child, stdout)
}

fn assert_signal_restores_echo(signal: libc::c_int) {
    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);
    let before = get_termios(slave_fd);
    assert_ne!(
        before.c_lflag & libc::ECHO,
        0,
        "PTY must start with ECHO on"
    );

    let (mut child, _stdout) = spawn_child_waiting_on_pty(&pty.slave);
    let during = get_termios(slave_fd);
    assert_eq!(during.c_lflag & libc::ECHO, 0, "ECHO must be hidden");
    assert_eq!(during.c_cc[libc::VSUSP], libc::_POSIX_VDISABLE);

    let pid = child.id() as libc::pid_t;
    // SAFETY: `pid` is the live child we spawned.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    assert_eq!(unsafe { libc::kill(pid, signal) }, 0, "kill child failed");
    let status = child.wait().expect("wait child");
    assert_eq!(status.signal(), Some(signal), "child signal mismatch");

    let after = get_termios(slave_fd);
    assert_ne!(after.c_lflag & libc::ECHO, 0, "ECHO must be restored");
    assert_eq!(after.c_cc[libc::VSUSP], before.c_cc[libc::VSUSP]);
}

#[test]
fn child_hide_and_wait() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    reset_termination_signals_to_default();
    assert_eq!(SAVED_FD.load(Ordering::Relaxed), -1);
    let _guard = HiddenTyping::start().expect("PTY stdin must start HiddenTyping");
    println!("{READY_LINE}");
    let _ = io::stdout().flush();
    let mut buf = [0u8; 1];
    let _ = io::stdin().read(&mut buf);
}

#[test]
fn sigint_restores_pty_echo() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    assert_signal_restores_echo(libc::SIGINT);
}

#[test]
fn sigint_child_recovers_when_parent_ignores_sigint() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let _ign = ActionGuard::install(libc::SIGINT, libc::SIG_IGN);
    assert_signal_restores_echo(libc::SIGINT);
}

#[test]
fn sigterm_restores_pty_echo() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    assert_signal_restores_echo(libc::SIGTERM);
}

#[test]
fn sighup_restores_pty_echo() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    assert_signal_restores_echo(libc::SIGHUP);
}

#[test]
fn normal_child_return_restores_pty_echo() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);
    let before = get_termios(slave_fd);

    let (mut child, _stdout) = spawn_child_waiting_on_pty(&pty.slave);
    assert_eq!(get_termios(slave_fd).c_lflag & libc::ECHO, 0);
    let mut master = File::from(pty.master);
    master.write_all(b"\n").expect("write unblock byte");
    let status = child.wait().expect("wait child");
    assert!(status.success(), "child must exit 0, got {status:?}");

    let after = get_termios(slave_fd);
    assert_ne!(after.c_lflag & libc::ECHO, 0);
    assert_eq!(after.c_cc[libc::VSUSP], before.c_cc[libc::VSUSP]);
}

#[test]
fn returning_sigterm_handler_cancels_hidden_read() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let _prev_term = ActionGuard::install(
        libc::SIGTERM,
        record_signal as *const () as libc::sighandler_t,
    );
    CUSTOM_HITS.store(0, Ordering::SeqCst);
    SIGNAL_INTERRUPTED.store(true, Ordering::Release);

    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);
    let guard = HiddenTyping::start_on(slave_fd).expect("start_on PTY");
    assert!(
        !SIGNAL_INTERRUPTED.load(Ordering::Acquire),
        "start_on must clear SIGNAL_INTERRUPTED"
    );

    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        // SAFETY: Returns the current thread handle for `pthread_kill`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let tid = unsafe { libc::pthread_self() };
        tx.send(tid).expect("send tid");
        let mut line = String::new();
        let res = crate::secret_input::read_input(&mut io::empty(), Some(&guard), &mut line);
        (res, line)
    });

    let tid = rx.recv().expect("recv tid");
    thread::sleep(Duration::from_millis(25));
    // SAFETY: `tid` is the live reader thread joined below.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    assert_eq!(unsafe { libc::pthread_kill(tid, libc::SIGTERM) }, 0);
    let (res, line) = reader.join().expect("join reader");
    assert_eq!(res.unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert!(line.is_empty(), "interrupted secret line must stay empty");
    assert!(SIGNAL_INTERRUPTED.load(Ordering::Acquire));
    assert_eq!(CUSTOM_HITS.load(Ordering::SeqCst), 1);
    assert_ne!(get_termios(slave_fd).c_lflag & libc::ECHO, 0);

    let mut master = File::from(pty.master);
    master
        .write_all(b"after-signal\n")
        .expect("write post-signal bytes");
    let next = read_line_interruptible(slave_fd);
    assert_eq!(next.unwrap_err().kind(), io::ErrorKind::Interrupted);
    SIGNAL_INTERRUPTED.store(false, Ordering::Release);
}
