// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Filesystem & git metadata fingerprinting for `coding_context` snapshot caching.
//!
//! Covers `.git/HEAD`, resolved ref, `.git/index`, `.git/config`, merge/rebase
//! sentinel files, ignore/attribute files, and worktree entries with a 2-second
//! racy-mtime guard.

use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hermes_core::git::LazyFetchGuard;
use sha2::{Digest, Sha256};

const MAX_FULL_WALK_ENTRIES: usize = 128;
const MAX_WALK_DEPTH: usize = 16;
const RACY_MTIME_WINDOW: Duration = Duration::from_secs(2);
const MAX_RACY_HASH_BYTES: u64 = 4 * 1024 * 1024;
const MAX_CONFIG_READ_BYTES: u64 = 64 * 1024;
const IO_BUF_BYTES: usize = 64 * 1024;

const OVERRIDING_GIT_ENVS: &[&str] = &[
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_COUNT",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
];

const GIT_STATE_FILES: &[&str] = &[
    "MERGE_HEAD",
    "REBASE_HEAD",
    "CHERRY_PICK_HEAD",
    "FETCH_HEAD",
    "ORIG_HEAD",
    "REVERT_HEAD",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct GitFingerprint {
    pub(super) digest: [u8; 32],
    pub(super) full_worktree: bool,
}

struct WorktreeEntry {
    rel_path: PathBuf,
    full_path: PathBuf,
    is_dir: bool,
    meta: Metadata,
}

fn resolve_git_dirs(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot_git = root.join(".git");
    let meta = fs::metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git
    } else {
        let raw = fs::read_to_string(&dot_git).ok()?;
        let target = raw.trim().strip_prefix("gitdir:")?.trim();
        let joined = root.join(target);
        fs::canonicalize(&joined).unwrap_or(joined)
    };
    let commondir_file = git_dir.join("commondir");
    let common_dir = if commondir_file.is_file() {
        let raw = fs::read_to_string(&commondir_file).ok()?;
        let joined = git_dir.join(raw.trim());
        fs::canonicalize(&joined).unwrap_or(joined)
    } else {
        git_dir.clone()
    };
    Some((git_dir, common_dir))
}

fn mtime_nanos(meta: &Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |dur| dur.as_nanos())
}

fn is_racy_mtime(meta: &Metadata, now: SystemTime) -> bool {
    meta.modified()
        .ok()
        .and_then(|modified| now.duration_since(modified).ok())
        .is_none_or(|age| age < RACY_MTIME_WINDOW)
}

fn hash_file_contents(hasher: &mut Sha256, path: &Path, io_buf: &mut [u8]) -> Option<()> {
    let mut file = fs::File::open(path).ok()?;
    loop {
        let read = file.read(io_buf).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&io_buf[..read]);
    }
    Some(())
}

fn hash_optional_file(
    hasher: &mut Sha256,
    path: &Path,
    now: SystemTime,
    always_hash_limit: u64,
    io_buf: &mut [u8],
) -> Option<()> {
    let Ok(meta) = fs::metadata(path) else {
        hasher.update([0u8]);
        return Some(());
    };
    hasher.update([1u8, u8::from(meta.is_file())]);
    hasher.update(meta.len().to_le_bytes());
    hasher.update(mtime_nanos(&meta).to_le_bytes());
    if meta.is_file() && (meta.len() <= always_hash_limit || is_racy_mtime(&meta, now)) {
        if meta.len() > MAX_RACY_HASH_BYTES {
            return None;
        }
        hash_file_contents(hasher, path, io_buf)?;
    }
    Some(())
}

fn hash_git_config_if_static(hasher: &mut Sha256, path: &Path) -> Option<()> {
    let Ok(meta) = fs::metadata(path) else {
        hasher.update([0u8]);
        return Some(());
    };
    if !meta.is_file() || meta.len() > MAX_CONFIG_READ_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.windows(7).any(|w| w.eq_ignore_ascii_case(b"include")) {
        return None;
    }
    hasher.update([1u8]);
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(&bytes);
    Some(())
}

fn hash_git_metadata(
    hasher: &mut Sha256,
    root: &Path,
    git_dir: &Path,
    common_dir: &Path,
    now: SystemTime,
    io_buf: &mut [u8],
) -> Option<()> {
    let head_bytes = fs::read(git_dir.join("HEAD")).ok()?;
    hasher.update((head_bytes.len() as u64).to_le_bytes());
    hasher.update(&head_bytes);
    if let Some(ref_rel) = std::str::from_utf8(&head_bytes)
        .ok()
        .and_then(|head_str| head_str.trim().strip_prefix("ref:"))
    {
        let ref_rel = ref_rel.trim();
        hash_optional_file(hasher, &git_dir.join(ref_rel), now, 4096, io_buf)?;
        hash_optional_file(hasher, &common_dir.join(ref_rel), now, 4096, io_buf)?;
    }
    hash_optional_file(hasher, &common_dir.join("packed-refs"), now, 0, io_buf)?;
    hash_optional_file(hasher, &git_dir.join("index"), now, 0, io_buf)?;
    hash_git_config_if_static(hasher, &common_dir.join("config"))?;
    hash_git_config_if_static(hasher, &git_dir.join("config.worktree"))?;
    for name in GIT_STATE_FILES {
        hash_optional_file(hasher, &git_dir.join(name), now, 256, io_buf)?;
    }
    hash_optional_file(hasher, &root.join(".gitignore"), now, 0, io_buf)?;
    hash_optional_file(hasher, &root.join(".gitattributes"), now, 0, io_buf)?;
    hash_optional_file(
        hasher,
        &common_dir.join("info").join("exclude"),
        now,
        0,
        io_buf,
    )
}

fn read_dir_worktree_entries(
    dir: &Path,
    rel_prefix: &Path,
    skip_dot_git: bool,
    out: &mut Vec<WorktreeEntry>,
    limit: Option<usize>,
) -> Option<bool> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        if skip_dot_git && name == OsStr::new(".git") {
            continue;
        }
        if limit.is_some_and(|cap| out.len() >= cap) {
            return Some(false);
        }
        let file_type = entry.file_type().ok()?;
        let path = entry.path();
        let meta = if file_type.is_symlink() {
            fs::symlink_metadata(&path).ok()?
        } else {
            entry.metadata().ok()?
        };
        let is_dir = !file_type.is_symlink() && file_type.is_dir();
        out.push(WorktreeEntry {
            rel_path: rel_prefix.join(&name),
            full_path: path,
            is_dir,
            meta,
        });
    }
    Some(true)
}

fn collect_worktree_entries(root: &Path) -> Option<(Vec<WorktreeEntry>, bool)> {
    let mut entries = Vec::new();
    read_dir_worktree_entries(root, Path::new(""), true, &mut entries, None)?;
    let root_count = entries.len();
    if root_count > MAX_FULL_WALK_ENTRIES {
        return Some((entries, false));
    }
    let mut stack: Vec<(PathBuf, PathBuf, usize)> = entries
        .iter()
        .filter(|entry| entry.is_dir)
        .map(|entry| (entry.full_path.clone(), entry.rel_path.clone(), 1))
        .collect();
    while let Some((dir, rel, depth)) = stack.pop() {
        if depth > MAX_WALK_DEPTH {
            entries.truncate(root_count);
            return Some((entries, false));
        }
        let start = entries.len();
        if !read_dir_worktree_entries(&dir, &rel, false, &mut entries, Some(MAX_FULL_WALK_ENTRIES))?
        {
            entries.truncate(root_count);
            return Some((entries, false));
        }
        for entry in &entries[start..] {
            if entry.is_dir {
                stack.push((entry.full_path.clone(), entry.rel_path.clone(), depth + 1));
            }
        }
    }
    Some((entries, true))
}

fn hash_worktree_entries(
    hasher: &mut Sha256,
    mut entries: Vec<WorktreeEntry>,
    now: SystemTime,
    io_buf: &mut [u8],
) -> Option<()> {
    entries.sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
    hasher.update((entries.len() as u64).to_le_bytes());
    for entry in entries {
        let rel_str = entry.rel_path.to_string_lossy();
        hasher.update((rel_str.len() as u64).to_le_bytes());
        hasher.update(rel_str.as_bytes());
        hasher.update([u8::from(entry.is_dir), u8::from(entry.meta.is_file())]);
        hasher.update(entry.meta.len().to_le_bytes());
        hasher.update(mtime_nanos(&entry.meta).to_le_bytes());
        if entry.meta.is_file() && is_racy_mtime(&entry.meta, now) {
            if entry.meta.len() > MAX_RACY_HASH_BYTES {
                return None;
            }
            hash_file_contents(hasher, &entry.full_path, io_buf)?;
        }
    }
    Some(())
}

pub(super) fn compute_dirty_paths_digest(
    root: &Path,
    dirty_paths: &[PathBuf],
    now: SystemTime,
) -> Option<[u8; 32]> {
    let mut hasher = Sha256::new();
    let mut io_buf = vec![0u8; IO_BUF_BYTES];
    hasher.update((dirty_paths.len() as u64).to_le_bytes());
    for rel in dirty_paths {
        hash_optional_file(&mut hasher, &root.join(rel), now, 0, &mut io_buf)?;
    }
    Some(hasher.finalize().into())
}

pub(super) fn compute_git_fingerprint(
    root: &Path,
    guard: LazyFetchGuard,
    now: SystemTime,
) -> Option<GitFingerprint> {
    if OVERRIDING_GIT_ENVS
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return None;
    }
    let (git_dir, common_dir) = resolve_git_dirs(root)?;
    let mut hasher = Sha256::new();
    let mut io_buf = vec![0u8; IO_BUF_BYTES];
    let guard_tag = match guard {
        LazyFetchGuard::Flag => 1u8,
        LazyFetchGuard::NoPromisorRemote => 2u8,
        LazyFetchGuard::NoLazyFetchEnv => 3u8,
    };
    hasher.update([guard_tag]);
    hash_git_metadata(&mut hasher, root, &git_dir, &common_dir, now, &mut io_buf)?;
    let (entries, full_worktree) = collect_worktree_entries(root)?;
    hasher.update([u8::from(full_worktree)]);
    hash_worktree_entries(&mut hasher, entries, now, &mut io_buf)?;
    Some(GitFingerprint {
        digest: hasher.finalize().into(),
        full_worktree,
    })
}
