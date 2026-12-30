// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The working folder, its git branch and the session's title, for the conversation's border and the
//! tab's title.

use std::path::{Path, PathBuf, MAIN_SEPARATOR};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use hermes_agent::SessionPersistence;
use hermes_config::file_safety::normalize_path_lexical;
use ratatui::text::Line;
use unicode_width::UnicodeWidthStr;

use super::one_line::{keep_end, keep_start, plain};
use super::{PickerKind, TuiState};
use crate::app::App;
use crate::commands::diff_command::diff_cwd;

/// How often the reader looks for a change.
const PAUSE: Duration = Duration::from_secs(2);

/// What the reader found, as plain text. A part that it could not read is empty, but a title that
/// was read before stays.
#[derive(Clone, Debug, Default, PartialEq)]
struct Place {
    /// With `~` for the home folder.
    folder: String,
    /// Empty outside a repository, or when no branch is checked out.
    branch: String,
    /// The session that `title` belongs to.
    session: String,
    title: String,
}

/// A session's ID and the folder that holds its record.
type Session = (String, PathBuf);

#[derive(Default)]
pub(super) struct Workspace {
    place: Place,
    /// The session that the reader was asked for.
    session: String,
    reader: Option<(Sender<Session>, Receiver<Place>)>,
}

impl Workspace {
    /// Takes in what the reader found and says whether it did. The first call starts the reader.
    pub(super) fn poll(&mut self, app: &App) -> bool {
        let (sessions, places) = self.reader.get_or_insert_with(start_reader);
        if self.session != app.session_id {
            self.session.clone_from(&app.session_id);
            // Without the reader, the title and the border do without these parts.
            let _ = sessions.send((app.session_id.clone(), app.state_root.clone()));
        }
        let Some(place) = places.try_iter().last() else {
            return false;
        };
        self.place = place;
        true
    }

    /// The folder and the branch, at the right of a border that is `width` columns wide. Empty if
    /// the title at its left leaves too little room.
    pub(super) fn border_title(&self, width: u16) -> Line<'static> {
        let room = usize::from(width).saturating_sub(28).min(40);
        if self.place.folder.is_empty() || room < 28 {
            return Line::default().right_aligned();
        }
        let branch = if self.place.branch.is_empty() {
            String::new()
        } else {
            format!(" ({})", keep_end(&self.place.branch, 16))
        };
        let folder = keep_end(&self.place.folder, room.saturating_sub(branch.width()));
        Line::from(format!(" {folder}{branch} ")).right_aligned()
    }
}

/// A mark for the state, then the session, the model and the folder.
pub(super) fn tab_title(app: &App, state: &TuiState) -> String {
    let kind = state.modal.as_ref().map(|modal| &modal.kind);
    let asks = matches!(kind, Some(PickerKind::InteractiveQuestion { .. }));
    let mark = if asks || state.approvals.waiting() {
        '⚠'
    } else if state.processing {
        '⏳'
    } else {
        '✓'
    };
    let place = &state.workspace.place;
    // The title of an earlier session stays here until the reader has the new one.
    let session = if place.session == app.session_id {
        keep_start(&place.title, 28)
    } else {
        String::new()
    };
    let model = app.current_model.rsplit('/').next().unwrap_or_default();
    let model = keep_start(&plain(model), 28);
    let parts = [session, model, keep_end(&place.folder, 24)];
    let parts: Vec<_> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    format!("{mark} {}", parts.join(" · "))
}

/// Starts a thread that reads the disk, as a slow one must not hold up the interface. It ends when
/// the interface does.
fn start_reader() -> (Sender<Session>, Receiver<Place>) {
    let (sessions, asked) = channel();
    let (found, places) = channel();
    std::thread::spawn(move || read_changes(PAUSE, &asked, &found));
    (sessions, places)
}

/// Sends the place when it changes, for the session that was asked for last, until nobody can ask.
fn read_changes(pause: Duration, asked: &Receiver<Session>, found: &Sender<Place>) {
    let mut last = Place::default();
    let mut session = Session::default();
    loop {
        match asked.recv_timeout(pause) {
            Ok(next) => session = next,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        let now = Place::read(&session, &last);
        if now != last {
            let _ = found.send(now.clone());
            last = now;
        }
    }
}

impl Place {
    fn read((session, store): &Session, last: &Self) -> Self {
        // `TERMINAL_CWD` can be relative, such as `.`.
        let folder = diff_cwd(std::env::var_os("TERMINAL_CWD"))
            .ok()
            .and_then(|folder| std::path::absolute(folder).ok())
            .map(|folder| normalize_path_lexical(&folder));
        let title = match SessionPersistence::new(store).get_session_title(session) {
            Ok(title) => plain(&title.unwrap_or_default()),
            // Another program can hold the store for a moment.
            Err(_) if last.session == *session => last.title.clone(),
            Err(_) => String::new(),
        };
        Self {
            session: session.clone(),
            title,
            ..Self::at(&folder.unwrap_or_default(), &hermes_config::user_home_dir())
        }
    }

    fn at(folder: &Path, home: &Path) -> Self {
        let shown = match folder.strip_prefix(home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
            Ok(rest) => format!("~{MAIN_SEPARATOR}{}", rest.display()),
            Err(_) => folder.display().to_string(),
        };
        Self {
            folder: plain(&shown),
            branch: plain(&branch_of(folder).unwrap_or_default()),
            ..Self::default()
        }
    }
}

/// The checked-out branch, read from git's own files, as starting git is slow.
fn branch_of(folder: &Path) -> Option<String> {
    let entry = folder
        .ancestors()
        .map(|parent| parent.join(".git"))
        .find(|entry| entry.exists())?;
    let head = read_small(&git_folder(&entry)?.join("HEAD"))?;
    let branch = head.trim().strip_prefix("ref: refs/heads/")?;
    // With reftable, the branch is not in this file, which names one that cannot exist.
    (branch != ".invalid").then(|| branch.to_string())
}

/// The `.git` of a linked worktree or a submodule is a file that names the real folder.
fn git_folder(entry: &Path) -> Option<PathBuf> {
    if entry.is_dir() {
        return Some(entry.to_path_buf());
    }
    let pointer = read_small(entry)?;
    let folder = pointer.trim().strip_prefix("gitdir:")?.trim();
    Some(entry.with_file_name(folder))
}

fn read_small(path: &Path) -> Option<String> {
    crate::fs_bounded::read_regular_file_bounded_utf8(path, 4096).ok()
}

#[cfg(test)]
#[path = "tests/workspace_contract.rs"]
mod tests;
