// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Saved chats whose file name is not their chat ID: `sessions rename`, and what `sessions list`
//! and `sessions delete` say about such files.
//!
//! `/save notes` and `sessions rename --name notes` both leave a `notes.json` that holds the
//! original chat's ID, so nothing in the file tells a copy from a renamed chat.

use std::collections::HashMap;
use std::path::Path;

use hermes_config::file_identity;
use tempfile::TempPath;

use super::skill_snapshot::is_windows_reserved_name;
use super::{
    list_session_snapshot_entries, resolve_unique_session_snapshot, AgentError, SessionPersistence,
    SessionSnapshotEntry,
};

/// Renames the saved chat that `query` names, by its name or a unique prefix. Refuses a chat that
/// has no file, and a name that is not a plain file name, is reserved or already has a chat.
pub(super) fn rename(home: &Path, query: &str, new_name: &str) -> Result<(), AgentError> {
    let sessions_dir = home.join("sessions");
    // Both paths start from the resolved folder, which on Windows also lifts the length limit.
    let sessions_dir = sessions_dir.canonicalize().unwrap_or(sessions_dir);
    let query = query.trim();
    if has_only_rows(home, query)? {
        return Err(AgentError::Config(format!(
            "Nothing was renamed: chat '{query}' has only stored messages and no file of that name \
             to rename."
        )));
    }
    let Some(source) = resolve_unique_session_snapshot(&sessions_dir, query)? else {
        println!("Session '{query}' not found.");
        return Ok(());
    };
    let new_name = new_name.trim();
    let refusal = match name_fault(&source, new_name) {
        Some(fault) => Some(fault),
        None => is_taken(home, &source, new_name)?.then_some("another chat already has that name"),
    };
    if let Some(reason) = refusal {
        return Err(AgentError::Config(format!(
            "Nothing was renamed: '{new_name}' cannot be the new name because {reason}."
        )));
    }
    move_to_free_name(&source.path, &sessions_dir.join(format!("{new_name}.json")))?;
    println!("Session renamed: {} -> {new_name}", source.id);
    Ok(())
}

/// Moves the chat at `from`, a resolved path, to `to`. Fails, and moves nothing, when a save has
/// written `to` since the name was checked.
fn move_to_free_name(from: &Path, to: &Path) -> Result<(), AgentError> {
    // Where case is ignored, a change of case finds the chat itself at `to`.
    let is_chat = file_identity(to)
        .zip(file_identity(from))
        .is_some_and(|(found, chat)| found.same_file(&chat));
    if is_chat {
        std::fs::rename(from, to)?;
        return Ok(());
    }
    let mut chat = TempPath::try_from_path(from)?;
    // Unlike a temporary file, the chat must outlive a failed move.
    chat.disable_cleanup(true);
    chat.persist_noclobber(to).map_err(|failed| {
        // On Windows a failed move leaves the file marked as temporary; `keep` clears that.
        let _ = failed.path.keep();
        AgentError::Io(format!("Nothing was renamed: {}", failed.error))
    })
}

/// Whether `id` is the exact ID of a chat that the store holds and no file is named after. Such an
/// ID names that chat, and not a file whose name merely starts with it or differs
/// only in capitals.
pub(super) fn has_only_rows(home: &Path, id: &str) -> Result<bool, AgentError> {
    Ok(SessionPersistence::new(home).has_session(id)?
        && !list_session_snapshot_entries(&home.join("sessions"))?
            .iter()
            .any(|entry| entry.id == id))
}

/// Whether `name` is the exact name of the file `source` or a chat ID in it.
fn is_own(source: &SessionSnapshotEntry, name: &str) -> bool {
    source.id == name || source.linked_ids.iter().flatten().any(|id| id == name)
}

/// Why `source` cannot be saved as `name` on any system. As with `/save`, the form of a one-shot
/// run is reserved, except that such a run can take its own name back.
fn name_fault(source: &SessionSnapshotEntry, name: &str) -> Option<&'static str> {
    if Path::new(name).file_name() != Some(name.as_ref()) || name.contains(['/', '\\', ':']) {
        return Some("it must be a plain file name");
    }
    if is_windows_reserved_name(name) {
        return Some("Windows reserves that name for a device");
    }
    (crate::app::is_oneshot_session_id(name) && !is_own(source, name))
        .then_some("that form is reserved for one-shot runs")
}

/// Whether a chat other than `source` has `name`, ignoring case, as a file or, for a chat held
/// through the gateway, only as rows in the store. The rows of the chat in `source` are its own,
/// so a renamed chat can take its first name back.
fn is_taken(home: &Path, source: &SessionSnapshotEntry, name: &str) -> Result<bool, AgentError> {
    let wanted = name.to_lowercase();
    let has_file = list_session_snapshot_entries(&home.join("sessions"))?
        .iter()
        .any(|entry| entry.id != source.id && entry.id.to_lowercase() == wanted);
    Ok(has_file
        || stored_ids(home)?
            .iter()
            .any(|id| id.to_lowercase() == wanted && !is_own(source, id)))
}

/// The ID of every chat in the store.
fn stored_ids(home: &Path) -> Result<Vec<String>, AgentError> {
    let store = SessionPersistence::new(home);
    if !store.db_path().exists() {
        return Ok(Vec::new());
    }
    // Creates the tables of an older or empty store, so the query below finds them.
    store.ensure_db()?;
    let read = || -> rusqlite::Result<Vec<String>> {
        rusqlite::Connection::open(store.db_path())?
            .prepare("SELECT id FROM sessions")?
            .query_map([], |row| row.get(0))?
            .collect()
    };
    read().map_err(|e| AgentError::Io(format!("Failed to look up session: {e}")))
}

/// For each file name and the chat ID in that file, whether `sessions list` shows a session and
/// not an artifact: the file has the chat's own name, or no other file holds that chat.
pub(super) fn shown_as_sessions(files: &[(String, Option<String>)]) -> Vec<bool> {
    let ids: Vec<Option<String>> = files
        .iter()
        .map(|(_, id)| id.as_deref().map(|id| id.trim().to_lowercase()))
        .map(|id| id.filter(|id| !id.is_empty()))
        .collect();
    let mut holders: HashMap<&str, usize> = HashMap::new();
    for id in ids.iter().flatten() {
        *holders.entry(id).or_default() += 1;
    }
    files
        .iter()
        .zip(&ids)
        .map(|((name, _), id)| {
            id.as_deref()
                .is_some_and(|id| name.trim().to_lowercase() == id || holders[id] == 1)
        })
        .collect()
}

/// What to say after `sessions delete` removed `deleted`: which messages the store still holds
/// for the chat ID in that file, and the command that removes them. The delete itself never
/// follows that ID, as the file may be a copy.
pub(super) fn kept_messages(
    store: &SessionPersistence,
    deleted: &SessionSnapshotEntry,
) -> Result<Vec<String>, AgentError> {
    let Some(linked) = &deleted.linked_ids else {
        return Ok(vec![
            "The chat ID in this file could not be read. Any messages stored for it were kept."
                .into(),
        ]);
    };
    let mut linked: Vec<&String> = linked.iter().filter(|id| **id != deleted.id).collect();
    linked.sort_unstable();
    linked.dedup();
    let mut notes = Vec::new();
    for id in linked {
        if store.has_session(id)? {
            notes.push(format!(
                "The messages of chat '{id}' are still stored. To delete that chat too, run: \
                 reformed sessions delete --id {id}"
            ));
        }
    }
    Ok(notes)
}

#[cfg(test)]
#[path = "session_names_tests.rs"]
mod tests;
