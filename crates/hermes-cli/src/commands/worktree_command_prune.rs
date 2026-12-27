// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::path::{Path, PathBuf};

use hermes_core::git::{GitRead, WorktreeOp};

use super::{
    admin_dir, admin_dirs, contained, git_bash_path, read, worktrees_dir, write, Active,
    GIT_TIMEOUT, OWNER_MARK, TRUNKS,
};

/// A registered worktree: its canonical path, its branch and whether it is
/// locked.
pub(super) struct Registered {
    pub(super) path: PathBuf,
    pub(super) branch: Option<String>,
    locked: bool,
}

struct PruneCtx<'a> {
    root: &'a Path,
    trees: Vec<Registered>,
    admins: Vec<(PathBuf, PathBuf)>,
    trunk: Option<&'static str>,
    dry_run: bool,
}

pub(super) fn registered(root: &Path) -> Result<Vec<Registered>, String> {
    let (ok, out) = write(root, WorktreeOp::List { porcelain: true })?;
    let out = ok
        .then_some(out)
        .ok_or("✗ Could not list registered worktrees.")?;
    Ok(parse_registered(&out))
}

fn parse_registered(out: &str) -> Vec<Registered> {
    let mut trees: Vec<Registered> = Vec::new();
    for line in out.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            let path = git_bash_path(path, cfg!(windows));
            trees.push(Registered {
                path: path.canonicalize().unwrap_or(path),
                branch: None,
                locked: false,
            });
        } else if let Some(last) = trees.last_mut() {
            if let Some(branch) = line.strip_prefix("branch refs/heads/") {
                last.branch = Some(branch.to_string());
            } else if line == "locked" || line.starts_with("locked ") {
                last.locked = true;
            }
        }
    }
    trees
}

#[test]
fn locks_with_reasons_apply_only_to_their_worktree() {
    let trees = parse_registered(
        "locked orphan\nworktree first\nlocked in use\n\nworktree second\nbranch refs/heads/free\n",
    );
    assert_eq!(trees.len(), 2);
    assert!(trees[0].locked);
    assert!(!trees[1].locked);
    assert_eq!(trees[1].branch.as_deref(), Some("free"));
}

fn worktree_entries(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut entries: Vec<PathBuf> = match worktrees_dir(root) {
        Some(dir) => super::entries(&dir)?,
        None => {
            let dir = root.join(".worktrees");
            match dir.symlink_metadata() {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(err) => return Err(format!("Cannot inspect {}: {err}", dir.display())),
                Ok(_) => {
                    return Err(format!(
                        "✗ {} is not a folder in the repository.",
                        dir.display()
                    ))
                }
            }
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

fn prune_one(
    ctx: &PruneCtx<'_>,
    entry: &Path,
    actions: &mut Vec<String>,
    kept: &mut Vec<String>,
) -> Result<(), String> {
    let name = entry
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let canonical = entry.canonicalize().unwrap_or_else(|_| entry.to_path_buf());
    let tree = ctx.trees.iter().find(|tree| tree.path == canonical);
    let branch = tree.and_then(|tree| tree.branch.as_deref());
    let reason = match tree {
        _ if !contained(ctx.root, entry) => Some("a link, not a folder".to_string()),
        None => Some("not a registered worktree".to_string()),
        Some(tree) if tree.locked => Some("locked".to_string()),
        Some(_) => match not_made_here(&ctx.admins, entry, branch) {
            Some(reason) => Some(reason.to_string()),
            None => judge(entry, ctx.trunk)?,
        },
    };
    match (reason, branch) {
        (Some(reason), _) => kept.push(format!("    {name}: {reason}")),
        (None, _) if ctx.dry_run => {
            actions.push(format!("  would remove {name} (clean and merged)"));
        }
        (None, branch) => {
            actions.push(remove(ctx.root, entry, &name, branch.unwrap_or_default())?);
        }
    }
    Ok(())
}

/// Upstream's `/worktree prune`, kept to trees `new` made in the real
/// `.worktrees/` folder: a tree goes only when it is registered, unlocked,
/// not this session's, still on the branch `new` made, has no changed,
/// untracked or ignored file and no commit beyond the trunk. That branch is
/// then deleted with `branch -d`.
pub(super) fn prune(root: &Path, active: Option<&Active>, dry_run: bool) -> Result<String, String> {
    let entries = worktree_entries(root)?;
    let ctx = PruneCtx {
        root,
        trees: registered(root)?,
        admins: admin_dirs(root)?,
        trunk: resolve_trunk(root)?,
        dry_run,
    };
    let active = active.and_then(|tree| tree.path.canonicalize().ok());
    let (mut actions, mut kept) = (Vec::new(), Vec::new());
    for entry in entries {
        let canonical = entry.canonicalize().unwrap_or_else(|_| entry.clone());
        let file = entry.symlink_metadata().is_ok_and(|meta| meta.is_file());
        if active.as_ref() == Some(&canonical) || file {
            continue;
        }
        if let Err(err) = prune_one(&ctx, &entry, &mut actions, &mut kept) {
            let name = entry.file_name().unwrap_or_default().to_string_lossy();
            kept.push(format!("    {name}: {err}"));
        }
    }
    let count = actions.len();
    let mut lines = actions;
    lines.push(match (count, dry_run) {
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

/// Why `tree`, on `branch`, does not count as one `new` made, or `None` when
/// its admin folder holds [`OWNER_MARK`] naming that branch.
pub(super) fn not_made_here(
    admins: &[(PathBuf, PathBuf)],
    tree: &Path,
    branch: Option<&str>,
) -> Option<&'static str> {
    let Some(admin) = admin_dir(admins, tree) else {
        return Some("not made by /worktree new");
    };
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
    .any(|marker| admin.join(marker).try_exists().unwrap_or(true))
    {
        return Some("Git operation in progress");
    }
    let Ok(mut file) = std::fs::File::open(admin.join(OWNER_MARK)) else {
        return Some("not made by /worktree new");
    };
    // Every user of the tree holds a shared lock, so an exclusive one shows
    // that there is none.
    if file.try_lock().is_err() {
        return Some("in use or cannot lock ownership marker");
    }
    let mut made = String::new();
    if std::io::Read::read_to_string(&mut file, &mut made).is_err()
        || !branch.is_some_and(|branch| made.strip_suffix('\n') == Some(branch))
    {
        return Some("not on the branch /worktree new made");
    }
    None
}

/// Why `tree` must stay, or `None` when it is clean and merged.
fn judge(tree: &Path, trunk: Option<&str>) -> Result<Option<String>, String> {
    // Status can miss edits under assume-unchanged or skip-worktree.
    // Only an ordinary cached entry has an uppercase H with ls-files -v.
    let (ok, files) = read(tree, GitRead::LsFiles, ["-v", "-z"], GIT_TIMEOUT)?;
    if !ok
        || files
            .split_terminator('\0')
            .any(|file| !file.starts_with("H "))
    {
        return Ok(Some("cannot verify all tracked files".to_string()));
    }
    // `worktree remove` deletes ignored files, and the repository's
    // `status.showUntrackedFiles` could hide untracked ones, so both are
    // asked for. A status git cannot read counts as uncommitted work.
    if !clean(tree)? {
        return Ok(Some(DIRTY.to_string()));
    }
    let Some(trunk) = trunk else {
        return Ok(Some("no trunk to compare with".to_string()));
    };
    let range = format!("{trunk}..HEAD");
    // A range git cannot read counts as unmerged work.
    let (ok, out) = read(tree, GitRead::Log, ["--format=%H", &range], GIT_TIMEOUT)?;
    let short = trunk
        .trim_start_matches("refs/heads/")
        .trim_start_matches("refs/remotes/");
    Ok((!ok || !out.is_empty()).then(|| format!("commits not on {short}")))
}

const DIRTY: &str = "uncommitted, untracked or ignored files";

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

pub(super) fn remove(root: &Path, tree: &Path, name: &str, branch: &str) -> Result<String, String> {
    // Checked again just before git acts, for a folder swapped for a link.
    if !contained(root, tree) {
        return Err("no longer a folder in .worktrees".into());
    }
    // Git refuses untracked work itself, but will silently delete ignored files.
    if !clean(tree)? {
        return Err(DIRTY.into());
    }
    // A session may have started in the tree since the first check.
    if let Some(reason) = not_made_here(&admin_dirs(root)?, tree, Some(branch)) {
        return Err(reason.into());
    }
    if !write(root, WorktreeOp::Remove(tree))?.0 {
        return Err("failed to remove worktree".into());
    }
    let deleted = write(root, WorktreeOp::DeleteBranch(branch));
    Ok(removal_report(name, branch, deleted))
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
