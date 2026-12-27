// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The git that `/worktree` and `--worktree` run, and the lock that shows a
//! tree they made is in use.

use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use super::{
    bytes_to_path, canonicalize_clean, output_within_timeout, read_gitfile, read_only_git,
    trim_trailing_crlf, ReadOnlyGit,
};

/// The file in a tree's git admin folder that names the branch it was made
/// on. Every process that works in the tree shares a lock on it.
pub const WORKTREE_MARK: &str = "hermes-worktree";

/// The git that adds and removes worktrees and deletes their branches: a
/// [`read_only_git`] command, so filters stay off, with hooks off too, since a
/// checkout or a ref update runs them. It runs only the operations in
/// [`WorktreeOp`], and takes no other argument.
#[must_use]
#[derive(Debug)]
pub struct WorktreeGit(Command);

/// What a [`WorktreeGit`] runs. None forces: git refuses to remove a dirty or
/// locked tree, or to delete an unmerged branch.
#[derive(Clone, Copy, Debug)]
pub enum WorktreeOp<'a> {
    /// `worktree add -b <branch> -- <path> HEAD`.
    Add { branch: &'a str, path: &'a Path },
    /// `worktree list`, or `worktree list --porcelain`.
    List { porcelain: bool },
    /// `worktree remove -- <tree>`, run in `root`. It reads the tree's files
    /// under the tree's own configuration, so ask for the git of `tree`.
    Remove { root: &'a Path, tree: &'a Path },
    /// `branch -d -- <branch>`.
    DeleteBranch(&'a str),
}

/// [`WorktreeGit`] for the checkout at `dir`; `None` as for
/// [`read_only_git`].
pub fn worktree_git(dir: &Path) -> Option<WorktreeGit> {
    read_only_git(dir).map(WorktreeGit::new)
}

impl WorktreeGit {
    pub(super) fn new(git: ReadOnlyGit) -> Self {
        #[cfg(windows)]
        const NO_HOOKS: &str = "NUL";
        #[cfg(not(windows))]
        const NO_HOOKS: &str = "/dev/null";
        WorktreeGit(git.config("core.hooksPath", NO_HOOKS).0)
    }

    /// Runs `op`, as [`output_within_timeout`] does.
    pub fn output(mut self, op: WorktreeOp, timeout: Duration) -> Option<Output> {
        let cmd = &mut self.0;
        match op {
            WorktreeOp::Add { branch, path } => cmd
                .args(["worktree", "add", "-b", branch, "--"])
                .arg(path)
                .arg("HEAD"),
            WorktreeOp::List { porcelain } => cmd
                .args(["worktree", "list"])
                .args(porcelain.then_some("--porcelain")),
            WorktreeOp::Remove { root, tree } => cmd
                .arg("-C")
                .arg(root)
                .args(["worktree", "remove", "--"])
                .arg(tree),
            WorktreeOp::DeleteBranch(branch) => cmd.args(["branch", "-d", "--", branch]),
        };
        output_within_timeout(cmd, timeout)
    }
}

/// The git admin folder (`<common dir>/worktrees/<id>`) of the linked worktree
/// whose top folder is `top`. `None` when there is none, or when the 2 folders
/// do not name each other, since a repository's own files could otherwise
/// claim another repository's worktree.
pub fn worktree_admin(top: &Path) -> Option<PathBuf> {
    let top = canonicalize_clean(top).ok()?;
    let admin = canonicalize_clean(&read_gitfile(&top.join(".git"))?).ok()?;
    let back = std::fs::read(admin.join("gitdir")).ok()?;
    // A relative gitdir is relative to the admin folder.
    let back = admin.join(bytes_to_path(trim_trailing_crlf(&back))?);
    let served = canonicalize_clean(back.parent()?).ok()?;
    (served == top && admin.parent()?.ends_with("worktrees")).then_some(admin)
}

/// A shared lock on the [`WORKTREE_MARK`] of the tree that holds `folder`.
/// Pruning keeps the tree for as long as any process has one. `None` when
/// `folder` is in no such tree, and an error when the tree is being removed.
pub fn share_worktree(folder: &Path) -> io::Result<Option<File>> {
    let folder = canonicalize_clean(folder).unwrap_or_default();
    let Some(admin) = folder.ancestors().find_map(worktree_admin) else {
        return Ok(None);
    };
    let mark = admin.join(WORKTREE_MARK);
    match File::open(&mark) {
        Ok(file) => share(&mark, file).map(Some),
        Err(_) => Ok(None),
    }
}

pub(super) fn share(mark: &Path, file: File) -> io::Result<File> {
    // Pruning holds the marker alone from its first check until the tree is gone.
    for _ in 0..60 {
        if !matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)) {
            if mark.exists() {
                return Ok(file);
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(io::Error::other(
        "this worktree is being removed by /worktree prune",
    ))
}

/// The locks this process keeps until it ends, as a static is never dropped.
static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());

/// Keeps the tree that this process works in, by its own folder or by
/// `TERMINAL_CWD`, from being pruned until the process ends.
pub fn hold_current_worktree() -> io::Result<()> {
    let terminal = std::env::var_os("TERMINAL_CWD").map(PathBuf::from);
    for folder in terminal.into_iter().chain(std::env::current_dir()) {
        let lock = share_worktree(&folder)?;
        HELD.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(lock);
    }
    Ok(())
}
