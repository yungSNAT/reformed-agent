// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Bounded, live-disk-validated cache for installed skill slash-command snapshots.
//!
//! `complete.slash`, `commands.catalog`, and `/skills` all consult the same snapshot of
//! installed `SKILL.md` files. Re-walking `<home>/skills`, parsing YAML frontmatter, and
//! running `SkillGuard` on every `/` keystroke dominates latency. This module caches
//! `Arc<SkillSlashCommandSnapshot>` keyed by every effective `SkillCommandResolverConfig`
//! field, `SkillGuard` mode environment variables, and a live recursive filesystem
//! fingerprint covering each `SKILL.md` and `<root>/.hub/lock.json`.
//!
//! Recently modified files (within [`RACY_SETTLE_WINDOW`], or with missing/future mtimes)
//! are additionally verified with a streaming SHA-256 content digest so same-tick,
//! same-length edits are never served stale. `skills.reload` explicitly invalidates and
//! refreshes the cached entry from disk.

use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, PoisonError, RwLock};
use std::time::{Duration, SystemTime};

use hermes_skills::MAX_INSTALL_RECORD_BYTES;
use hermes_tools::skill_commands::{
    installed_skill_slash_command_snapshot, SkillCommandResolverConfig, SkillSlashCommandSnapshot,
};
use sha2::{Digest, Sha256};

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;

/// Settle guard window for files whose modification time could share a tick with an edit.
const RACY_SETTLE_WINDOW: Duration = Duration::from_secs(2);

/// Maximum distinct `(config, guard-env)` snapshot entries retained in memory.
const MAX_CACHE_ENTRIES: usize = 16;

/// Depth bound preventing unbounded recursion through mutually linked directories.
const MAX_WALK_DEPTH: usize = 64;

/// Environment variables consulted by `SkillGuard::for_loaded_skills()`.
const GUARD_ENV_VARS: [&str; 3] = [
    "HERMES_SKILL_LOAD_GUARD_MODE",
    "HERMES_SKILL_GUARD_MODE",
    "HERMES_GUARD_MODE",
];

static SNAPSHOT_CACHE: LazyLock<SkillSnapshotCache> =
    LazyLock::new(|| SkillSnapshotCache::new(MAX_CACHE_ENTRIES));

/// Returns the current skill slash-command snapshot for `config`, reusing the cached
/// snapshot whenever config, guard env vars, and the live disk fingerprint match.
pub(super) fn snapshot(config: &SkillCommandResolverConfig) -> Arc<SkillSlashCommandSnapshot> {
    SNAPSHOT_CACHE.get_with(config, read_guard_env(), SystemTime::now())
}

/// Explicitly invalidates cached snapshots for `config.roots`, rescans disk, and stores
/// the freshly built snapshot.
pub(super) fn reload_snapshot(
    config: &SkillCommandResolverConfig,
) -> Arc<SkillSlashCommandSnapshot> {
    SNAPSHOT_CACHE.reload_with(config, read_guard_env(), SystemTime::now())
}

fn read_guard_env() -> [Option<OsString>; 3] {
    GUARD_ENV_VARS.map(std::env::var_os)
}

#[cfg(unix)]
#[derive(Debug, PartialEq, Eq)]
struct PlatformMeta {
    ino: u64,
    ctime: i64,
    ctime_nsec: i64,
    mode: u32,
}

#[cfg(unix)]
fn platform_meta(meta: &Metadata) -> PlatformMeta {
    use std::os::unix::fs::MetadataExt;
    PlatformMeta {
        ino: meta.ino(),
        ctime: meta.ctime(),
        ctime_nsec: meta.ctime_nsec(),
        mode: meta.mode(),
    }
}

#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
struct PlatformMeta {
    creation_time: u64,
    file_attributes: u32,
}

#[cfg(windows)]
fn platform_meta(meta: &Metadata) -> PlatformMeta {
    use std::os::windows::fs::MetadataExt;
    PlatformMeta {
        creation_time: meta.creation_time(),
        file_attributes: meta.file_attributes(),
    }
}

#[cfg(not(any(unix, windows)))]
#[derive(Debug, PartialEq, Eq)]
struct PlatformMeta;

#[cfg(not(any(unix, windows)))]
fn platform_meta(_: &Metadata) -> PlatformMeta {
    PlatformMeta
}

#[derive(Debug, PartialEq, Eq)]
enum ContentStamp {
    /// File mtime is older than `RACY_SETTLE_WINDOW`; metadata alone is authoritative.
    Settled,
    /// File mtime is within `RACY_SETTLE_WINDOW` (or absent/future); content SHA-256 verified.
    Hashed([u8; 32]),
    /// Entry is not a regular hashable file (directory, symlink lock record, or oversized).
    NotHashed,
}

#[derive(Debug, PartialEq, Eq)]
struct FileStamp {
    is_file: bool,
    len: u64,
    modified: Option<SystemTime>,
    platform: PlatformMeta,
    content: ContentStamp,
}

#[derive(Debug, PartialEq, Eq)]
struct SkillEntryStamp {
    dir: PathBuf,
    canonical_dir: Option<PathBuf>,
    stamp: FileStamp,
}

#[derive(Debug, PartialEq, Eq)]
enum RootFingerprint {
    Missing,
    Present {
        canonical: Option<PathBuf>,
        lock: Option<FileStamp>,
        skills: Vec<SkillEntryStamp>,
    },
}

#[derive(Debug, PartialEq, Eq)]
struct SkillsFingerprint {
    roots: Vec<RootFingerprint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CacheKey {
    roots: Vec<PathBuf>,
    enabled: Vec<String>,
    disabled: Vec<String>,
    platform: Option<String>,
    guard_env: [Option<OsString>; 3],
}

impl CacheKey {
    fn from_config(config: &SkillCommandResolverConfig, guard_env: [Option<OsString>; 3]) -> Self {
        Self {
            roots: config.roots.clone(),
            enabled: config.enabled.clone(),
            disabled: config.disabled.clone(),
            platform: config.platform.clone(),
            guard_env,
        }
    }

    fn matches(
        &self,
        config: &SkillCommandResolverConfig,
        guard_env: &[Option<OsString>; 3],
    ) -> bool {
        self.roots == config.roots
            && self.enabled == config.enabled
            && self.disabled == config.disabled
            && self.platform == config.platform
            && self.guard_env == *guard_env
    }
}

struct CacheEntry {
    key: CacheKey,
    fingerprint: SkillsFingerprint,
    snapshot: Arc<SkillSlashCommandSnapshot>,
}

struct CacheStore {
    entries: Vec<CacheEntry>,
    generation: u64,
}

impl CacheStore {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            generation: 0,
        }
    }

    fn lookup(
        &self,
        config: &SkillCommandResolverConfig,
        guard_env: &[Option<OsString>; 3],
        fingerprint: &SkillsFingerprint,
    ) -> Option<Arc<SkillSlashCommandSnapshot>> {
        self.entries
            .iter()
            .find(|entry| entry.key.matches(config, guard_env) && entry.fingerprint == *fingerprint)
            .map(|entry| Arc::clone(&entry.snapshot))
    }

    fn invalidate_roots(&mut self, roots: &[PathBuf]) -> u64 {
        self.entries.retain(|entry| entry.key.roots != roots);
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn store(&mut self, max_entries: usize, expected_generation: u64, entry: CacheEntry) {
        if self.generation != expected_generation {
            return;
        }
        if let Some(existing) = self.entries.iter_mut().find(|item| item.key == entry.key) {
            *existing = entry;
            return;
        }
        if self.entries.len() >= max_entries {
            self.entries.remove(0);
        }
        self.entries.push(entry);
    }
}

struct SkillSnapshotCache {
    max_entries: usize,
    store: RwLock<CacheStore>,
}

impl SkillSnapshotCache {
    fn new(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            store: RwLock::new(CacheStore::new()),
        }
    }

    fn scan_and_store(
        &self,
        config: &SkillCommandResolverConfig,
        guard_env: [Option<OsString>; 3],
        fingerprint: SkillsFingerprint,
        generation: u64,
    ) -> Arc<SkillSlashCommandSnapshot> {
        let snapshot = Arc::new(installed_skill_slash_command_snapshot(config));
        let entry = CacheEntry {
            key: CacheKey::from_config(config, guard_env),
            fingerprint,
            snapshot: Arc::clone(&snapshot),
        };
        self.store
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .store(self.max_entries, generation, entry);
        snapshot
    }

    fn get_with(
        &self,
        config: &SkillCommandResolverConfig,
        guard_env: [Option<OsString>; 3],
        now: SystemTime,
    ) -> Arc<SkillSlashCommandSnapshot> {
        let fingerprint = capture_fingerprint(&config.roots, now);
        let generation = {
            let store = self.store.read().unwrap_or_else(PoisonError::into_inner);
            if let Some(hit) = store.lookup(config, &guard_env, &fingerprint) {
                return hit;
            }
            store.generation
        };
        self.scan_and_store(config, guard_env, fingerprint, generation)
    }

    fn reload_with(
        &self,
        config: &SkillCommandResolverConfig,
        guard_env: [Option<OsString>; 3],
        now: SystemTime,
    ) -> Arc<SkillSlashCommandSnapshot> {
        let generation = self
            .store
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .invalidate_roots(&config.roots);
        let fingerprint = capture_fingerprint(&config.roots, now);
        self.scan_and_store(config, guard_env, fingerprint, generation)
    }
}

fn is_racy(modified: Option<SystemTime>, now: SystemTime) -> bool {
    let Some(mtime) = modified else {
        return true;
    };
    match now.duration_since(mtime) {
        Ok(elapsed) => elapsed < RACY_SETTLE_WINDOW,
        Err(_) => true,
    }
}

fn sha256_file(path: &Path) -> Option<[u8; 32]> {
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher).ok()?;
    Some(hasher.finalize().into())
}

fn stamp_file(
    path: &Path,
    meta: &Metadata,
    now: SystemTime,
    max_hash_bytes: Option<u64>,
) -> FileStamp {
    let is_file = meta.file_type().is_file();
    let len = meta.len();
    let modified = meta.modified().ok();
    let within_limit = max_hash_bytes.is_none_or(|limit| len <= limit);
    let content = if !is_file || !within_limit {
        ContentStamp::NotHashed
    } else if is_racy(modified, now) {
        sha256_file(path).map_or(ContentStamp::NotHashed, ContentStamp::Hashed)
    } else {
        ContentStamp::Settled
    };
    FileStamp {
        is_file,
        len,
        modified,
        platform: platform_meta(meta),
        content,
    }
}

fn should_skip_skill_scan_dir(dirname: &str) -> bool {
    dirname.starts_with('.')
        || matches!(
            dirname,
            "node_modules" | "site-packages" | "__pycache__" | "venv" | ".venv" | "target"
        )
}

fn fingerprint_lock(root: &Path, now: SystemTime) -> Option<FileStamp> {
    let lock_path = root.join(".hub").join("lock.json");
    let meta = fs::symlink_metadata(&lock_path).ok()?;
    Some(stamp_file(
        &lock_path,
        &meta,
        now,
        Some(MAX_INSTALL_RECORD_BYTES as u64),
    ))
}

fn push_symlink_dir(
    parent: &Path,
    path: PathBuf,
    next_depth: usize,
    stack: &mut Vec<(PathBuf, usize, Option<PathBuf>)>,
) {
    let Ok(target) = fs::canonicalize(&path) else {
        return;
    };
    if !target.is_dir() {
        return;
    }
    if fs::canonicalize(parent)
        .ok()
        .is_some_and(|cur| cur.starts_with(&target))
    {
        return;
    }
    stack.push((path, next_depth, Some(target)));
}

fn push_child_dirs(
    current: &Path,
    depth: usize,
    inherited_canonical: Option<&Path>,
    stack: &mut Vec<(PathBuf, usize, Option<PathBuf>)>,
) {
    if depth >= MAX_WALK_DEPTH {
        return;
    }
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    let next_depth = depth + 1;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if should_skip_skill_scan_dir(name.to_str().unwrap_or_default()) {
            continue;
        }
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => stack.push((
                entry.path(),
                next_depth,
                inherited_canonical.map(Path::to_path_buf),
            )),
            Ok(ft) if ft.is_symlink() => push_symlink_dir(current, entry.path(), next_depth, stack),
            _ => {}
        }
    }
}

fn walk_skill_root(root: &Path, now: SystemTime) -> Vec<SkillEntryStamp> {
    let mut skills = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize, None)];
    let mut probe = PathBuf::new();
    while let Some((current, depth, canonical_dir)) = stack.pop() {
        probe.clear();
        probe.push(&current);
        probe.push("SKILL.md");
        if let Ok(meta) = fs::metadata(&probe) {
            skills.push(SkillEntryStamp {
                dir: current,
                canonical_dir,
                stamp: stamp_file(&probe, &meta, now, None),
            });
            continue;
        }
        push_child_dirs(&current, depth, canonical_dir.as_deref(), &mut stack);
    }
    skills.sort_unstable_by(|a, b| a.dir.cmp(&b.dir));
    skills
}

fn fingerprint_root(root: &Path, now: SystemTime) -> RootFingerprint {
    let Ok(meta) = fs::metadata(root) else {
        return RootFingerprint::Missing;
    };
    if !meta.is_dir() {
        return RootFingerprint::Missing;
    }
    RootFingerprint::Present {
        canonical: fs::canonicalize(root).ok(),
        lock: fingerprint_lock(root, now),
        skills: walk_skill_root(root, now),
    }
}

fn capture_fingerprint(roots: &[PathBuf], now: SystemTime) -> SkillsFingerprint {
    SkillsFingerprint {
        roots: roots
            .iter()
            .map(|root| fingerprint_root(root, now))
            .collect(),
    }
}
