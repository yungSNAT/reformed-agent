// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// ---------------------------------------------------------------------------
// Backtrack: Esc Esc picks an earlier prompt to edit and resend
// ---------------------------------------------------------------------------
//
// Port of upstream `hermes_cli/cli_backtrack.py`. On an idle, empty composer the
// first Esc primes (hint below) and the second opens a picker of the session's
// prompts, newest first; any other key cancels the prime, which has no time limit.
// Enter puts the picked prompt back in the composer and cuts nothing. Sending the
// edit archives the picked turn and everything after it in the saved session, as
// `/undo` does, and only then trims the conversation and sends the new text.
// Esc Esc while editing, an empty submit or a slash command cancels and removes
// nothing.

use super::*;
use hermes_agent::SessionPersistence;

pub(super) const BACKTRACK_PRIME_HINT: &str = "esc again to edit previous message";
pub(super) const BACKTRACK_NO_PREVIOUS: &str = "No previous message to edit.";
pub(super) const BACKTRACK_EDIT_CANCELLED: &str = "↺ Rewind cancelled; nothing was removed.";
pub(super) const BACKTRACK_STALE_PICK: &str =
    "↺ The conversation changed while the picker was open; nothing was picked or removed.";

/// A picked prompt, bound to the exact session history it was picked from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BacktrackEdit {
    session_id: String,
    /// Full-history fingerprint when the picker opened.
    fingerprint: u64,
    /// The prompt's position in that history.
    index: usize,
    /// The prompt's place among the user turns, oldest first.
    ordinal: usize,
    /// User turns in that history: the active turns the saved session must hold.
    user_turns: usize,
    content: Option<String>,
}

/// Deterministic SHA-256 fingerprint (first 64 bits) over the session id and
/// every message in the conversation so any insertion, deletion, or same-length
/// replacement invalidates an open picker or armed edit.
pub(super) fn history_fingerprint(app: &App) -> u64 {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    let mix = |hasher: &mut Sha256, bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    };
    mix(&mut hasher, app.session_id.as_bytes());
    hasher.update((app.messages.len() as u64).to_le_bytes());
    for m in &app.messages {
        mix(&mut hasher, &serde_json::to_vec(m).unwrap_or_default());
    }
    let digest = hasher.finalize();
    u64::from_le_bytes(digest[..8].try_into().expect("SHA-256 yields 32 bytes"))
}

/// Positions of every user turn, oldest first: the turns `/undo` counts.
fn user_turns(messages: &[Message]) -> Vec<usize> {
    messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == hermes_core::MessageRole::User)
        .map(|(index, _)| index)
        .collect()
}

impl BacktrackEdit {
    /// The prompt a picker entry names, if `app` still holds the exact history
    /// the picker showed. Entries carry `index:fingerprint_hex`.
    fn pick(app: &App, value: &str) -> Option<Self> {
        let (index, fp_hex) = value.split_once(':')?;
        let index: usize = index.parse().ok()?;
        let fingerprint = u64::from_str_radix(fp_hex, 16).ok()?;
        if history_fingerprint(app) != fingerprint {
            return None;
        }
        let turns = user_turns(&app.messages);
        let ordinal = turns.iter().position(|&turn| turn == index)?;
        Some(Self {
            session_id: app.session_id.clone(),
            fingerprint,
            index,
            ordinal,
            user_turns: turns.len(),
            content: app.messages[index].content.clone(),
        })
    }

    /// Whether `app` still holds the exact history this prompt was picked from.
    fn is_current(&self, app: &App) -> bool {
        history_fingerprint(app) == self.fingerprint
    }

    /// Keep the snapshot and active rows in step, including on a failed commit.
    fn rewind_saved_session(&self, app: &App) -> Result<(), String> {
        if self.session_id.contains(['/', '\\', ':']) {
            return Err("invalid session id".into());
        }
        let store = SessionPersistence::new(&app.state_root);
        let _saving = store.lock_for_snapshot_save().map_err(|e| e.to_string())?;
        let writer = app.open_snapshot_writer_lock().map_err(|e| e.to_string())?;
        writer
            .try_lock()
            .map_err(|e| format!("snapshot is in use: {e}"))?;
        let dir = app.state_root.join("sessions");
        let path = dir.join(format!("{}.json", self.session_id));
        let mut backup = None;
        let result = store.rewind_active_user_turns_checked_with(
            &self.session_id,
            Some(self.user_turns),
            Some(self.content.as_deref()),
            self.user_turns - self.ordinal,
            |tx, id, _| {
                if !SessionPersistence::active_history_matches(tx, id, &app.messages)
                    .map_err(|e| AgentError::Io(e.to_string()))?
                {
                    return Err(AgentError::Io("the saved conversation changed".into()));
                }
                let json = app.rewind_snapshot_json(self.index)?;
                std::fs::create_dir_all(&dir)?;
                let mut existing = match std::fs::symlink_metadata(&path) {
                    Ok(_) => Some(
                        hermes_config::read_regular_file_no_follow(&path)
                            .map_err(|e| AgentError::Io(e.to_string()))?,
                    ),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => {
                        return Err(AgentError::Io(format!(
                            "cannot inspect saved snapshot: {e}"
                        )));
                    }
                };
                let previous = existing
                    .as_mut()
                    .map(|read| std::mem::take(&mut read.content));
                hermes_config::atomic_write_bytes_no_follow(&path, json.as_bytes(), existing)
                    .map_err(|e| AgentError::Io(e.to_string()))?;
                backup = Some((previous, json));
                App::enforce_session_snapshot_guardrails(&dir, &path)
            },
        );
        match result {
            Ok(Some(_)) => Ok(()),
            Ok(None) => {
                Err("the saved session is missing or does not match this conversation".into())
            }
            Err(err) => {
                if let Some((previous, written)) = backup {
                    restore_snapshot(&path, previous, &written)
                        .map_err(|e| format!("{err}. Snapshot restore failed: {e}"))?;
                }
                Err(err.to_string())
            }
        }
    }
}

pub(super) fn restore_snapshot(
    path: &std::path::Path,
    previous: Option<String>,
    written: &str,
) -> Result<(), String> {
    let current = hermes_config::read_regular_file_no_follow(path).map_err(|e| e.to_string())?;
    if current.content != written {
        return Err("another writer changed the snapshot".into());
    }
    match previous {
        Some(json) => {
            hermes_config::atomic_write_bytes_no_follow(path, json.as_bytes(), Some(current))
        }
        None => hermes_config::remove_file_no_follow(path, current),
    }
    .map_err(|e| e.to_string())
}

impl TuiState {
    pub(super) fn backtrack_unprime(&mut self) {
        self.backtrack_primed = false;
        if self.status_message == BACKTRACK_PRIME_HINT {
            self.status_message.clear();
        }
    }

    /// Esc on an empty composer, or while an edit is armed. A running turn
    /// blocks the gesture.
    pub(super) fn backtrack_escape(&mut self, app: &App) {
        let primed = std::mem::take(&mut self.backtrack_primed);
        if self.processing {
            return;
        }
        let turns = user_turns(&app.messages);
        if !primed {
            self.backtrack_primed = true;
            if self.backtrack_edit.is_none() && !turns.is_empty() {
                self.status_message = BACKTRACK_PRIME_HINT.to_string();
            }
            return;
        }
        if self.backtrack_edit.take().is_some() {
            self.status_message = BACKTRACK_EDIT_CANCELLED.to_string();
            return;
        }
        if turns.is_empty() {
            self.status_message = BACKTRACK_NO_PREVIOUS.to_string();
            return;
        }
        let fingerprint = history_fingerprint(app);
        let items = turns
            .iter()
            .enumerate()
            .rev()
            .map(|(ordinal, &index)| {
                let text = app.messages[index].content.as_deref().unwrap_or_default();
                PickerItem {
                    label: format!(
                        "{}. {}",
                        ordinal + 1,
                        truncate_chars(text.lines().next().unwrap_or_default(), 100)
                    ),
                    detail: String::new(),
                    value: format!("{index}:{fingerprint:016x}"),
                }
            })
            .collect();
        let title = "↺ Pick a prompt to edit (Enter edits, Esc closes)";
        self.open_modal(PickerModal::new(PickerKind::Backtrack, title, items));
        self.status_message.clear();
    }

    /// Put the picked prompt back in the composer; nothing is cut yet. A pick
    /// from a history that has since changed arms nothing.
    pub(super) fn backtrack_begin_edit(&mut self, app: &App, value: &str) {
        self.close_modal();
        let Some(edit) = BacktrackEdit::pick(app, value) else {
            self.status_message = BACKTRACK_STALE_PICK.to_string();
            return;
        };
        let before = self.box_text();
        let picked = edit.content.as_deref().unwrap_or_default();
        self.recall_prompt(picked, app.input_history.len());
        self.remember_edit(before);
        self.status_message = format!(
            "↺ Editing prompt {} — Enter rewinds here and sends · Esc Esc cancels",
            edit.ordinal + 1
        );
        self.backtrack_edit = Some(edit);
    }

    /// Settle an armed edit as the composer is submitted: rewind to just before
    /// the picked prompt, or cancel. False keeps the composer, changes nothing
    /// and sends nothing.
    pub(super) fn backtrack_settle_submit(&mut self, app: &mut App) -> bool {
        let Some(edit) = self.backtrack_edit.take() else {
            return true;
        };
        let text = self.input.trim();
        if text.is_empty() || commands::is_slash_command(text, Some(&app.config)) {
            self.status_message = BACKTRACK_EDIT_CANCELLED.to_string();
            return true;
        }
        let number = edit.ordinal + 1;
        if !edit.is_current(app) {
            self.status_message = format!(
                "The session changed since you picked prompt {number}; nothing was removed. \
                 Your edit is still in the composer; Enter sends it as a new message."
            );
            return false;
        }
        if let Err(err) = app.check_tool_snapshot_sync(true) {
            self.status_message = format!("Error: {err}");
            self.backtrack_edit = Some(edit);
            return false;
        }
        if let Err(err) = edit.rewind_saved_session(app) {
            self.status_message = format!(
                "Could not rewind to prompt {number}: {err}. Nothing was removed. \
                 Your edit is still in the composer; Enter sends it as a new message."
            );
            return false;
        }
        app.messages.truncate(edit.index);
        app.prune_ui_after_current_messages();
        self.todos.conversation_changed(app);
        // The edit may have the same text, but it arrives now.
        stamp_new_messages(self, &app.transcript_messages());
        self.transcript_cache = TranscriptCache::default();
        self.push_activity(format!("↺ Rewound to prompt {number}; sending the edit."));
        true
    }
}
