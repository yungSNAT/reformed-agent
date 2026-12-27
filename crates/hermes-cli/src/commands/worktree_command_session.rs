// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Keeps the worktree a session uses from being pruned, and takes a resumed
//! session back to its worktree.

use std::path::Path;
use std::time::Duration;

use super::worktree_command_prune::registered;
use super::{contained, repo_root, Active, App, NOT_IN_REPO, OWNER_MARK};

/// A shared lock on the ownership marker of the `/worktree new` tree that
/// holds `folder`, or `None` when there is no such tree. Prune keeps a tree
/// for as long as anyone holds one.
pub(super) fn lease(folder: &Path) -> Option<std::fs::File> {
    let (_, admin) = hermes_core::git::linked_worktree(folder)?;
    let marker = std::fs::File::open(admin.join(OWNER_MARK)).ok()?;
    // Prune holds the marker alone for a moment whilst it checks for users.
    for _ in 0..10 {
        if marker.try_lock_shared().is_ok() {
            return Some(marker);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// Marks the worktree this process was started in as in use until it exits.
pub fn hold_current_worktree() {
    static HELD: std::sync::OnceLock<Vec<std::fs::File>> = std::sync::OnceLock::new();
    HELD.get_or_init(|| {
        [
            super::super::diff_command::diff_cwd(std::env::var_os("TERMINAL_CWD")),
            super::super::diff_command::diff_cwd(None),
        ]
        .into_iter()
        .filter_map(|folder| lease(&folder.ok()?))
        .collect()
    });
}

/// Moves a resumed session back into `saved`, the worktree its snapshot
/// names. The text to add to the report says where the session now works, or
/// is empty when it had no worktree or never left it.
pub fn resume_worktree(app: &mut App, saved: Option<&str>) -> String {
    let Some(saved) = saved.filter(|_| app.active_worktree.is_none()) else {
        return String::new();
    };
    let entered = saved_tree(app, Path::new(saved))
        .and_then(|tree| app.enter_worktree(tree).map_err(|err| err.to_string()));
    match entered {
        Ok(()) => format!("\nBack in worktree {saved}."),
        Err(reason) => {
            let checkout = super::super::diff_command::session_cwd(app)
                .map(|cwd| format!(" {}", cwd.display()))
                .unwrap_or_default();
            format!(
                "\n⚠ This session is back in the original checkout{checkout}. \
                Its worktree {saved} was not restored: {reason}"
            )
        }
    }
}

fn saved_tree(app: &App, path: &Path) -> Result<Active, String> {
    if !super::is_local(app) {
        return Err("/worktree requires a local terminal.".into());
    }
    let cwd = super::super::diff_command::session_cwd(app)?;
    let root = repo_root(&cwd)?.ok_or(NOT_IN_REPO)?;
    let gone = "it is no longer a worktree of this repository.";
    if !contained(&root, path) {
        return Err(gone.into());
    }
    let canonical = path.canonicalize().map_err(|err| err.to_string())?;
    let tree = registered(&root)?
        .into_iter()
        .find(|tree| tree.path == canonical)
        .ok_or(gone)?;
    Ok(Active {
        path: path.to_path_buf(),
        branch: tree.branch.unwrap_or_else(|| "(detached HEAD)".into()),
        _lease: lease(path).map(std::sync::Arc::new),
    })
}
