// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What `reformed import` asks and copies before it writes into a home already in use.

use std::io::{self, IsTerminal};
use std::path::Path;

use super::{backup_command, prompt_session_confirmation, AgentError};

/// Puts `question` to the user. No terminal to ask on counts as no.
pub(super) fn ask(question: &str) -> bool {
    io::stdin().is_terminal() && prompt_session_confirmation(question, false)
}

/// Asks before an import into a home in use, unless `yes`. Returns whether the home is in use;
/// an answer of no is an error.
pub(super) fn confirm(
    home: &Path,
    yes: bool,
    ask: impl FnOnce(&str) -> bool,
) -> Result<bool, AgentError> {
    let in_use = backup_command::holds_state(home);
    let question = format!(
        "{} already has settings, keys or chats, which this import can replace. Continue?",
        home.display()
    );
    let go_ahead = !in_use || yes || ask(&question);
    go_ahead.then_some(in_use).ok_or_else(|| {
        AgentError::Config(format!(
            "Import cancelled and nothing was changed: {} already has settings, keys or chats. \
             Add --yes to import without being asked.",
            home.display()
        ))
    })
}

/// Copies the state files of a home in use into a state snapshot. Returns what to tell the user,
/// including the command that puts them back.
pub(super) fn keep_state(home: &Path) -> Result<String, AgentError> {
    backup_command::copy_state_before_import(home)
        .map_err(|e| AgentError::Io(format!("Import stopped before it changed anything: {e}")))
}

#[cfg(test)]
#[path = "import_guard_tests.rs"]
mod tests;
