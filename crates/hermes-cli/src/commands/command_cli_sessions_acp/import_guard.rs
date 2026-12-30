// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! What `reformed import` asks and copies before it replaces files.

use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};

use super::backup_external_restore::{append_file, within_restore_limits};
use super::worktree_command::shell_word;
use super::{backup_command, prompt_session_confirmation, AgentError};

/// How the name of each copy made before an import starts. `/backup snapshot` handles only the
/// folders in `state-snapshots`, so it leaves these files alone.
pub(super) const COPY_PREFIX: &str = "before-import-";

/// Puts `question` to the user. No terminal to ask on counts as no.
pub(super) fn ask(question: &str) -> bool {
    io::stdin().is_terminal() && prompt_session_confirmation(question, false)
}

/// Asks before an import replaces `count` files, unless `yes`. An answer of no is an error.
pub(super) fn confirm(
    home: &Path,
    count: usize,
    yes: bool,
    ask: impl FnOnce(&str) -> bool,
) -> Result<(), AgentError> {
    let copies = home.join(backup_command::SNAPSHOTS);
    let copies = copies.display();
    let question = format!(
        "This import replaces {count} file(s), after copying them to {copies}. Continue?"
    );
    if yes || ask(&question) {
        return Ok(());
    }
    Err(AgentError::Config(format!(
        "Import cancelled before it replaced anything. It would replace {count} file(s), after \
         copying them to {copies}. Add --yes to import without being asked."
    )))
}

/// Copies the files an import replaces, each given with its member name, to an archive that
/// `reformed import` reads. Returns what to tell the user, including how to put them back.
pub(super) fn keep_replaced(
    home: &Path,
    replaced: &[(PathBuf, PathBuf)],
) -> Result<String, AgentError> {
    let (copy, importable) = write_copy(home, replaced)
        .map_err(|e| AgentError::Io(format!("Import stopped before it replaced anything: {e}")))?;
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
            io::Error::other(format!(
                "{} could not be copied: {e}. Fix the cause and import again. If the file is \
                 damaged, move it somewhere safe first.",
                file.display()
            ))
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
