// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[path = "unix_pty_tests.rs"]
mod pty_tests;

use std::io;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use super::{
    acquire_reader_or_wait, apply_termios, forward_if_disarmed, get_errno, handler_addr,
    present_action, query_action, read_line_interruptible, read_line_with, read_one_byte,
    restore_signals, restore_termios_on_signal, retry_eintr, set_errno, zero_bytes, HiddenTyping,
    ACTIVE, ARMING, DISARMING, IDLE, MAX_SECRET_LINE_BYTES, SIGNALS, SIGNAL_INTERRUPTED, STATE,
    STATE_MASK, STATE_SHIFT,
};

const _: () = assert!(
    STATE_MASK != 0
        && IDLE == 0
        && (IDLE >> STATE_SHIFT) == 0
        && ARMING != 0
        && (ARMING >> STATE_SHIFT) == 1
        && ACTIVE != 0
        && (ACTIVE >> STATE_SHIFT) == 2
        && DISARMING != 0
        && (DISARMING >> STATE_SHIFT) == 3
        && ARMING != ACTIVE
        && ARMING != DISARMING
        && ACTIVE != DISARMING
        && (ARMING & STATE_MASK) == ARMING
        && (ACTIVE & STATE_MASK) == ACTIVE
        && (DISARMING & STATE_MASK) == DISARMING
);

const SENTINEL_ERRNO: libc::c_int = libc::EIO;

pub(super) static TEST_LOCK: Mutex<()> = Mutex::new(());
pub(super) static CUSTOM_HITS: AtomicUsize = AtomicUsize::new(0);
static OTHER_HITS: AtomicUsize = AtomicUsize::new(0);
static HANDLER_ERRNO: AtomicUsize = AtomicUsize::new(0);

pub(super) extern "C" fn record_signal(_signal: libc::c_int) {
    HANDLER_ERRNO.store(get_errno() as usize, Ordering::SeqCst);
    CUSTOM_HITS.fetch_add(1, Ordering::SeqCst);
}

extern "C" fn other_handler(_signal: libc::c_int) {
    OTHER_HITS.fetch_add(1, Ordering::SeqCst);
}

pub(super) struct PtyPair {
    pub(super) master: OwnedFd,
    pub(super) slave: OwnedFd,
}

pub(super) struct ActionGuard {
    pub(super) signal: libc::c_int,
    pub(super) previous: libc::sigaction,
}

impl ActionGuard {
    pub(super) fn install(signal: libc::c_int, handler: libc::sighandler_t) -> Self {
        let previous = query_action(signal).expect("query previous sigaction");
        // SAFETY: An all-zero `sigaction` is valid before setting `sa_sigaction` and `sa_mask`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let mut action: libc::sigaction = unsafe { mem::zeroed() };
        // SAFETY: `sa_mask` is initialised with `sigemptyset`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
        }
        action.sa_sigaction = handler;
        // SAFETY: `handler` is async-signal-safe or `SIG_IGN`/`SIG_DFL`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        assert_eq!(
            unsafe { libc::sigaction(signal, &action, ptr::null_mut()) },
            0,
            "install test sigaction failed"
        );
        Self { signal, previous }
    }
}

impl Drop for ActionGuard {
    fn drop(&mut self) {
        // SAFETY: `self.previous` was returned by `sigaction`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::sigaction(self.signal, &self.previous, ptr::null_mut());
        }
    }
}

struct ReaderRelease;

impl Drop for ReaderRelease {
    fn drop(&mut self) {
        STATE.fetch_sub(1, Ordering::Release);
    }
}

pub(super) fn open_pty() -> PtyPair {
    let mut master_raw: RawFd = -1;
    let mut slave_raw: RawFd = -1;
    // SAFETY: `master_raw` and `slave_raw` are writable; return value is
    // asserted zero before wrapping both descriptors in `OwnedFd`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        assert_eq!(
            libc::openpty(
                &mut master_raw,
                &mut slave_raw,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            ),
            0,
            "openpty failed"
        );
        PtyPair {
            master: OwnedFd::from_raw_fd(master_raw),
            slave: OwnedFd::from_raw_fd(slave_raw),
        }
    }
}

pub(super) fn get_termios(fd: RawFd) -> libc::termios {
    let mut termios = mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: `termios` is writable; return value is asserted zero before `assume_init`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        assert_eq!(
            libc::tcgetattr(fd, termios.as_mut_ptr()),
            0,
            "tcgetattr failed"
        );
        termios.assume_init()
    }
}

pub(super) fn set_echo_on(fd: RawFd) {
    let mut termios = get_termios(fd);
    termios.c_lflag |= libc::ECHO;
    assert!(apply_termios(fd, &termios), "tcsetattr ECHO on failed");
}

pub(super) fn pipe_pair() -> (OwnedFd, OwnedFd) {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` holds 2 writable descriptors.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "pipe failed");
    // SAFETY: Descriptors returned by `pipe` are valid and owned here.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

fn assert_state_active() {
    let state = STATE.load(Ordering::Acquire);
    // Reset before asserting so unwinding `guard` cannot spin if a mutant corrupts `STATE`.
    STATE.store(ACTIVE, Ordering::Release);
    assert_eq!(state, ACTIVE, "expected ACTIVE after handler");
}

fn wait_for_state_masked(expected: u32, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if (STATE.load(Ordering::Acquire) & STATE_MASK) == expected {
            return true;
        }
        thread::sleep(Duration::from_millis(1));
    }
    (STATE.load(Ordering::Acquire) & STATE_MASK) == expected
}

#[test]
fn drop_restores_termios_and_previous_handlers() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);
    let before = get_termios(slave_fd);
    let prev: Vec<_> = SIGNALS.iter().map(|&s| (s, present_action(s))).collect();

    let guard = HiddenTyping::start_on(slave_fd).expect("start_on PTY");
    assert_eq!(guard.fd(), slave_fd);
    assert_eq!(STATE.load(Ordering::Acquire), ACTIVE);
    for &(sig, _) in &prev {
        assert_eq!(present_action(sig), Some(handler_addr()));
    }
    assert_eq!(get_termios(slave_fd).c_lflag & libc::ECHO, 0);

    drop(guard);
    assert_eq!(STATE.load(Ordering::Acquire), IDLE);
    for (sig, expected) in prev {
        assert_eq!(present_action(sig), expected);
    }
    let after = get_termios(slave_fd);
    assert_ne!(
        after.c_lflag & libc::ECHO,
        0,
        "ECHO must be restored on drop"
    );
    assert_eq!(after.c_cc[libc::VSUSP], before.c_cc[libc::VSUSP]);
}

#[test]
fn termios_failure_rolls_back_signals_and_state() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);
    let prev: Vec<_> = SIGNALS.iter().map(|&s| (s, present_action(s))).collect();

    assert!(HiddenTyping::start_with(slave_fd, |_, _| false).is_none());
    assert_eq!(STATE.load(Ordering::Acquire), IDLE);
    for (sig, expected) in &prev {
        assert_eq!(present_action(*sig), *expected);
    }

    // Nested `ARMING` owner must not clear `STATE` or restore signals on apply failure.
    STATE.store(ARMING, Ordering::Release);
    assert!(HiddenTyping::start_with(slave_fd, |_, _| false).is_none());
    assert_eq!(STATE.load(Ordering::Acquire), ARMING);
    STATE.store(IDLE, Ordering::Release);
}

#[test]
fn signal_restores_termios_errno_and_previous_handler() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let _prev_int = ActionGuard::install(
        libc::SIGINT,
        record_signal as *const () as libc::sighandler_t,
    );
    CUSTOM_HITS.store(0, Ordering::SeqCst);
    HANDLER_ERRNO.store(0, Ordering::SeqCst);

    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);
    let before = get_termios(slave_fd);
    let guard = HiddenTyping::start_on(slave_fd).expect("start_on PTY");

    set_errno(SENTINEL_ERRNO);
    // SAFETY: Raises `SIGINT`, which restores termios, `errno` and the custom handler.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    assert_eq!(
        unsafe { libc::raise(libc::SIGINT) },
        0,
        "raise SIGINT failed"
    );
    assert_state_active();
    assert!(SIGNAL_INTERRUPTED.load(Ordering::Acquire));
    assert_eq!(get_errno(), SENTINEL_ERRNO, "errno must be preserved");
    assert_eq!(
        HANDLER_ERRNO.load(Ordering::SeqCst),
        SENTINEL_ERRNO as usize,
        "previous handler must observe preserved errno"
    );
    assert_eq!(CUSTOM_HITS.load(Ordering::SeqCst), 1);
    assert_eq!(
        present_action(libc::SIGINT),
        Some(record_signal as *const () as libc::sighandler_t)
    );
    let after = get_termios(slave_fd);
    assert_ne!(after.c_lflag & libc::ECHO, 0, "ECHO must be restored");
    assert_eq!(after.c_cc[libc::VSUSP], before.c_cc[libc::VSUSP]);
    drop(guard);
    assert_eq!(STATE.load(Ordering::Acquire), IDLE);
}

#[test]
fn concurrent_drop_restoration_still_reraises_previous_handler() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let _prev_int = ActionGuard::install(
        libc::SIGINT,
        record_signal as *const () as libc::sighandler_t,
    );
    CUSTOM_HITS.store(0, Ordering::SeqCst);

    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);
    let guard = HiddenTyping::start_on(slave_fd).expect("start_on PTY");

    assert!(!restore_signals(None), "Drop path must not request reraise");
    restore_termios_on_signal(libc::SIGINT);
    assert_state_active();
    assert_eq!(CUSTOM_HITS.load(Ordering::SeqCst), 1);
    assert_ne!(get_termios(slave_fd).c_lflag & libc::ECHO, 0);
    drop(guard);
    assert_eq!(STATE.load(Ordering::Acquire), IDLE);
}

#[test]
fn sig_ign_is_preserved_without_installing_handler() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let _prev_int = ActionGuard::install(libc::SIGINT, libc::SIG_IGN);
    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);

    let guard = HiddenTyping::start_on(slave_fd).expect("start_on PTY");
    assert_eq!(present_action(libc::SIGINT), Some(libc::SIG_IGN));
    assert_eq!(present_action(libc::SIGTERM), Some(handler_addr()));
    assert_eq!(present_action(libc::SIGHUP), Some(handler_addr()));
    drop(guard);
    assert_eq!(present_action(libc::SIGINT), Some(libc::SIG_IGN));
    assert_eq!(STATE.load(Ordering::Acquire), IDLE);
}

#[test]
fn replaced_handler_is_not_overwritten_or_reraised() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    OTHER_HITS.store(0, Ordering::SeqCst);
    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);
    let prev_int = query_action(libc::SIGINT).expect("query SIGINT");
    let prev_term = present_action(libc::SIGTERM);
    let _outer_int = ActionGuard {
        signal: libc::SIGINT,
        previous: prev_int,
    };
    let other = other_handler as *const () as libc::sighandler_t;
    {
        let guard = HiddenTyping::start_on(slave_fd).expect("start_on PTY");
        let _replaced = ActionGuard::install(libc::SIGINT, other);
        let _term_restored = ActionGuard::install(libc::SIGTERM, prev_term.expect("prev SIGTERM"));
        restore_termios_on_signal(libc::SIGINT);
        assert_state_active();
        assert_eq!(OTHER_HITS.load(Ordering::SeqCst), 0);
        assert_eq!(present_action(libc::SIGINT), Some(other));
        assert_eq!(present_action(libc::SIGTERM), prev_term);
        assert_ne!(get_termios(slave_fd).c_lflag & libc::ECHO, 0);
        drop(_term_restored);
        drop(guard);
        // SAFETY: Confirms the replacement handler stays active and executes.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0, "raise SIGINT");
        assert_eq!(OTHER_HITS.load(Ordering::SeqCst), 1);
    }
    drop(_outer_int);
    assert_eq!(present_action(libc::SIGINT), Some(prev_int.sa_sigaction));
    assert_eq!(STATE.load(Ordering::Acquire), IDLE);
}

#[test]
fn idle_handler_respects_sig_ign_and_forwards_other_dispositions() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    assert_eq!(STATE.load(Ordering::Acquire), IDLE);
    assert!(!forward_if_disarmed(0));
    {
        let _self_handler = ActionGuard::install(libc::SIGINT, handler_addr());
        assert!(!forward_if_disarmed(libc::SIGINT));
    }
    {
        let _ign = ActionGuard::install(libc::SIGINT, libc::SIG_IGN);
        assert!(!forward_if_disarmed(libc::SIGINT));
        set_errno(SENTINEL_ERRNO);
        restore_termios_on_signal(libc::SIGINT);
        assert_eq!(get_errno(), SENTINEL_ERRNO);
    }
    {
        let _custom = ActionGuard::install(
            libc::SIGINT,
            record_signal as *const () as libc::sighandler_t,
        );
        CUSTOM_HITS.store(0, Ordering::SeqCst);
        HANDLER_ERRNO.store(0, Ordering::SeqCst);
        assert!(forward_if_disarmed(libc::SIGINT));
        assert_eq!(CUSTOM_HITS.load(Ordering::SeqCst), 1);
        set_errno(SENTINEL_ERRNO);
        restore_termios_on_signal(libc::SIGINT);
        assert_eq!(CUSTOM_HITS.load(Ordering::SeqCst), 2);
        assert_eq!(
            HANDLER_ERRNO.load(Ordering::SeqCst),
            SENTINEL_ERRNO as usize
        );
        assert_eq!(get_errno(), SENTINEL_ERRNO);
    }
    assert_eq!(STATE.load(Ordering::Acquire), IDLE);
}

#[test]
fn zero_bytes_clears_buffer() {
    let mut buf = [0x41u8, 0x42, 0x00, 0xff];
    zero_bytes(&mut buf);
    assert_eq!(buf, [0u8; 4]);
}

#[test]
fn wait_during_arming_and_disarming() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let finished = AtomicBool::new(false);
    STATE.store(ARMING, Ordering::Release);
    thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            let acquired = acquire_reader_or_wait();
            finished.store(true, Ordering::Release);
            acquired
        });
        thread::sleep(Duration::from_millis(10));
        assert!(!finished.load(Ordering::Acquire), "must wait in ARMING");
        STATE.store(ACTIVE, Ordering::Release);
        assert!(waiter.join().expect("join arming waiter"));
        assert_eq!(STATE.fetch_sub(1, Ordering::AcqRel), ACTIVE + 1);
    });

    finished.store(false, Ordering::Release);
    let _custom = ActionGuard::install(
        libc::SIGTERM,
        record_signal as *const () as libc::sighandler_t,
    );
    CUSTOM_HITS.store(0, Ordering::SeqCst);
    STATE.store(DISARMING, Ordering::Release);
    thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            restore_termios_on_signal(libc::SIGTERM);
            finished.store(true, Ordering::Release);
        });
        thread::sleep(Duration::from_millis(10));
        assert!(!finished.load(Ordering::Acquire), "must wait in DISARMING");
        STATE.store(IDLE, Ordering::Release);
        waiter.join().expect("join disarming waiter");
    });
    assert_eq!(CUSTOM_HITS.load(Ordering::SeqCst), 1);
}

#[test]
fn drop_waits_for_inflight_signal_reader() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);
    let guard = HiddenTyping::start_on(slave_fd).expect("start_on PTY");

    // Hold a synthetic reader count so `Drop` must spin in `DISARMING`.
    STATE.fetch_add(1, Ordering::AcqRel);
    let release = ReaderRelease;
    let dropper = thread::spawn(move || drop(guard));
    let saw_disarming = wait_for_state_masked(DISARMING, Duration::from_secs(2));
    drop(release);
    dropper.join().expect("join dropper");
    assert!(
        saw_disarming,
        "Drop must wait in DISARMING while reader held"
    );
    assert_eq!(STATE.load(Ordering::Acquire), IDLE);
}

#[test]
fn nested_guard_keeps_first_signal_owner() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let first_pty = open_pty();
    let second_pty = open_pty();
    set_echo_on(first_pty.slave.as_raw_fd());
    set_echo_on(second_pty.slave.as_raw_fd());
    let prev_int = present_action(libc::SIGINT);

    let first = HiddenTyping::start_on(first_pty.slave.as_raw_fd()).expect("first guard");
    let second = HiddenTyping::start_on(second_pty.slave.as_raw_fd()).expect("second guard");
    assert!(!second.owns_signals, "second guard must not claim signals");
    drop(second);

    assert_eq!(STATE.load(Ordering::Acquire), ACTIVE);
    assert_eq!(present_action(libc::SIGINT), Some(handler_addr()));
    assert_ne!(
        get_termios(second_pty.slave.as_raw_fd()).c_lflag & libc::ECHO,
        0
    );
    drop(first);
    assert_eq!(STATE.load(Ordering::Acquire), IDLE);
    assert_eq!(present_action(libc::SIGINT), prev_int);
}

#[test]
fn non_terminal_fd_returns_none() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let (read_fd, _write_fd) = pipe_pair();
    assert!(HiddenTyping::start_on(read_fd.as_raw_fd()).is_none());
    // SAFETY: An all-zero `libc::termios` is valid to pass to `tcsetattr`,
    // which rejects the pipe descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let zeroed: libc::termios = unsafe { mem::zeroed() };
    assert!(!apply_termios(read_fd.as_raw_fd(), &zeroed));
}

#[test]
fn retry_eintr_retries_only_interrupted_calls() {
    let mut attempts = 0;
    assert!(retry_eintr(|| {
        attempts += 1;
        if attempts < 3 {
            set_errno(libc::EINTR);
            -1
        } else {
            0
        }
    }));
    assert_eq!(attempts, 3);

    let mut non_eintr = 0;
    assert!(!retry_eintr(|| {
        non_eintr += 1;
        set_errno(libc::ENOTTY);
        -1
    }));
    assert_eq!(non_eintr, 1);

    let mut exhausted = 0;
    assert!(!retry_eintr(|| {
        exhausted += 1;
        set_errno(libc::EINTR);
        -1
    }));
    assert_eq!(exhausted, 4);
}

#[test]
fn read_line_interruptible_handles_lines_eof_and_errors() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    SIGNAL_INTERRUPTED.store(false, Ordering::Release);
    let (read_fd, write_fd) = pipe_pair();
    let mut writer = std::fs::File::from(write_fd);
    std::io::Write::write_all(&mut writer, b"hunter2\ntail").expect("write pipe");
    drop(writer);
    assert_eq!(
        read_line_interruptible(read_fd.as_raw_fd()).unwrap(),
        "hunter2\n"
    );
    assert_eq!(
        read_line_interruptible(read_fd.as_raw_fd()).unwrap(),
        "tail"
    );

    let (bad_utf8_r, bad_utf8_w) = pipe_pair();
    let mut w2 = std::fs::File::from(bad_utf8_w);
    std::io::Write::write_all(&mut w2, b"\xff\n").expect("write invalid utf8");
    drop(w2);
    assert_eq!(
        read_line_interruptible(bad_utf8_r.as_raw_fd())
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        read_line_interruptible(-1).unwrap_err().raw_os_error(),
        Some(libc::EBADF)
    );
}

#[test]
fn read_line_retries_benign_eintr_and_cancels_on_signal() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let mut seq = [
        Ok(Some(b'a')),
        Err(io::Error::from_raw_os_error(libc::EINTR)),
        Ok(Some(b'b')),
        Ok(Some(b'\n')),
    ]
    .into_iter();
    let line = read_line_with(-1, |_| seq.next().unwrap_or(Ok(None)), || false)
        .expect("benign EINTR must retry");
    assert_eq!(line, "ab\n");

    let mut checks = 0;
    let res = read_line_with(
        -1,
        |_| Err(io::Error::from_raw_os_error(libc::EINTR)),
        || {
            checks += 1;
            checks >= 2
        },
    );
    assert_eq!(res.unwrap_err().kind(), io::ErrorKind::Interrupted);

    let (post_r, post_w) = pipe_pair();
    let mut w3 = std::fs::File::from(post_w);
    std::io::Write::write_all(&mut w3, b"\n").expect("write newline");
    drop(w3);
    let mut post_checks = 0;
    let post = read_line_with(post_r.as_raw_fd(), read_one_byte, || {
        post_checks += 1;
        post_checks >= 2
    });
    assert_eq!(post.unwrap_err().kind(), io::ErrorKind::Interrupted);

    SIGNAL_INTERRUPTED.store(true, Ordering::Release);
    let (int_r, _int_w) = pipe_pair();
    assert_eq!(
        read_line_interruptible(int_r.as_raw_fd())
            .unwrap_err()
            .kind(),
        io::ErrorKind::Interrupted
    );
    SIGNAL_INTERRUPTED.store(false, Ordering::Release);
}

#[test]
fn read_secret_with_covers_hidden_and_plain_paths() {
    let _lock = TEST_LOCK.lock().expect("test lock");
    let got = crate::secret_input::read_secret(&mut io::Cursor::new("  my-key  \n"))
        .expect("read_secret plain");
    assert_eq!(got, "my-key");

    let pty = open_pty();
    let slave_fd = pty.slave.as_raw_fd();
    set_echo_on(slave_fd);
    let mut master = std::fs::File::from(pty.master);

    let guard = HiddenTyping::start_on(slave_fd).expect("start_on PTY");
    std::io::Write::write_all(&mut master, b"  my\x1a-key  \n").expect("write secret");
    let hidden = crate::secret_input::read_secret_with(&mut io::empty(), Some(guard))
        .expect("read_secret_with non-empty");
    assert_eq!(hidden, "my-key");

    let guard = HiddenTyping::start_on(slave_fd).expect("start_on PTY");
    std::io::Write::write_all(&mut master, b"   \n").expect("write blank");
    let empty = crate::secret_input::read_secret_with(&mut io::empty(), Some(guard))
        .expect("read_secret_with empty");
    assert_eq!(empty, "");

    let guard = HiddenTyping::start_on(slave_fd).expect("start_on PTY");
    SIGNAL_INTERRUPTED.store(true, Ordering::Release);
    let err = crate::secret_input::read_secret_with(&mut io::empty(), Some(guard)).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    SIGNAL_INTERRUPTED.store(false, Ordering::Release);
}

#[test]
fn read_line_rejects_unbounded_input() {
    let mut reads = 0usize;
    let err = read_line_with(
        0,
        |_| {
            reads += 1;
            Ok(Some(b'x'))
        },
        || false,
    )
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert_eq!(reads, MAX_SECRET_LINE_BYTES + 1);
}
