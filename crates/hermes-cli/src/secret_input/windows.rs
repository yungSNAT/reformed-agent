// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::Win32::System::Console::{
    GetConsoleMode, GetStdHandle, SetConsoleCtrlHandler, SetConsoleMode, ENABLE_ECHO_INPUT,
    STD_INPUT_HANDLE,
};

/// The console's input mode before typing was hidden.
static BEFORE: AtomicU32 = AtomicU32::new(0);

/// Hides typing at a console until dropped.
pub(super) struct HiddenTyping;

impl HiddenTyping {
    /// Returns `None` when standard input is not a console.
    pub(super) fn start() -> Option<Self> {
        let mut before = 0;
        // SAFETY: `before` is writable, and a handle that is not a console is refused.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { GetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), &mut before) } == 0 {
            return None;
        }
        BEFORE.store(before, Ordering::SeqCst);
        // The mode belongs to the console and outlives this program, so Ctrl+C must put it back.
        // SAFETY: the handler is a function that lives as long as the program.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { SetConsoleCtrlHandler(Some(show_typing_then_end), 1) };
        // A console opened for reading only, as by `< CON`, refuses the change.
        let hidden = Self;
        set_mode(before & !ENABLE_ECHO_INPUT).then_some(hidden)
    }
}

impl Drop for HiddenTyping {
    fn drop(&mut self) {
        set_mode(BEFORE.load(Ordering::SeqCst));
        // SAFETY: removes the handler that `start` added.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { SetConsoleCtrlHandler(Some(show_typing_then_end), 0) };
    }
}

/// Leaves the event to the next handler, which by default ends the program.
unsafe extern "system" fn show_typing_then_end(_event: u32) -> i32 {
    set_mode(BEFORE.load(Ordering::SeqCst));
    0
}

fn set_mode(mode: u32) -> bool {
    // SAFETY: the call takes numbers only, and a handle that is not a console is refused.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), mode) != 0 }
}
