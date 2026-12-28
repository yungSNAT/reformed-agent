// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::io;

use rustix::termios::{
    tcflow, tcgetattr, tcsetattr, Action, LocalModes, OptionalActions, SpecialCodeIndex, Termios,
};

/// Hides typing at a terminal until dropped.
pub(super) struct HiddenTyping {
    before: Termios,
}

impl HiddenTyping {
    /// Returns `None` when standard input is not a terminal.
    pub(super) fn start() -> Option<Self> {
        // Stops a background program until `fg`, so it never copies the shell's own settings.
        let _ = tcflow(io::stdin(), Action::OOn);
        let before = tcgetattr(io::stdin()).ok()?;
        let mut hidden = before.clone();
        hidden.local_modes.remove(LocalModes::ECHO);
        // A shell shows typing again when Ctrl+Z stops the program, and keeps showing it after `fg`.
        hidden.special_codes[SpecialCodeIndex::VSUSP] = libc::_POSIX_VDISABLE;
        tcsetattr(io::stdin(), OptionalActions::Now, &hidden).ok()?;
        Some(Self { before })
    }
}

impl Drop for HiddenTyping {
    fn drop(&mut self) {
        let _ = tcsetattr(io::stdin(), OptionalActions::Now, &self.before);
    }
}
