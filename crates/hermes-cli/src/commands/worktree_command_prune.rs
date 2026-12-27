// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use hermes_core::git::{worktree_admin, GitRead, WorktreeOp, WORKTREE_MARK};

use super::{
    contained, fixed_config, git_bash_path, read, worktrees_dir, write, GIT_TIMEOUT, TRUNKS,
};

/// A tree made here that no process works in, and that none can start in until
/// this is dropped.
pub(super) struct Claim {
    branch: String,
    admin: PathBuf,
    git_locked: bool,
    _held: File,
}

const NOT_OURS: &str = "not made by /worktree new";

/// Claims `tree`, or says why it does not count as one made here: it must be a
/// real folder in `.worktrees/`, registered to this repository, unused and
/// still on the branch it was made on.
pub(super) fn claim(root: &Path, tree: &Path) -> Result<Claim, String> {
    if !contained(root, tree) {
        return Err("a link, not a folder".into());
    }
    let (ok, listed) = write(root, WorktreeOp::List { porcelain: true })?;
    let listed = ok
        .then_some(listed)
        .ok_or("in a repository whose worktrees git cannot list")?;
    let (branch, git_locked) = registered(&listed, tree).ok_or("not a registered worktree")?;
    let admin = worktree_admin(tree).ok_or(NOT_OURS)?;
    let mut held = File::open(admin.join(WORKTREE_MARK)).map_err(|_| NOT_OURS)?;
    // Every process in the tree holds a shared lock, so an exclusive one shows
    // that there is none.
    held.try_lock()
        .map_err(|_| "in use or cannot lock ownership marker")?;
    let mut made = String::new();
    if held.read_to_string(&mut made).is_err() || made != format!("{branch}\n") {
        return Err("not on the branch /worktree new made".into());
    }
    Ok(Claim {
        branch,
        admin,
        git_locked,
        _held: held,
    })
}

/// The branch of `tree` in `git worktree list --porcelain`, empty when it has
/// none, and whether git has the tree locked.
fn registered(listed: &str, tree: &Path) -> Option<(String, bool)> {
    let tree = tree.canonicalize().ok()?;
    listed.split("\n\n").find_map(|stanza| {
        let path = git_bash_path(
            stanza.lines().next()?.strip_prefix("worktree ")?,
            cfg!(windows),
        );
        let branch = stanza
            .lines()
            .find_map(|line| line.strip_prefix("branch refs/heads/"));
        let locked = stanza
            .lines()
            .any(|line| line == "locked" || line.starts_with("locked "));
        (path.canonicalize().ok()? == tree).then(|| (branch.unwrap_or_default().into(), locked))
    })
}

fn worktree_entries(root: &Path) -> Result<Vec<PathBuf>, String> {
    let dir = root.join(".worktrees");
    let mut entries = match (worktrees_dir(root), dir.symlink_metadata()) {
        (Some(dir), _) => super::entries(&dir)?,
        (None, Err(err)) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        (None, Err(err)) => return Err(format!("Cannot inspect {}: {err}", dir.display())),
        (None, Ok(_)) => {
            return Err(format!(
                "✗ {} is not a folder in the repository.",
                dir.display()
            ))
        }
    };
    entries.sort();
    Ok(entries)
}

#[cfg(unix)]
#[test]
fn unreadable_worktree_metadata_is_not_an_empty_directory() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let error = worktree_entries(file.path()).unwrap_err();
    assert!(error.contains("Cannot inspect"), "{error}");
}

fn resolve_trunk(root: &Path) -> Result<Option<&'static str>, String> {
    for candidate in TRUNKS {
        let args = ["--verify", "--quiet", candidate];
        if read(root, GitRead::RevParse, args, GIT_TIMEOUT)?.0 {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// Upstream's `/worktree prune`, kept to trees made here: one goes only when
/// [`claim`] and [`judge`] find no reason to keep it. Its branch is then deleted
/// with `branch -d`.
pub(super) fn prune(root: &Path, dry_run: bool) -> Result<String, String> {
    let trunk = resolve_trunk(root)?;
    let (mut lines, mut kept) = (Vec::new(), Vec::new());
    for entry in worktree_entries(root)? {
        if entry.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        let name = entry.file_name().unwrap_or_default().to_string_lossy();
        match prune_one(root, &entry, &name, trunk, dry_run) {
            Ok(action) => lines.push(action),
            Err(reason) => kept.push(format!("    {name}: {reason}")),
        }
    }
    lines.push(match (lines.len(), dry_run) {
        (0, _) => "  Nothing to reclaim: no verified clean, unused trees.".to_string(),
        (n, true) => format!("  {n} action(s) planned."),
        (n, false) => format!("  {n} action(s) done."),
    });
    if !kept.is_empty() {
        lines.push(format!(
            "  Preserved or could not verify {} tree(s):",
            kept.len()
        ));
        lines.extend(kept);
    }
    Ok(lines.join("\n"))
}

/// What was, or would be, done with `tree`, or why it stays. The claim lasts
/// until git has finished, so no process starts in a tree that is going.
fn prune_one(
    root: &Path,
    tree: &Path,
    name: &str,
    trunk: Option<&str>,
    dry_run: bool,
) -> Result<String, String> {
    let claim = claim(root, tree)?;
    judge(tree, &claim, trunk)?;
    if dry_run {
        return Ok(format!("  would remove {name} (clean and merged)"));
    }
    if !write(tree, WorktreeOp::Remove { root, tree })?.0 {
        return Err("failed to remove worktree".into());
    }
    let deleted = write(root, WorktreeOp::DeleteBranch(&claim.branch));
    Ok(removal_report(name, &claim.branch, deleted))
}

/// Why `tree` must stay, or `Ok` when it is clean and merged.
fn judge(tree: &Path, claim: &Claim, trunk: Option<&str>) -> Result<(), String> {
    if claim.git_locked {
        return Err("locked".into());
    }
    // Even a clean, merged HEAD can have work in the linked Git directory.
    if [
        "MERGE_HEAD",
        "BISECT_START",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "sequencer",
        "rebase-merge",
        "rebase-apply",
        "index.lock",
    ]
    .iter()
    .any(|work| claim.admin.join(work).try_exists().unwrap_or(true))
    {
        return Err("Git operation in progress".into());
    }
    fixed_config(tree)?;
    // Status can miss edits under assume-unchanged or skip-worktree.
    // Only an ordinary cached entry has an uppercase H with ls-files -v.
    let (ok, files) = read(tree, GitRead::LsFiles, ["-v", "-z"], GIT_TIMEOUT)?;
    if !ok
        || files
            .split_terminator('\0')
            .any(|file| !file.starts_with("H "))
    {
        return Err("cannot verify all tracked files".into());
    }
    let trunk = trunk.ok_or("no trunk to compare with")?;
    let range = format!("{trunk}..HEAD");
    // A range git cannot read counts as unmerged work.
    let (ok, out) = read(tree, GitRead::Log, ["--format=%H", &range], GIT_TIMEOUT)?;
    if !ok || !out.is_empty() {
        let short = trunk
            .trim_start_matches("refs/heads/")
            .trim_start_matches("refs/remotes/");
        return Err(format!("commits not on {short}"));
    }
    // Last, so that little time passes before git deletes the files.
    clean(tree)?
        .then_some(())
        .ok_or("uncommitted, untracked or ignored files".into())
}

/// `worktree remove` deletes ignored files, and the repository's
/// `status.showUntrackedFiles` could hide untracked ones, so both are asked
/// for. A status git cannot read counts as uncommitted work.
fn clean(tree: &Path) -> Result<bool, String> {
    let args = ["--porcelain", "--ignored", "--untracked-files=normal"];
    let (ok, out) = read(tree, GitRead::Status, args, GIT_TIMEOUT)?;
    if !ok || !out.is_empty() {
        return Ok(false);
    }
    // Git reports no file inside a submodule folder, even one that is not
    // initialised, but `worktree remove` deletes them.
    let (ok, index) = read(tree, GitRead::LsFiles, ["-s", "-z"], GIT_TIMEOUT)?;
    for entry in index.split_terminator('\0') {
        let submodule = entry.strip_prefix("160000 ");
        if let Some((_, path)) = submodule.and_then(|entry| entry.split_once('\t')) {
            if !super::entries(&tree.join(path))?.is_empty() {
                return Ok(false);
            }
        }
    }
    Ok(ok)
}

// Tree removal has already succeeded even if branch deletion times out.
fn removal_report(name: &str, branch: &str, deleted: Result<(bool, String), String>) -> String {
    match deleted {
        Ok((true, _)) => format!("  removed {name} and branch {branch}"),
        Ok((false, _)) => format!("  removed {name} (branch {branch} kept: not fully merged)"),
        Err(err) => format!("  removed {name} (check branch {branch}: {err})"),
    }
}

#[test]
fn a_branch_timeout_does_not_hide_a_removed_tree() {
    let report = removal_report("task", "hermes/task", Err("timeout".to_string()));
    assert_eq!(report, "  removed task (check branch hermes/task: timeout)");
}

#[test]
fn locks_with_reasons_apply_only_to_their_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let [first, second] = ["first", "second"].map(|name| tmp.path().join(name));
    std::fs::create_dir(&first).unwrap();
    std::fs::create_dir(&second).unwrap();
    let listed = format!(
        "worktree {}\nlocked in use\n\nworktree {}\nbranch refs/heads/free\n",
        first.display(),
        second.display()
    );
    assert_eq!(registered(&listed, &first), Some((String::new(), true)));
    assert_eq!(registered(&listed, &second), Some(("free".into(), false)));
    let listed = listed.replace("locked in use", "locked");
    assert_eq!(registered(&listed, &first), Some((String::new(), true)));
    assert_eq!(registered(&listed, tmp.path()), None);
}
