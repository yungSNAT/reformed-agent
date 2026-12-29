// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Saved chats whose file name is not their chat ID: `sessions rename`, and what `sessions list`
//! and `sessions delete` say about such files.
//!
//! `/save notes` and `sessions rename --name notes` both leave a `notes.json` that holds the
//! original chat's ID, so nothing in the file tells a copy from a renamed chat.

use std::collections::HashMap;
use std::path::Path;

use tempfile::TempPath;

use super::{
    list_session_snapshot_entries, resolve_unique_session_snapshot, AgentError, SessionPersistence,
    SessionSnapshotEntry,
};

/// Renames the saved chat that `query` names, by its name or a unique prefix. Refuses a name that
/// is not a plain file name, is reserved or already has a chat, and then renames nothing.
pub(super) fn rename(home: &Path, query: &str, new_name: &str) -> Result<(), AgentError> {
    let sessions_dir = home.join("sessions");
    let Some(source) = resolve_unique_session_snapshot(&sessions_dir, query)? else {
        println!("Session '{query}' not found.");
        return Ok(());
    };
    let new_name = new_name.trim();
    let refusal = match name_fault(new_name) {
        Some(fault) => Some(fault),
        None => is_taken(home, &source, new_name)?.then_some("another chat already has that name"),
    };
    if let Some(reason) = refusal {
        return Err(AgentError::Config(format!(
            "Nothing was renamed: '{new_name}' cannot be the new name because {reason}."
        )));
    }
    let target = sessions_dir.join(format!("{new_name}.json"));
    if source.id.to_lowercase() == new_name.to_lowercase() {
        // Where case is ignored, the target is the chat itself.
        std::fs::rename(&source.path, target)?;
    } else {
        move_to_free_name(&source.path, &target)?;
    }
    println!("Session renamed: {} -> {new_name}", source.id);
    Ok(())
}

/// Moves the chat at `from` to `to`. Fails, and moves nothing, when a save has written `to` since
/// the name was checked.
fn move_to_free_name(from: &Path, to: &Path) -> Result<(), AgentError> {
    let mut chat = TempPath::try_from_path(from)?;
    // Unlike a temporary file, the chat must outlive a failed move.
    chat.disable_cleanup(true);
    chat.persist_noclobber(to).map_err(|failed| {
        // On Windows a failed move leaves the file marked as temporary; `keep` clears that.
        let _ = failed.path.keep();
        AgentError::Io(format!("Nothing was renamed: {}", failed.error))
    })
}

/// Why `name` cannot name a saved chat on any system, as `/save` refuses it.
fn name_fault(name: &str) -> Option<&'static str> {
    if Path::new(name).file_name() != Some(name.as_ref()) || name.contains(['/', '\\', ':']) {
        return Some("it must be a plain file name");
    }
    crate::app::is_oneshot_session_id(name).then_some("that form is reserved for one-shot runs")
}

/// Whether a chat other than `source` has `name`, ignoring case, as a file or, for a chat held
/// through the gateway, only as rows in the store. The rows of the chat in `source` are its own,
/// so a renamed chat can take its first name back.
fn is_taken(home: &Path, source: &SessionSnapshotEntry, name: &str) -> Result<bool, AgentError> {
    let wanted = name.to_lowercase();
    let has_file = list_session_snapshot_entries(&home.join("sessions"))?
        .iter()
        .any(|entry| entry.path != source.path && entry.id.to_lowercase() == wanted);
    if has_file || source.id.to_lowercase() == wanted {
        return Ok(has_file);
    }
    let is_own = |id: &String| source.linked_ids.iter().flatten().any(|own| own == id);
    Ok(!stored_ids(home, name)?.iter().all(is_own))
}

/// The IDs in the chat store that are `name`, ignoring the case of ASCII letters.
fn stored_ids(home: &Path, name: &str) -> Result<Vec<String>, AgentError> {
    let store = SessionPersistence::new(home);
    // Creates the tables of an older or empty store, so the query below finds them.
    store.has_session(name)?;
    if !store.db_path().exists() {
        return Ok(Vec::new());
    }
    let read = || -> rusqlite::Result<Vec<String>> {
        rusqlite::Connection::open(store.db_path())?
            .prepare("SELECT id FROM sessions WHERE id = ?1 COLLATE NOCASE")?
            .query_map([name], |row| row.get(0))?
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
