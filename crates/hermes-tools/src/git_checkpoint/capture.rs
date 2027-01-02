// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Bounded workspace checkpoint capture using isolated temporary indexes (`T3C-1`).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tempfile::TempDir;

use super::fs_ops::{
    extract_gitlink_paths, hash_reader_blob_oid, open_regular_nofollow, reject_gitlink_paths,
    reject_symbolic_ref, BlobHashAlg,
};
use super::limits::{
    check_deadline, empty_hooks_dir, hardened_git_cmd, resolve_worktree_info, run_git_checked,
    validate_hex_oid, validate_identifier, validate_rel_path_with_excluded, CheckpointError,
    CheckpointLimits, ExcludedDirs, WorktreeInfo, CHECKPOINT_REF_PREFIX, MAX_META_STDOUT_BYTES,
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

pub(crate) fn parse_ls_files_stage_z(
    raw: &[u8],
) -> Result<BTreeMap<String, (String, String)>, CheckpointError> {
    let mut entries = BTreeMap::new();
    for entry in raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let tab = entry
            .iter()
            .position(|&b| b == b'\t')
            .ok_or_else(|| CheckpointError::GitFailed("malformed ls-files entry".into()))?;
        let header = std::str::from_utf8(&entry[..tab])
            .map_err(|_| CheckpointError::GitFailed("non-UTF-8 ls-files header".into()))?;
        let mut parts = header.split_whitespace();
        let mode = parts
            .next()
            .ok_or_else(|| CheckpointError::GitFailed("missing mode in ls-files".into()))?;
        let oid = parts
            .next()
            .ok_or_else(|| CheckpointError::GitFailed("missing oid in ls-files".into()))?;
        let path = std::str::from_utf8(&entry[tab + 1..])
            .map_err(|_| CheckpointError::InvalidPath("non-UTF-8 path in ls-files".into()))?;
        entries.insert(path.to_owned(), (mode.to_owned(), oid.to_owned()));
    }
    Ok(entries)
}

pub(crate) fn parse_ls_tree_r_z(
    raw: &[u8],
) -> Result<BTreeMap<String, (String, String)>, CheckpointError> {
    let mut entries = BTreeMap::new();
    for entry in raw.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let tab = entry
            .iter()
            .position(|&b| b == b'\t')
            .ok_or_else(|| CheckpointError::GitFailed("malformed ls-tree entry".into()))?;
        let header = std::str::from_utf8(&entry[..tab])
            .map_err(|_| CheckpointError::GitFailed("non-UTF-8 ls-tree header".into()))?;
        let mut parts = header.split_whitespace();
        let mode = parts
            .next()
            .ok_or_else(|| CheckpointError::GitFailed("missing mode in ls-tree".into()))?;
        let _kind = parts
            .next()
            .ok_or_else(|| CheckpointError::GitFailed("missing kind in ls-tree".into()))?;
        let oid = parts
            .next()
            .ok_or_else(|| CheckpointError::GitFailed("missing oid in ls-tree".into()))?;
        let path = std::str::from_utf8(&entry[tab + 1..])
            .map_err(|_| CheckpointError::InvalidPath("non-UTF-8 path in ls-tree".into()))?;
        entries.insert(path.to_owned(), (mode.to_owned(), oid.to_owned()));
    }
    Ok(entries)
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

#[cfg(unix)]
fn worktree_mode_differs(meta: &std::fs::Metadata, index_mode: &str) -> bool {
    file_git_mode(meta) != index_mode
}

#[cfg(not(unix))]
fn worktree_mode_differs(_meta: &std::fs::Metadata, _index_mode: &str) -> bool {
    false
}

type EntryMap = BTreeMap<String, (String, String)>;

struct TrackedScan {
    dirty: Vec<String>,
    gitlinks: Vec<String>,
}

struct CapturePayloads {
    existing: Vec<(String, Vec<u8>, &'static str)>,
    deleted: Vec<String>,
    total_bytes: u64,
}

fn load_index_and_head_entries(
    info: &WorktreeInfo,
    hooks_dir: &Path,
    deadline: Instant,
) -> Result<(EntryMap, EntryMap, Vec<String>), CheckpointError> {
    let mut idx_cmd = hardened_git_cmd(&info.top, hooks_dir, None)?;
    idx_cmd.args(["ls-files", "--stage", "-z"]);
    let idx_raw = run_git_checked(idx_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
    let index_entries = parse_ls_files_stage_z(&idx_raw)?;
    let mut gitlinks = extract_gitlink_paths(&idx_raw);

    let head_entries = if let Some(ref head) = info.head_oid {
        let mut tree_cmd = hardened_git_cmd(&info.top, hooks_dir, None)?;
        tree_cmd.args(["ls-tree", "-r", "-z", head]);
        let tree_raw = run_git_checked(tree_cmd, None, deadline, MAX_META_STDOUT_BYTES)?;
        gitlinks.extend(extract_gitlink_paths(&tree_raw));
        parse_ls_tree_r_z(&tree_raw)?
    } else {
        BTreeMap::new()
    };
    Ok((index_entries, head_entries, gitlinks))
}

fn tracked_worktree_dirty_rel(
    top: &Path,
    path: &str,
    mode: &str,
    oid: &str,
    excluded: &ExcludedDirs,
    deadline: Instant,
) -> Result<Option<String>, CheckpointError> {
    let safe_rel = validate_rel_path_with_excluded(top, Path::new(path), excluded)?;
    let abs = top.join(&safe_rel);
    let Some(mut file) = open_regular_nofollow(&abs, &safe_rel)? else {
        return Ok(Some(safe_rel));
    };
    let meta = file.metadata()?;
    let alg = BlobHashAlg::from_oid(oid)?;
    let dirty = worktree_mode_differs(&meta, mode)
        || hash_reader_blob_oid(&mut file, meta.len(), alg, deadline)?.as_deref() != Some(oid);
    Ok(dirty.then_some(safe_rel))
}

/// Discovers modified/added/deleted tracked paths purely from Git index/tree
/// metadata and raw streaming Rust blob hashing, never invoking `git status`
/// or repository-configured clean/process filters.
fn collect_tracked_dirty_paths(
    info: &WorktreeInfo,
    hooks_dir: &Path,
    excluded: &ExcludedDirs,
    deadline: Instant,
) -> Result<TrackedScan, CheckpointError> {
    let (index_entries, head_entries, gitlinks) =
        load_index_and_head_entries(info, hooks_dir, deadline)?;
    let mut dirty = BTreeSet::new();
    for (path, head_entry) in &head_entries {
        if index_entries.get(path) != Some(head_entry) {
            dirty.insert(path.clone());
        }
    }
    for (path, (mode, oid)) in &index_entries {
        check_deadline(deadline)?;
        if mode == "120000" {
            return Err(CheckpointError::SymlinkOrSpecialFile(path.clone()));
        }
        let matches_head = head_entries
            .get(path)
            .is_some_and(|(h_mode, h_oid)| h_mode == mode && h_oid == oid);
        if !matches_head {
            dirty.insert(path.clone());
            continue;
        }
        if mode == "160000" {
            continue;
        }
        if let Some(rel) =
            tracked_worktree_dirty_rel(&info.top, path, mode, oid, excluded, deadline)?
        {
            dirty.insert(rel);
        }
    }
    Ok(TrackedScan {
        dirty: dirty.into_iter().collect(),
        gitlinks,
    })
}

pub(super) fn read_regular_bounded(
    top: &Path,
    rel: &str,
    max_file_bytes: u64,
) -> Result<Option<(Vec<u8>, &'static str)>, CheckpointError> {
    let abs = top.join(rel);
    let Some(file) = open_regular_nofollow(&abs, rel)? else {
        return Ok(None);
    };
    let meta = file.metadata()?;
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
    capture_checkpoint_preserving(
        worktree_root,
        session_id,
        turn_id,
        explicit_paths,
        limits,
        &[],
    )
}

fn collect_capture_candidates(
    info: &WorktreeInfo,
    hooks_dir: &Path,
    excluded: &ExcludedDirs,
    explicit_paths: &[PathBuf],
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<Vec<String>, CheckpointError> {
    let scan = collect_tracked_dirty_paths(info, hooks_dir, excluded, deadline)?;
    let mut candidate_set: BTreeSet<String> = BTreeSet::new();
    for p in scan.dirty {
        let safe = validate_rel_path_with_excluded(&info.top, Path::new(&p), excluded)?;
        candidate_set.insert(safe);
    }
    for rel in explicit_paths {
        candidate_set.insert(validate_rel_path_with_excluded(&info.top, rel, excluded)?);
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
    reject_gitlink_paths(&scan.gitlinks, &captured_paths)?;
    Ok(captured_paths)
}

fn read_capture_payloads(
    top: &Path,
    captured_paths: &[String],
    limits: &CheckpointLimits,
    deadline: Instant,
) -> Result<CapturePayloads, CheckpointError> {
    let mut total_bytes: u64 = 0;
    let mut existing = Vec::new();
    let mut deleted = Vec::new();
    for rel in captured_paths {
        check_deadline(deadline)?;
        match read_regular_bounded(top, rel, limits.max_file_bytes)? {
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
    Ok(CapturePayloads {
        existing,
        deleted,
        total_bytes,
    })
}

fn write_temp_index_tree(
    info: &WorktreeInfo,
    hooks_dir: &Path,
    payloads: CapturePayloads,
    deadline: Instant,
) -> Result<String, CheckpointError> {
    let index_dir = TempDir::new()?;
    let idx_path = index_dir.path().join("index");
    if let Some(ref head) = info.head_oid {
        let mut rt = hardened_git_cmd(&info.top, hooks_dir, Some(&idx_path))?;
        rt.args(["read-tree", head]);
        run_git_checked(rt, None, deadline, MAX_META_STDOUT_BYTES)?;
    }
    if !payloads.existing.is_empty() {
        let mut index_info = Vec::new();
        for (rel, bytes, mode) in payloads.existing {
            let mut ho = hardened_git_cmd(&info.top, hooks_dir, None)?;
            ho.args(["hash-object", "-w", "--no-filters", "--stdin"]);
            let oid_raw = run_git_checked(ho, Some(bytes), deadline, MAX_META_STDOUT_BYTES)?;
            let blob_oid = validate_hex_oid(String::from_utf8_lossy(&oid_raw).trim())?.to_owned();
            index_info.extend_from_slice(format!("{mode} {blob_oid}\t{rel}\0").as_bytes());
        }
        let mut ui = hardened_git_cmd(&info.top, hooks_dir, Some(&idx_path))?;
        ui.args(["update-index", "-z", "--index-info"]);
        run_git_checked(ui, Some(index_info), deadline, MAX_META_STDOUT_BYTES)?;
    }
    if !payloads.deleted.is_empty() {
        let mut rm = hardened_git_cmd(&info.top, hooks_dir, Some(&idx_path))?;
        rm.args(["update-index", "--force-remove", "--"]);
        rm.args(&payloads.deleted);
        run_git_checked(rm, None, deadline, MAX_META_STDOUT_BYTES)?;
    }
    let mut wt = hardened_git_cmd(&info.top, hooks_dir, Some(&idx_path))?;
    wt.arg("write-tree");
    let tree_raw = run_git_checked(wt, None, deadline, MAX_META_STDOUT_BYTES)?;
    Ok(validate_hex_oid(String::from_utf8_lossy(&tree_raw).trim())?.to_owned())
}

fn commit_and_record_ref(
    info: &WorktreeInfo,
    hooks_dir: &Path,
    tree_oid: &str,
    session: &str,
    turn: &str,
    deadline: Instant,
) -> Result<(String, String), CheckpointError> {
    let mut ct = hardened_git_cmd(&info.top, hooks_dir, None)?;
    ct.args(["commit-tree", tree_oid]);
    if let Some(ref head) = info.head_oid {
        ct.args(["-p", head]);
    }
    ct.args(["-m", &format!("reformed-checkpoint {session}/{turn}")]);
    let commit_raw = run_git_checked(ct, None, deadline, MAX_META_STDOUT_BYTES)?;
    let commit_oid = validate_hex_oid(String::from_utf8_lossy(&commit_raw).trim())?.to_owned();

    let ref_name = format!("{CHECKPOINT_REF_PREFIX}/{session}/{turn}");
    reject_symbolic_ref(&info.top, hooks_dir, &ref_name, deadline)?;
    let mut ur = hardened_git_cmd(&info.top, hooks_dir, None)?;
    ur.args(["update-ref", "--no-deref", &ref_name, &commit_oid]);
    run_git_checked(ur, None, deadline, MAX_META_STDOUT_BYTES)?;
    Ok((commit_oid, ref_name))
}

/// Captures a bounded workspace snapshot whilst guaranteeing that every ref in
/// `preserve_refs` is exempt from `max_retained_turns` pruning.
pub fn capture_checkpoint_preserving(
    worktree_root: &Path,
    session_id: &str,
    turn_id: &str,
    explicit_paths: &[PathBuf],
    limits: &CheckpointLimits,
    preserve_refs: &[&str],
) -> Result<CheckpointRecord, CheckpointError> {
    let deadline = Instant::now() + limits.command_timeout;
    let session = validate_identifier(session_id)?;
    let turn = validate_identifier(turn_id)?;
    let hooks_dir = empty_hooks_dir()?;
    let hd = hooks_dir.path();
    let info = resolve_worktree_info(worktree_root, hd, deadline)?;
    let excluded = ExcludedDirs::from_worktree(&info);

    let captured_paths =
        collect_capture_candidates(&info, hd, &excluded, explicit_paths, limits, deadline)?;
    let payloads = read_capture_payloads(&info.top, &captured_paths, limits, deadline)?;
    let total_bytes = payloads.total_bytes;
    let tree_oid = write_temp_index_tree(&info, hd, payloads, deadline)?;
    let (commit_oid, ref_name) =
        commit_and_record_ref(&info, hd, &tree_oid, session, turn, deadline)?;

    let mut keep_refs: Vec<&str> = Vec::with_capacity(preserve_refs.len() + 1);
    keep_refs.push(&ref_name);
    keep_refs.extend_from_slice(preserve_refs);
    prune_session_refs(&info.top, hd, session, &keep_refs, limits, deadline)?;

    Ok(CheckpointRecord {
        repo_common_dir: info.common_dir,
        worktree_root: info.top,
        session_id: session.to_owned(),
        turn_id: turn.to_owned(),
        ref_name,
        commit_oid,
        tree_oid,
        head_oid: info.head_oid,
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
    let info = resolve_worktree_info(worktree_root, hooks_dir.path(), deadline)?;
    list_refs_chronological(&info.top, hooks_dir.path(), session, deadline)
}

/// Prunes excess hidden checkpoint refs for `session_id` beyond `limits.max_retained_turns`
/// whilst preserving every ref listed in `keep_refs`.
pub fn prune_session_checkpoints(
    worktree_root: &Path,
    session_id: &str,
    keep_refs: &[&str],
    limits: &CheckpointLimits,
) -> Result<(), CheckpointError> {
    let deadline = Instant::now() + limits.command_timeout;
    let session = validate_identifier(session_id)?;
    let hooks_dir = empty_hooks_dir()?;
    let info = resolve_worktree_info(worktree_root, hooks_dir.path(), deadline)?;
    prune_session_refs(
        &info.top,
        hooks_dir.path(),
        session,
        keep_refs,
        limits,
        deadline,
    )
}

fn list_refs_chronological(
    top: &Path,
    hooks_dir: &Path,
    session: &str,
    deadline: Instant,
) -> Result<Vec<String>, CheckpointError> {
    let prefix = format!("{CHECKPOINT_REF_PREFIX}/{session}/");
    let mut cmd = hardened_git_cmd(top, hooks_dir, None)?;
    // Git treats the last `--sort` key as primary: sort by creatordate primary, refname tie-breaker.
    cmd.args([
        "for-each-ref",
        "--format=%(refname)",
        "--sort=refname",
        "--sort=creatordate",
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
    keep_refs: &[&str],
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
    for old_ref in refs
        .into_iter()
        .filter(|r| !keep_refs.iter().any(|k| k == r))
        .take(excess)
    {
        reject_symbolic_ref(top, hooks_dir, &old_ref, deadline)?;
        let mut del = hardened_git_cmd(top, hooks_dir, None)?;
        del.args(["update-ref", "--no-deref", "-d", &old_ref]);
        run_git_checked(del, None, deadline, MAX_META_STDOUT_BYTES)?;
    }
    Ok(())
}
