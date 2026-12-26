// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Kills a running script's process group when a signal ends this process.

use std::sync::atomic::{AtomicI32, Ordering};

pub(super) const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGHUP, libc::SIGTERM];

/// The guarded process group, or 0 when there is none.
static GROUP: AtomicI32 = AtomicI32::new(0);

/// Passes a signal that ends this process on to one process group. Drop it
/// before that group's leader is reaped, which frees the group ID.
pub(super) struct InterruptGuard;

impl InterruptGuard {
    /// Returns None when another group is guarded. A signal that is ignored or
    /// already has a handler keeps its action.
    pub(super) fn new(group: libc::pid_t) -> Option<Self> {
        GROUP
            .compare_exchange(0, group, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        for signal in SIGNALS {
            if present_action(signal) == Some(libc::SIG_DFL) {
                install_handler(signal);
            }
        }
        Some(Self)
    }
}

impl Drop for InterruptGuard {
    fn drop(&mut self) {
        for signal in SIGNALS {
            if present_action(signal) == Some(handler()) {
                // SAFETY: SIG_DFL is a valid action for each of these signals.
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                unsafe { libc::signal(signal, libc::SIG_DFL) };
            }
        }
        GROUP.store(0, Ordering::SeqCst);
    }
}

/// SA_RESETHAND has restored the default action by the time this runs, so the
/// raised signal ends this process when the handler returns. A listener added
/// since the guard keeps this handler and calls it on every signal. The signal
/// is then the listener's, and raising it would call both without end.
pub(super) extern "C" fn kill_group_then_self(signal: libc::c_int) {
    let group = GROUP.load(Ordering::SeqCst);
    // SAFETY: kill, raise and sigaction, which `present_action` calls, are
    // async-signal-safe and touch no memory of ours. `group` is a child's
    // process ID, so it is above 1 and its negative names that one group.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        if group != 0 {
            libc::kill(-group, libc::SIGKILL);
        }
        if present_action(signal) == Some(libc::SIG_DFL) {
            libc::raise(signal);
        }
    }
}

fn handler() -> libc::sighandler_t {
    kill_group_then_self as *const () as libc::sighandler_t
}

/// The signal's action, read without changing it.
pub(super) fn present_action(signal: libc::c_int) -> Option<libc::sighandler_t> {
    // SAFETY: an all-zero sigaction is a valid value.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: a null new action changes nothing, and `action` is writable.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let result = unsafe { libc::sigaction(signal, std::ptr::null(), &mut action) };
    (result == 0).then_some(action.sa_sigaction)
}

fn install_handler(signal: libc::c_int) {
    // SAFETY: an all-zero sigaction is a valid value with an empty mask.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = handler();
    action.sa_flags = libc::SA_RESETHAND;
    // SAFETY: the handler takes the one argument used without SA_SIGINFO and
    // is async-signal-safe; a null old action is allowed.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) };
}
