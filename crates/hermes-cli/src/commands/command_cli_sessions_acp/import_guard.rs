// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What `reformed import` asks and copies before it writes into a home already in use.

use std::ffi::OsStr;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

use super::backup_external_restore::{
    append_file, backup_collect_regular_files, is_left_out, within_restore_limits,
};
use super::worktree_command::shell_word;
use super::{backup_command, prompt_session_confirmation, AgentError, App, SessionPersistence};

/// How the name of each copy made before an import starts. `/backup snapshot` handles only the
/// folders in `state-snapshots`, so it leaves these files alone.
pub(super) const COPY_PREFIX: &str = "before-import-";

/// Files with keys that neither `holds_data` nor `state_entries` names. `auth/provenance.key` is not
/// one: a launch can create it.
const KEY_FILES: [&str; 4] = [
    "auth/pool.json",
    "auth/google_oauth.json",
    "mcp_auth.json",
    "hub_token",
];

/// Whether `home` holds a person's settings, keys or chats. What one launch leaves does not count:
/// lock files, the gateway's own state, an empty chat and a chat database without chats.
fn holds_state(home: &Path) -> bool {
    let files = |folder: &str| backup_collect_regular_files(&home.join(folder));
    let is_empty_chat = |file: &Path| {
        file.file_stem()
            .and_then(OsStr::to_str)
            .is_some_and(|id| App::snapshot_file_is_empty_session(file, id))
    };
    hermes_config::paths::holds_data(home).unwrap_or(true)
        || backup_command::state_entries()
            .iter()
            .filter(|rel| !is_left_out(Path::new(rel), false))
            .map(|rel| home.join(rel))
            .any(|file| file.is_file() && !has_no_chats(home, &file))
        || KEY_FILES.iter().any(|file| home.join(file).is_file())
        || files("sessions").iter().any(|file| !is_empty_chat(file))
        || files("cron")
            .iter()
            .any(|file| file.extension() == Some(OsStr::new("json")))
}

/// Whether `file` is the chat database of `home` and lists no chats. Opened read-write, as closing
/// a read-only connection can leave log files beside the database.
fn has_no_chats(home: &Path, file: &Path) -> bool {
    file == SessionPersistence::new(home).db_path()
        && Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_WRITE)
            .and_then(|db| db.query_row("SELECT count(*) FROM sessions", [], |row| row.get(0)))
            .is_ok_and(|chats: i64| chats == 0)
}

/// Puts `question` to the user. No terminal to ask on counts as no.
pub(super) fn ask(question: &str) -> bool {
    io::stdin().is_terminal() && prompt_session_confirmation(question, false)
}

/// Asks before an import into a home in use, unless `yes`. An answer of no is an error.
pub(super) fn confirm(
    home: &Path,
    yes: bool,
    ask: impl FnOnce(&str) -> bool,
) -> Result<(), AgentError> {
    let question = format!(
        "{} already has settings, keys or chats, which this import can replace. Continue?",
        home.display()
    );
    if yes || !holds_state(home) || ask(&question) {
        return Ok(());
    }
    Err(AgentError::Config(format!(
        "Import cancelled and nothing was changed: {} already has settings, keys or chats. \
         Add --yes to import without being asked.",
        home.display()
    )))
}

/// Copies the files an import replaces, each given with its member name, to an archive that
/// `reformed import` reads. Returns what to tell the user, including how to put them back.
pub(super) fn keep_replaced(
    home: &Path,
    replaced: &[(PathBuf, PathBuf)],
) -> Result<String, AgentError> {
    let (copy, importable) = write_copy(home, replaced)
        .map_err(|e| AgentError::Io(format!("Import stopped before it changed anything: {e}")))?;
    let copy = copy.display();
    let put_back = if importable {
        // Names the home, so that the command cannot write to another one.
        let word = |path: String| shell_word(&path, cfg!(windows));
        format!(
            "To put them back, run:\n  reformed --config-dir {} import {} --yes",
            word(home.display().to_string()),
            word(copy.to_string())
        )
    } else {
        "This copy is too large to import. To put the files back, unpack it by hand.".into()
    };
    Ok(format!(
        "Copied the {} file(s) this import replaces to {copy}\n{put_back}",
        replaced.len()
    ))
}

/// Writes the copy and moves it into place once it is whole and has been read back. Returns its
/// path and whether an import would accept its size.
fn write_copy(home: &Path, replaced: &[(PathBuf, PathBuf)]) -> io::Result<(PathBuf, bool)> {
    let folder = home.join(backup_command::SNAPSHOTS);
    backup_command::private_dir(&folder)?;
    let staged = tempfile::NamedTempFile::new_in(&folder)?;
    let encoder = flate2::write::GzEncoder::new(staged, flate2::Compression::default());
    let mut tar = tar::Builder::new(encoder);
    for (member, file) in replaced {
        append_file(&mut tar, member, file).map_err(|e| {
            io::Error::other(format!("{} could not be copied: {e}", file.display()))
        })?;
    }
    let staged = tar.into_inner()?.finish()?;
    staged.as_file().sync_all()?;
    let importable = within_restore_limits(staged.as_file()).map_err(io::Error::other)?;
    let made = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S%.6f");
    let copy = folder.join(format!("{COPY_PREFIX}{made}.tar.gz"));
    staged.persist(&copy).map_err(|e| e.error)?;
    Ok((copy, importable))
}

#[cfg(test)]
#[path = "import_guard_tests.rs"]
mod tests;
