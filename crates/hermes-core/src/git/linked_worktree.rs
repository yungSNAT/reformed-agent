// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Finds the linked worktree and the main checkout that a folder belongs to,
//! from git's own files and without running git.

use std::path::{Path, PathBuf};

use super::{bytes_to_path, canonicalize_clean, read_gitfile, trim_trailing_crlf};

/// The top folder of the linked worktree that holds `folder`, with its git
/// admin folder (`<common dir>/worktrees/<id>`). `None` outside one, and when
/// the 2 folders do not name each other, since a repository's own files could
/// otherwise claim another repository's worktree.
pub fn linked_worktree(folder: &Path) -> Option<(PathBuf, PathBuf)> {
    canonicalize_clean(folder)
        .ok()?
        .ancestors()
        .find_map(|top| Some((top.to_path_buf(), admin_folder(top)?)))
}

fn admin_folder(top: &Path) -> Option<PathBuf> {
    let admin = canonicalize_clean(&read_gitfile(&top.join(".git"))?).ok()?;
    let back = std::fs::read(admin.join("gitdir")).ok()?;
    // A relative gitdir is relative to the admin folder.
    let back = admin.join(bytes_to_path(trim_trailing_crlf(&back))?);
    let served = canonicalize_clean(back.parent()?).ok()?;
    (served == top && admin.parent()?.ends_with("worktrees")).then_some(admin)
}

/// The folder of the main checkout that matches `folder` of a linked
/// worktree, or the main checkout itself when it has no such folder. `None`
/// outside a linked worktree, inside a repository nested in one, and when the
/// repository has no main checkout.
pub fn main_checkout_folder(folder: &Path) -> Option<PathBuf> {
    let (top, admin) = linked_worktree(folder)?;
    let common = admin.parent()?.parent()?;
    let main = common.parent().filter(|_| common.ends_with(".git"))?;
    let within = canonicalize_clean(folder).ok()?;
    // A repository nested in the worktree is a project of its own.
    let nearest = within.ancestors().find(|dir| dir.join(".git").exists())?;
    if nearest != top {
        return None;
    }
    let same = main.join(within.strip_prefix(&top).ok()?);
    Some(if same.is_dir() {
        same
    } else {
        main.to_path_buf()
    })
}
