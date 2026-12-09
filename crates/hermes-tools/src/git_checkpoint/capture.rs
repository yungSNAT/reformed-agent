//! Bounded workspace checkpoint capture using isolated temporary indexes (`T3C-1`).

use std::collections::BTreeSet;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use super::limits::{
    empty_hooks_dir, hardened_git_cmd, resolve_worktree_info, run_git_bounded, run_git_checked,
    validate_hex_oid, validate_identifier, validate_rel_path, CheckpointError, CheckpointLimits,
    CHECKPOINT_REF_PREFIX, MAX_META_STDOUT_BYTES,
};

/// Durable metadata describing a single captured workspace checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRecord {
    pub repo_common_dir: PathBuf,
    pub worktree_root: PathBuf,
    pub session_id: String,
    pub turn_id: String,
    pub ref_name: String,
    pub commit_oid: String,
    pub tree_oid: String,
    pub head_oid: Option<String>,
    pub captured_paths: Vec<String>,
    pub total_bytes: u64,
    pub complete: bool,
}

pub(crate) fn parse_porcelain_z(raw: &[u8]) -> Result<Vec<String>, CheckpointError> {
    let mut paths = Vec::new();
    let mut iter = raw.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(entry) = iter.next() {
        if entry.len() < 4 {
            return Err(CheckpointError::GitFailed(
                "malformed porcelain status entry".into(),
            ));
        }
        let x = entry[0];
        let y = entry[1];
        let path = std::str::from_utf8(&entry[3..])
            .map_err(|_| CheckpointError::InvalidPath("non-UTF-8 path in git status".into()))?
            .to_owned();
        paths.push(path);
        // Rename/copy porcelain entries emit an extra NUL-terminated source path (no 3-byte prefix).
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            if let Some(orig_bytes) = iter.next() {
                let orig = std::str::from_utf8(orig_bytes)
                    .map_err(|_| {
                        CheckpointError::InvalidPath("non-UTF-8 rename source in git status".into())
                    })?
                    .to_owned();
                paths.push(orig);
            }
        }
    }
    Ok(paths)
}

fn collect_tracked_dirty_paths(
    top: &Path,
    hooks_dir: &Path,
    deadline: Instant,
) -> Result<Vec<String>, CheckpointError> {
    let mut cmd = hardened_git_cmd(top, hooks_dir, None)?;
    cmd.args(["status", "--porcelain=v1", "-z", "-uno"]);
    let raw = run_git_checked(cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    parse_porcelain_z(&raw)
}

fn path_matches_or_under(candidate: &str, gitlink: &str) -> bool {
    candidate == gitlink
        || candidate
            .strip_prefix(gitlink)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn extract_gitlink_paths(raw: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        if entry.starts_with(b"160000 ") {
            if let Some(tab) = entry.iter().position(|&b| b == b'\t') {
                out.push(String::from_utf8_lossy(&entry[tab + 1..]).into_owned());
            }
        }
    }
    out
}

fn reject_submodules(
    top: &Path,
    hooks_dir: &Path,
    head_oid: Option<&str>,
    paths: &[String],
    deadline: Instant,
) -> Result<(), CheckpointError> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut gitlinks = Vec::new();
    let mut idx_cmd = hardened_git_cmd(top, hooks_dir, None)?;
    idx_cmd.args(["ls-files", "--stage", "-z"]);
    let idx_raw = run_git_checked(idx_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    gitlinks.extend(extract_gitlink_paths(&idx_raw));

    if let Some(head) = head_oid {
        let mut tree_cmd = hardened_git_cmd(top, hooks_dir, None)?;
        tree_cmd.args(["ls-tree", "-r", "-z", head]);
        let tree_raw = run_git_checked(tree_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
        gitlinks.extend(extract_gitlink_paths(&tree_raw));
    }
    for rel in paths {
        if let Some(gl) = gitlinks.iter().find(|g| path_matches_or_under(rel, g)) {
            return Err(CheckpointError::SubmoduleUnsupported(gl.clone()));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn file_git_mode(meta: &std::fs::Metadata) -> &'static str {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o111 != 0 {
        "100755"
    } else {
        "100644"
    }
}

#[cfg(not(unix))]
fn file_git_mode(_meta: &std::fs::Metadata) -> &'static str {
    "100644"
}

fn require_regular(ft: std::fs::FileType, rel: &str) -> Result<(), CheckpointError> {
    if !ft.is_file() {
        return Err(CheckpointError::SymlinkOrSpecialFile(rel.to_owned()));
    }
    Ok(())
}

pub(super) fn read_regular_bounded(
    top: &Path,
    rel: &str,
    max_file_bytes: u64,
) -> Result<Option<(Vec<u8>, &'static str)>, CheckpointError> {
    let abs = top.join(rel);
    let sym = match std::fs::symlink_metadata(&abs) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CheckpointError::Io(e)),
    };
    require_regular(sym.file_type(), rel)?;
    let file = std::fs::File::open(&abs)?;
    let meta = file.metadata()?;
    require_regular(meta.file_type(), rel)?;
    let mut buf = Vec::new();
    file.take(max_file_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > max_file_bytes {
        return Err(CheckpointError::FileTooLarge {
            path: rel.to_owned(),
            bytes: buf.len() as u64,
            limit: max_file_bytes,
        });
    }
    Ok(Some((buf, file_git_mode(&meta))))
}

fn reject_symbolic_ref(
    top: &Path,
    hooks_dir: &Path,
    ref_name: &str,
    deadline: Instant,
) -> Result<(), CheckpointError> {
    let mut sym = hardened_git_cmd(top, hooks_dir, None)?;
    sym.args(["symbolic-ref", "--quiet", ref_name]);
    let out = run_git_bounded(sym, None, deadline, MAX_META_STDOUT_BYTES)?;
    if out.status.success() {
        return Err(CheckpointError::SymbolicRef(ref_name.to_owned()));
    }
    Ok(())
}

/// Captures a bounded workspace snapshot into an isolated temporary index and
/// records a hidden ref under `refs/reformed-checkpoints/<session_id>/<turn_id>`.
///
/// Reads raw file bytes directly in Rust (bypassing all Git clean/smudge/process
/// filters), never modifies the user's `HEAD`, real staging index, or stash, and
/// never automatically captures arbitrary untracked or ignored files.
pub fn capture_checkpoint(
    worktree_root: &Path,
    session_id: &str,
    turn_id: &str,
    explicit_paths: &[PathBuf],
    limits: &CheckpointLimits,
) -> Result<CheckpointRecord, CheckpointError> {
    let deadline = Instant::now() + limits.command_timeout;
    let session = validate_identifier(session_id)?;
    let turn = validate_identifier(turn_id)?;
    let hooks_dir = empty_hooks_dir()?;
    let (top, common, head_oid) = resolve_worktree_info(worktree_root, hooks_dir.path(), deadline)?;

    let mut candidate_set: BTreeSet<String> = BTreeSet::new();
    for p in collect_tracked_dirty_paths(&top, hooks_dir.path(), deadline)? {
        candidate_set.insert(validate_rel_path(&top, Path::new(&p))?);
    }
    for rel in explicit_paths {
        candidate_set.insert(validate_rel_path(&top, rel)?);
    }
    if candidate_set.len() > limits.max_files {
        return Err(CheckpointError::BudgetExceeded {
            detail: format!(
                "{} files exceeds max_files {}",
                candidate_set.len(),
                limits.max_files
            ),
        });
    }

    let captured_paths: Vec<String> = candidate_set.into_iter().collect();
    reject_submodules(
        &top,
        hooks_dir.path(),
        head_oid.as_deref(),
        &captured_paths,
        deadline,
    )?;

    let mut total_bytes: u64 = 0;
    let mut existing: Vec<(String, Vec<u8>, &'static str)> = Vec::new();
    let mut deleted: Vec<String> = Vec::new();
    for rel in &captured_paths {
        match read_regular_bounded(&top, rel, limits.max_file_bytes)? {
            Some((bytes, mode)) => {
                total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                if total_bytes > limits.max_total_bytes {
                    return Err(CheckpointError::BudgetExceeded {
                        detail: format!(
                            "{total_bytes} bytes exceeds max_total_bytes {}",
                            limits.max_total_bytes
                        ),
                    });
                }
                existing.push((rel.clone(), bytes, mode));
            }
            None => deleted.push(rel.clone()),
        }
    }

    // Isolated temporary index inside a private directory owned for the full capture.
    let index_dir = TempDir::new()?;
    let idx_path = index_dir.path().join("index");

    if let Some(ref head) = head_oid {
        let mut rt = hardened_git_cmd(&top, hooks_dir.path(), Some(&idx_path))?;
        rt.args(["read-tree", head]);
        run_git_checked(rt, None, deadline, MAX_META_STDOUT_BYTES)?;
    }

    if !existing.is_empty() {
        let mut index_info = Vec::new();
        for (rel, bytes, mode) in existing {
            let mut ho = hardened_git_cmd(&top, hooks_dir.path(), None)?;
            ho.args(["hash-object", "-w", "--no-filters", "--stdin"]);
            let oid_raw = run_git_checked(ho, Some(bytes), deadline, MAX_META_STDOUT_BYTES)?;
            let blob_oid = validate_hex_oid(String::from_utf8_lossy(&oid_raw).trim())?.to_owned();
            index_info.extend_from_slice(format!("{mode} {blob_oid}\t{rel}\0").as_bytes());
        }
        let mut ui = hardened_git_cmd(&top, hooks_dir.path(), Some(&idx_path))?;
        ui.args(["update-index", "-z", "--index-info"]);
        run_git_checked(ui, Some(index_info), deadline, MAX_META_STDOUT_BYTES)?;
    }
    if !deleted.is_empty() {
        let mut rm = hardened_git_cmd(&top, hooks_dir.path(), Some(&idx_path))?;
        rm.args(["update-index", "--force-remove", "--"]);
        rm.args(&deleted);
        run_git_checked(rm, None, deadline, MAX_META_STDOUT_BYTES)?;
    }

    let mut wt = hardened_git_cmd(&top, hooks_dir.path(), Some(&idx_path))?;
    wt.arg("write-tree");
    let tree_raw = run_git_checked(wt, None, deadline, MAX_META_STDOUT_BYTES)?;
    let tree_oid = validate_hex_oid(String::from_utf8_lossy(&tree_raw).trim())?.to_owned();

    let mut ct = hardened_git_cmd(&top, hooks_dir.path(), None)?;
    ct.args(["commit-tree", &tree_oid]);
    if let Some(ref head) = head_oid {
        ct.args(["-p", head]);
    }
    ct.args(["-m", &format!("reformed-checkpoint {session}/{turn}")]);
    let commit_raw = run_git_checked(ct, None, deadline, MAX_META_STDOUT_BYTES)?;
    let commit_oid = validate_hex_oid(String::from_utf8_lossy(&commit_raw).trim())?.to_owned();

    let ref_name = format!("{CHECKPOINT_REF_PREFIX}/{session}/{turn}");
    reject_symbolic_ref(&top, hooks_dir.path(), &ref_name, deadline)?;
    let mut ur = hardened_git_cmd(&top, hooks_dir.path(), None)?;
    ur.args(["update-ref", "--no-deref", &ref_name, &commit_oid]);
    run_git_checked(ur, None, deadline, MAX_META_STDOUT_BYTES)?;

    prune_session_refs(&top, hooks_dir.path(), session, &ref_name, limits, deadline)?;

    Ok(CheckpointRecord {
        repo_common_dir: common,
        worktree_root: top,
        session_id: session.to_owned(),
        turn_id: turn.to_owned(),
        ref_name,
        commit_oid,
        tree_oid,
        head_oid,
        captured_paths,
        total_bytes,
        complete: true,
    })
}

/// Lists hidden checkpoint refs retained for `session_id` in chronological order.
pub fn list_session_checkpoints(
    worktree_root: &Path,
    session_id: &str,
    limits: &CheckpointLimits,
) -> Result<Vec<String>, CheckpointError> {
    let deadline = Instant::now() + limits.command_timeout;
    let session = validate_identifier(session_id)?;
    let hooks_dir = empty_hooks_dir()?;
    let (top, _, _) = resolve_worktree_info(worktree_root, hooks_dir.path(), deadline)?;
    list_refs_chronological(&top, hooks_dir.path(), session, deadline)
}

fn list_refs_chronological(
    top: &Path,
    hooks_dir: &Path,
    session: &str,
    deadline: Instant,
) -> Result<Vec<String>, CheckpointError> {
    let prefix = format!("{CHECKPOINT_REF_PREFIX}/{session}/");
    let mut cmd = hardened_git_cmd(top, hooks_dir, None)?;
    cmd.args([
        "for-each-ref",
        "--format=%(refname)",
        "--sort=creatordate",
        "--sort=refname",
        &prefix,
    ]);
    let raw = run_git_checked(cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    Ok(String::from_utf8_lossy(&raw)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect())
}

fn prune_session_refs(
    top: &Path,
    hooks_dir: &Path,
    session: &str,
    keep_ref: &str,
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<(), CheckpointError> {
    if limits.max_retained_turns == 0 {
        return Ok(());
    }
    let refs = list_refs_chronological(top, hooks_dir, session, deadline)?;
    if refs.len() <= limits.max_retained_turns {
        return Ok(());
    }
    let excess = refs.len() - limits.max_retained_turns;
    for old_ref in refs.into_iter().filter(|r| r != keep_ref).take(excess) {
        reject_symbolic_ref(top, hooks_dir, &old_ref, deadline)?;
        let mut del = hardened_git_cmd(top, hooks_dir, None)?;
        del.args(["update-ref", "--no-deref", "-d", &old_ref]);
        run_git_checked(del, None, deadline, MAX_META_STDOUT_BYTES)?;
    }
    Ok(())
}
