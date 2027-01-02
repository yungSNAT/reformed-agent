// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::cell::UnsafeCell;
use std::hint;
use std::io;
use std::mem::{self, MaybeUninit};
use std::os::fd::RawFd;
use std::ptr;
use std::sync::atomic::{compiler_fence, AtomicBool, AtomicI32, AtomicU32, Ordering};

const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
const TERMIOS_MAX_ATTEMPTS: usize = 4;

const STATE_SHIFT: u32 = 30;
#[cfg(test)]
const STATE_MASK: u32 = 0b11 << STATE_SHIFT;

const IDLE: u32 = 0;
const ARMING: u32 = 1 << STATE_SHIFT;
const ACTIVE: u32 = 2 << STATE_SHIFT;
const DISARMING: u32 = 3 << STATE_SHIFT;

struct SyncCell<T>(UnsafeCell<MaybeUninit<T>>);

// SAFETY: Written exclusively whilst `STATE` is `ARMING` (reader count 0).
// Read only whilst holding a reader count under `ACTIVE` or `DISARMING`
// (published with Release/Acquire orderings); `Drop` waits for reader count 0
// before returning to `IDLE`.
unsafe impl<T: Send> Sync for SyncCell<T> {}

static STATE: AtomicU32 = AtomicU32::new(IDLE);
static SAVED_FD: AtomicI32 = AtomicI32::new(-1);
static SIGNAL_INTERRUPTED: AtomicBool = AtomicBool::new(false);
static SAVED_TERMIOS: SyncCell<libc::termios> = SyncCell(UnsafeCell::new(MaybeUninit::uninit()));
static PREV_ACTIONS: [SyncCell<libc::sigaction>; 3] = [
    SyncCell(UnsafeCell::new(MaybeUninit::uninit())),
    SyncCell(UnsafeCell::new(MaybeUninit::uninit())),
    SyncCell(UnsafeCell::new(MaybeUninit::uninit())),
];
static INSTALLED: [AtomicBool; 3] = [
    AtomicBool::new(false),
    AtomicBool::new(false),
    AtomicBool::new(false),
];

struct SignalMaskGuard(libc::sigset_t);

impl SignalMaskGuard {
    fn block() -> Self {
        let block_set = signal_set();
        // SAFETY: `block_set` is initialised by `signal_set()` and `old_set` is writable.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            let mut old_set: libc::sigset_t = mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, &block_set, &mut old_set);
            Self(old_set)
        }
    }
}

impl Drop for SignalMaskGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` was populated by `pthread_sigmask`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, ptr::null_mut());
        }
    }
}

/// Hides typing at a terminal until dropped or terminated by `SIGINT`/`SIGTERM`/`SIGHUP`.
pub(super) struct HiddenTyping {
    fd: RawFd,
    before: libc::termios,
    owns_signals: bool,
}

impl HiddenTyping {
    /// Returns `None` when standard input is not a terminal.
    pub(super) fn start() -> Option<Self> {
        Self::start_on(libc::STDIN_FILENO)
    }

    pub(super) fn fd(&self) -> RawFd {
        self.fd
    }

    fn start_on(fd: RawFd) -> Option<Self> {
        Self::start_with(fd, apply_termios)
    }

    fn start_with(fd: RawFd, apply: impl FnOnce(RawFd, &libc::termios) -> bool) -> Option<Self> {
        // Stops a background program until `fg`, so it never copies the shell's own settings.
        // SAFETY: `tcflow` rejects invalid or non-terminal descriptors.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::tcflow(fd, libc::TCOON);
        }
        let before = read_termios(fd)?;
        let mut hidden = before;
        hidden.c_lflag &= !libc::ECHO;
        // A shell shows typing again when Ctrl+Z stops the program, and keeps showing it after `fg`.
        hidden.c_cc[libc::VSUSP] = libc::_POSIX_VDISABLE;
        let _mask = SignalMaskGuard::block();
        let owns_signals = arm_signals(fd, before);
        // Stay in `ARMING` whilst hiding echo so another thread's handler cannot
        // restore the terminal before `apply` disables ECHO.
        if !apply(fd, &hidden) {
            if owns_signals {
                restore_signals(None);
                STATE.store(IDLE, Ordering::Release);
            }
            return None;
        }
        if owns_signals {
            STATE.store(ACTIVE, Ordering::Release);
        }
        Some(Self {
            fd,
            before,
            owns_signals,
        })
    }
}

impl Drop for HiddenTyping {
    fn drop(&mut self) {
        let _mask = SignalMaskGuard::block();
        if self.owns_signals {
            STATE.fetch_or(DISARMING, Ordering::AcqRel);
            let _ = apply_termios(self.fd, &self.before);
            restore_signals(None);
            while STATE
                .compare_exchange_weak(DISARMING, IDLE, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                hint::spin_loop();
            }
        } else {
            let _ = apply_termios(self.fd, &self.before);
        }
    }
}

fn errno_ptr() -> *mut libc::c_int {
    // SAFETY: Each platform returns a valid thread-local pointer to `errno`
    // and is async-signal-safe.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "dragonfly"))]
        {
            libc::__errno_location()
        }
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
        {
            libc::__error()
        }
        #[cfg(any(target_os = "netbsd", target_os = "openbsd"))]
        {
            libc::__errno()
        }
    }
}

fn get_errno() -> libc::c_int {
    // SAFETY: `errno_ptr()` returns a valid thread-local pointer.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { *errno_ptr() }
}

fn set_errno(err: libc::c_int) {
    // SAFETY: `errno_ptr()` returns a valid thread-local pointer.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        *errno_ptr() = err;
    }
}

fn signal_set() -> libc::sigset_t {
    // SAFETY: `sigemptyset` initialises `set` before `sigaddset` adds valid signals.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        let mut set: libc::sigset_t = mem::zeroed();
        libc::sigemptyset(&mut set);
        for &signal in &SIGNALS {
            libc::sigaddset(&mut set, signal);
        }
        set
    }
}

fn retry_eintr(mut op: impl FnMut() -> libc::c_int) -> bool {
    for _ in 0..TERMIOS_MAX_ATTEMPTS {
        if op() == 0 {
            return true;
        }
        if get_errno() != libc::EINTR {
            return false;
        }
    }
    false
}

fn read_termios(fd: RawFd) -> Option<libc::termios> {
    let mut termios = MaybeUninit::<libc::termios>::uninit();
    // SAFETY: `termios` is writable and is initialised only when `tcgetattr` returns 0.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = retry_eintr(|| unsafe { libc::tcgetattr(fd, termios.as_mut_ptr()) });
    // SAFETY: `ok` confirms `tcgetattr` returned 0 and initialised `termios`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    ok.then(|| unsafe { termios.assume_init() })
}

fn apply_termios(fd: RawFd, termios: &libc::termios) -> bool {
    // SAFETY: `termios` is initialised and `tcsetattr` is async-signal-safe;
    // invalid or non-terminal descriptors are rejected.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    retry_eintr(|| unsafe { libc::tcsetattr(fd, libc::TCSANOW, termios) })
}

fn arm_signals(fd: RawFd, before: libc::termios) -> bool {
    if STATE
        .compare_exchange(IDLE, ARMING, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    SAVED_FD.store(fd, Ordering::Relaxed);
    SIGNAL_INTERRUPTED.store(false, Ordering::Release);
    // SAFETY: `STATE` is `ARMING` with reader count 0, giving exclusive write access.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        (*SAVED_TERMIOS.0.get()).write(before);
    }
    save_previous_actions();
    install_handlers();
    true
}

fn acquire_reader_or_wait() -> bool {
    loop {
        // Shift down so a `>>` -> `<<` mutant collapses to `0` (IDLE) instead of
        // misclassifying `IDLE` as `DISARMING` and spinning indefinitely.
        match STATE.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            match cur >> STATE_SHIFT {
                2 => Some(cur + 1),
                _ => None,
            }
        }) {
            Ok(_) => break true,
            Err(cur) => match cur >> STATE_SHIFT {
                1 | 3 => hint::spin_loop(),
                _ => break false,
            },
        }
    }
}

fn forward_if_disarmed(signal: libc::c_int) -> bool {
    let Some(handler) = present_action(signal) else {
        return false;
    };
    if [handler_addr(), libc::SIG_IGN].contains(&handler) {
        return false;
    }
    // SAFETY: `raise` is async-signal-safe; confirmed our handler is not
    // installed and the restored disposition is not `SIG_IGN`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        libc::raise(signal);
    }
    true
}

fn zero_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid mutable reference inside `bytes`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            ptr::write_volatile(byte, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

fn interrupted_error() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "secret input interrupted")
}

fn read_one_byte(fd: RawFd) -> io::Result<Option<u8>> {
    let mut byte = 0u8;
    // SAFETY: `byte` is a writable 1-byte stack buffer; `fd` is open for reading.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let n = unsafe { libc::read(fd, (&mut byte as *mut u8).cast::<libc::c_void>(), 1) };
    match n {
        ..0 => Err(io::Error::last_os_error()),
        0 => Ok(None),
        _ => Ok(Some(byte)),
    }
}

fn utf8_or_zero(buf: Vec<u8>) -> io::Result<String> {
    String::from_utf8(buf).map_err(|err| {
        let mut bytes = err.into_bytes();
        zero_bytes(&mut bytes);
        io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )
    })
}

/// Reads a single line from `fd` without silently retrying signal-cancelled
/// reads, retrying benign `EINTR` (for example `SIGWINCH`) and zeroing partial
/// bytes on interruption or invalid UTF-8.
pub(super) fn read_line_interruptible(fd: RawFd) -> io::Result<String> {
    read_line_with(fd, read_one_byte, || {
        SIGNAL_INTERRUPTED.load(Ordering::Acquire)
    })
}

fn zero_err(buf: &mut [u8], err: io::Error) -> io::Error {
    zero_bytes(buf);
    err
}

const MAX_SECRET_LINE_BYTES: usize = 64 * 1024;

fn read_line_with(
    fd: RawFd,
    mut read_byte: impl FnMut(RawFd) -> io::Result<Option<u8>>,
    mut interrupted: impl FnMut() -> bool,
) -> io::Result<String> {
    let mut buf = Vec::with_capacity(64);
    loop {
        if interrupted() {
            return Err(zero_err(&mut buf, interrupted_error()));
        }
        match read_byte(fd) {
            Ok(None) => break,
            Ok(Some(byte)) => {
                if buf.len() == MAX_SECRET_LINE_BYTES {
                    let err = io::Error::new(
                        io::ErrorKind::InvalidData,
                        "secret input exceeds maximum length",
                    );
                    return Err(zero_err(&mut buf, err));
                }
                buf.push(byte);
                if byte == b'\n' {
                    break;
                }
            }
            Err(err) => match (err.raw_os_error(), interrupted()) {
                (Some(libc::EINTR), false) => continue,
                (_, true) => return Err(zero_err(&mut buf, interrupted_error())),
                (_, false) => return Err(zero_err(&mut buf, err)),
            },
        }
    }
    if interrupted() {
        return Err(zero_err(&mut buf, interrupted_error()));
    }
    utf8_or_zero(buf)
}

fn save_previous_actions() {
    for (idx, &signal) in SIGNALS.iter().enumerate() {
        let prev = query_action(signal).filter(|action| action.sa_sigaction != libc::SIG_IGN);
        if let Some(prev) = prev {
            // SAFETY: `STATE` is `ARMING` with reader count 0, giving exclusive write access.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                (*PREV_ACTIONS[idx].0.get()).write(prev);
            }
            INSTALLED[idx].store(true, Ordering::Release);
        } else {
            INSTALLED[idx].store(false, Ordering::Release);
        }
    }
}

fn install_handlers() {
    // SAFETY: An all-zero `sigaction` is valid before setting fields and `sa_mask`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut action: libc::sigaction = unsafe { mem::zeroed() };
    action.sa_sigaction = handler_addr();
    action.sa_flags = 0;
    action.sa_mask = signal_set();
    for (idx, &signal) in SIGNALS.iter().enumerate() {
        if INSTALLED[idx].load(Ordering::Acquire) {
            // SAFETY: The handler takes one `c_int` without `SA_SIGINFO` and uses
            // only async-signal-safe calls; a null old action is allowed.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let ok = unsafe { libc::sigaction(signal, &action, ptr::null_mut()) } == 0;
            INSTALLED[idx].store(ok, Ordering::Release);
        }
    }
}

fn restore_signals(delivered: Option<libc::c_int>) -> bool {
    let mut reraise = false;
    for (idx, &signal) in SIGNALS.iter().enumerate() {
        if !INSTALLED[idx].load(Ordering::Acquire) {
            continue;
        }
        // SAFETY: `PREV_ACTIONS[idx]` was initialised before `STATE` became
        // `ACTIVE` and is immutable whilst `ACTIVE` or `DISARMING`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let prev_ptr = unsafe { (*PREV_ACTIONS[idx].0.get()).as_ptr() };
        // SAFETY: `prev_ptr` points to an initialised `libc::sigaction`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let prev_handler = unsafe { (*prev_ptr).sa_sigaction };
        let current = present_action(signal);
        if current == Some(handler_addr()) {
            // SAFETY: `prev_ptr` is valid and `sigaction` is async-signal-safe.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                libc::sigaction(signal, prev_ptr, ptr::null_mut());
            }
            if delivered == Some(signal) {
                reraise = true;
            }
        } else if delivered == Some(signal) && current == Some(prev_handler) {
            reraise = true;
        }
    }
    reraise
}

extern "C" fn restore_termios_on_signal(signal: libc::c_int) {
    let saved_errno = get_errno();
    if !acquire_reader_or_wait() {
        set_errno(saved_errno);
        let _ = forward_if_disarmed(signal);
        set_errno(saved_errno);
        return;
    }
    let fd = SAVED_FD.load(Ordering::Relaxed);
    // SAFETY: Holding a reader count prevents `Drop` from leaving `DISARMING`,
    // so `SAVED_TERMIOS` is initialised and immutable here.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let saved = unsafe { (*SAVED_TERMIOS.0.get()).as_ptr().read() };
    SIGNAL_INTERRUPTED.store(true, Ordering::Release);
    let _ = apply_termios(fd, &saved);
    let reraise = restore_signals(Some(signal));
    STATE.fetch_sub(1, Ordering::Release);
    set_errno(saved_errno);
    if reraise {
        // SAFETY: `raise` is async-signal-safe; `restore_signals` confirmed the
        // previous disposition is installed before returning `true`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::raise(signal);
        }
        set_errno(saved_errno);
    }
}

fn handler_addr() -> libc::sighandler_t {
    restore_termios_on_signal as *const () as libc::sighandler_t
}

fn query_action(signal: libc::c_int) -> Option<libc::sigaction> {
    // SAFETY: An all-zero `sigaction` is a valid initial value.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut action: libc::sigaction = unsafe { mem::zeroed() };
    // SAFETY: A null new action only reads the disposition; `action` is writable.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let result = unsafe { libc::sigaction(signal, ptr::null(), &mut action) };
    (result == 0).then_some(action)
}

fn present_action(signal: libc::c_int) -> Option<libc::sighandler_t> {
    query_action(signal).map(|action| action.sa_sigaction)
}

#[cfg(test)]
#[path = "unix_tests.rs"]
mod tests;
