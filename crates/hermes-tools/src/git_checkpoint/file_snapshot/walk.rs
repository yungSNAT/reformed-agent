//! Safe workspace enumeration, path validation and excluded-directory normalization.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::git_checkpoint::limits::{check_deadline, validate_rel_path_excluding, CheckpointError};

/// Returns `true` when `meta` represents a symlink or Windows reparse point.
pub(super) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if has_reparse_attribute(meta.file_attributes()) {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

#[cfg(any(windows, test))]
fn has_reparse_attribute(attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Normalizes `path` by canonicalizing its longest existing ancestor and re-appending
/// any non-existent suffix segments so excluded paths match canonical workspace roots.
pub(super) fn normalize_path_with_ancestor(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let mut tail = Vec::new();
    let mut cursor = path;
    while let (Some(name), Some(parent)) = (cursor.file_name(), cursor.parent()) {
        tail.push(name.to_os_string());
        if let Ok(mut base) = fs::canonicalize(parent) {
            for seg in tail.into_iter().rev() {
                base.push(seg);
            }
            return base;
        }
        cursor = parent;
    }
    path.to_path_buf()
}

/// Validates a relative workspace path, rejecting control characters, traversal,
/// `.git` internals, symlinks and excluded directories.
pub(super) fn validate_snapshot_rel_path(
    workspace_root: &Path,
    rel: &Path,
    excluded_dirs: &[&Path],
) -> Result<String, CheckpointError> {
    let Some(raw) = rel.to_str() else {
        return Err(CheckpointError::InvalidPath(rel.display().to_string()));
    };
    if raw.chars().any(char::is_control) {
        return Err(CheckpointError::InvalidPath(rel.display().to_string()));
    }
    #[cfg(unix)]
    if raw.contains('\\') {
        return Err(CheckpointError::InvalidPath(rel.display().to_string()));
    }
    validate_rel_path_excluding(workspace_root, rel, excluded_dirs)
}

fn is_unsafe_manifest_segment(seg: &str) -> bool {
    matches!(seg, "" | "." | "..")
        || seg.eq_ignore_ascii_case(".git")
        || seg.contains(':')
        || seg.ends_with('.')
        || seg.ends_with(' ')
}

/// Lexically validates a manifest entry path without touching the workspace filesystem.
pub(super) fn validate_manifest_entry_path(raw: &str) -> Result<(), CheckpointError> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.chars().any(char::is_control)
        || raw.contains('\\')
    {
        return Err(CheckpointError::ProvenanceMismatch(format!(
            "unsafe path in snapshot manifest: {raw}"
        )));
    }
    if raw.split('/').any(is_unsafe_manifest_segment) {
        return Err(CheckpointError::ProvenanceMismatch(format!(
            "unsafe path segment in snapshot manifest: {raw}"
        )));
    }
    Ok(())
}

/// Builds the normalized list of excluded directories (always including `snapshot_root`).
pub(super) fn build_excluded_dirs(
    snapshot_root: &Path,
    extra_excluded: &[PathBuf],
) -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(extra_excluded.len() + 1);
    dirs.push(normalize_path_with_ancestor(snapshot_root));
    for dir in extra_excluded {
        dirs.push(normalize_path_with_ancestor(dir));
    }
    dirs.sort_unstable();
    dirs.dedup();
    dirs
}

fn is_excluded_dir(candidate: &Path, excluded: &[PathBuf]) -> bool {
    let norm = normalize_path_with_ancestor(candidate);
    excluded
        .iter()
        .any(|ex| candidate.starts_with(ex) || norm.starts_with(ex))
}

fn should_skip_walk_entry(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git")
        || name.to_ascii_lowercase().starts_with(".hermes-cp-restore-")
}

struct WalkState<'a> {
    workspace_root: &'a Path,
    excluded_dirs: &'a [PathBuf],
    excluded_refs: Vec<&'a Path>,
    max_files: usize,
    stack: Vec<(PathBuf, PathBuf)>,
    files: BTreeSet<String>,
}

/// Walks `workspace_root` iteratively without following symlinks, collecting regular file paths.
pub(super) fn collect_workspace_files(
    workspace_root: &Path,
    excluded_dirs: &[PathBuf],
    max_files: usize,
    deadline: Instant,
) -> Result<BTreeSet<String>, CheckpointError> {
    let excluded_refs = excluded_dirs.iter().map(PathBuf::as_path).collect();
    let mut state = WalkState {
        workspace_root,
        excluded_dirs,
        excluded_refs,
        max_files,
        stack: vec![(workspace_root.to_path_buf(), PathBuf::new())],
        files: BTreeSet::new(),
    };
    while let Some((dir, rel_dir)) = state.stack.pop() {
        check_deadline(deadline)?;
        for item in fs::read_dir(&dir)? {
            check_deadline(deadline)?;
            let entry = item?;
            let rel_path = rel_dir.join(entry.file_name());
            process_walk_entry(&mut state, &entry.path(), &rel_path)?;
        }
    }
    Ok(state.files)
}

fn process_walk_entry(
    state: &mut WalkState<'_>,
    entry_path: &Path,
    rel_path: &Path,
) -> Result<(), CheckpointError> {
    if entry_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(should_skip_walk_entry)
    {
        return Ok(());
    }
    let meta = fs::symlink_metadata(entry_path)?;
    if is_symlink_or_reparse(&meta) || (!meta.file_type().is_dir() && !meta.file_type().is_file()) {
        return Err(CheckpointError::SymlinkOrSpecialFile(
            rel_path.display().to_string(),
        ));
    }
    if meta.file_type().is_dir() {
        return visit_walk_dir(state, entry_path, rel_path);
    }
    visit_walk_file(state, rel_path)
}

fn visit_walk_dir(
    state: &mut WalkState<'_>,
    entry_path: &Path,
    rel_path: &Path,
) -> Result<(), CheckpointError> {
    if !is_excluded_dir(entry_path, state.excluded_dirs) {
        validate_snapshot_rel_path(state.workspace_root, rel_path, &state.excluded_refs)?;
        state
            .stack
            .push((entry_path.to_path_buf(), rel_path.to_path_buf()));
    }
    Ok(())
}

fn visit_walk_file(state: &mut WalkState<'_>, rel_path: &Path) -> Result<(), CheckpointError> {
    let safe_rel =
        validate_snapshot_rel_path(state.workspace_root, rel_path, &state.excluded_refs)?;
    state.files.insert(safe_rel);
    if state.files.len() > state.max_files {
        return Err(CheckpointError::BudgetExceeded {
            detail: format!("workspace exceeds max_files {}", state.max_files),
        });
    }
    Ok(())
}

#[test]
fn reparse_detection_ignores_unrelated_windows_attributes() {
    assert!(!has_reparse_attribute(0x10));
    assert!(has_reparse_attribute(0x410));
}

#[test]
fn exclusions_apply_to_the_normalized_directory_and_descendants() {
    let temp = tempfile::tempdir().expect("workspace");
    let root = fs::canonicalize(temp.path()).expect("root");
    let hidden = root.join("hidden");
    fs::create_dir(&hidden).expect("excluded dir");
    let excluded = std::slice::from_ref(&hidden);
    assert!(is_excluded_dir(&hidden, excluded));
    assert!(is_excluded_dir(&hidden.join("next"), excluded));
    fs::create_dir(root.join("other")).expect("sibling");
    assert!(is_excluded_dir(&root.join("other/../hidden"), excluded));
    assert!(!is_excluded_dir(&root.join("hidden-copy"), excluded));
}
