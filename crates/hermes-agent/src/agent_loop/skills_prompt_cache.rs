// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Filesystem-fingerprinted LRU cache for scanned skill commands used by
//! `AgentLoop::skills_system_prompt`.
//!
//! Avoids repeating full `SKILL.md` reads and `SkillGuard` security scans when
//! the skills directory, revocation lockfile, enabled/disabled filters, and
//! guard environment knobs have not changed. Includes a 2-second racy-mtime
//! guard that hashes file contents whenever an mtime is within the Windows/FS
//! timestamp granularity window.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::skill_orchestrator::SkillCommandInfo;

const MAX_CACHE_ENTRIES: usize = 16;
const MAX_WALK_DEPTH: usize = 32;
const RACY_MTIME_WINDOW: Duration = Duration::from_secs(2);
const MAX_RACY_HASH_BYTES: u64 = 4 * 1024 * 1024;
const IO_BUF_BYTES: usize = 64 * 1024;

pub(super) type ScannedSkillCommands = Arc<Vec<(String, SkillCommandInfo)>>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct SkillsScanKey {
    skills_dir: PathBuf,
    enabled: Vec<String>,
    disabled: Vec<String>,
    load_guard_mode: Option<String>,
    guard_mode: Option<String>,
    legacy_guard_mode: Option<String>,
    fs_digest: [u8; 32],
}

struct SkillsScanCacheEntry {
    key: SkillsScanKey,
    commands: ScannedSkillCommands,
}

#[derive(Default)]
struct SkillsScanCache {
    entries: VecDeque<SkillsScanCacheEntry>,
}

static SKILLS_SCAN_CACHE: OnceLock<Mutex<SkillsScanCache>> = OnceLock::new();

fn global_cache() -> &'static Mutex<SkillsScanCache> {
    SKILLS_SCAN_CACHE.get_or_init(|| Mutex::new(SkillsScanCache::default()))
}

struct SkillMdEntry {
    rel_path: PathBuf,
    full_path: PathBuf,
    is_symlink: bool,
    meta: Metadata,
}

fn is_skill_md_name(name: &OsStr) -> bool {
    #[cfg(windows)]
    {
        name.to_str()
            .is_some_and(|text| text.eq_ignore_ascii_case("SKILL.md"))
    }
    #[cfg(not(windows))]
    {
        name == OsStr::new("SKILL.md")
    }
}

fn is_hidden_name(name: &OsStr) -> bool {
    name.to_str().is_some_and(|text| text.starts_with('.'))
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

fn hash_path_bytes(hasher: &mut Sha256, path: &Path) {
    let text = path.to_string_lossy();
    let bytes = text.as_bytes();
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_optional_lockfile(
    hasher: &mut Sha256,
    skills_dir: &Path,
    now: SystemTime,
    io_buf: &mut [u8],
) -> Option<()> {
    let lock_path = skills_dir.join(".hub").join("lock.json");
    let Ok(meta) = fs::symlink_metadata(&lock_path) else {
        hasher.update([0u8]);
        return Some(());
    };
    let is_symlink = meta.file_type().is_symlink();
    hasher.update([1u8, u8::from(meta.is_file()), u8::from(is_symlink)]);
    hasher.update(meta.len().to_le_bytes());
    hasher.update(mtime_nanos(&meta).to_le_bytes());
    if !is_symlink && meta.is_file() && is_racy_mtime(&meta, now) {
        if meta.len() > MAX_RACY_HASH_BYTES {
            return None;
        }
        hash_file_contents(hasher, &lock_path, io_buf)?;
    }
    Some(())
}

fn record_skill_md_if_present(
    entry: &fs::DirEntry,
    rel: PathBuf,
    is_symlink: bool,
    out: &mut Vec<SkillMdEntry>,
) {
    let path = entry.path();
    let meta = if is_symlink {
        fs::metadata(&path).ok()
    } else {
        entry.metadata().ok()
    };
    if let Some(meta) = meta {
        out.push(SkillMdEntry {
            rel_path: rel,
            full_path: path,
            is_symlink,
            meta,
        });
    }
}

fn collect_skill_md_entries(
    dir: &Path,
    rel_prefix: &Path,
    depth: usize,
    visited_links: &mut HashSet<PathBuf>,
    out: &mut Vec<SkillMdEntry>,
) -> Option<()> {
    if depth > MAX_WALK_DEPTH {
        return None;
    }
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        if is_hidden_name(&name) {
            continue;
        }
        let file_type = entry.file_type().ok()?;
        let is_symlink = file_type.is_symlink();
        let rel = rel_prefix.join(&name);
        if depth > 0 && is_skill_md_name(&name) {
            record_skill_md_if_present(&entry, rel, is_symlink, out);
            continue;
        }
        let path = entry.path();
        let is_dir = if is_symlink {
            fs::metadata(&path).is_ok_and(|meta| meta.is_dir())
        } else {
            file_type.is_dir()
        };
        if is_dir {
            if is_symlink && !visited_links.insert(fs::canonicalize(&path).ok()?) {
                continue;
            }
            collect_skill_md_entries(&path, &rel, depth + 1, visited_links, out)?;
        }
    }
    Some(())
}

pub(super) fn compute_skills_fs_digest(skills_dir: &Path, now: SystemTime) -> Option<[u8; 32]> {
    let mut entries = Vec::new();
    let mut visited_links = HashSet::new();
    collect_skill_md_entries(
        skills_dir,
        Path::new(""),
        0,
        &mut visited_links,
        &mut entries,
    )?;
    entries.sort_by(|left, right| left.rel_path.cmp(&right.rel_path));

    let mut hasher = Sha256::new();
    let mut io_buf = vec![0u8; IO_BUF_BYTES];
    hash_optional_lockfile(&mut hasher, skills_dir, now, &mut io_buf)?;
    hasher.update((entries.len() as u64).to_le_bytes());

    for entry in entries {
        hash_path_bytes(&mut hasher, &entry.rel_path);
        hasher.update([u8::from(entry.meta.is_file()), u8::from(entry.is_symlink)]);
        hasher.update(entry.meta.len().to_le_bytes());
        hasher.update(mtime_nanos(&entry.meta).to_le_bytes());
        if entry.is_symlink {
            let target = fs::canonicalize(&entry.full_path).ok()?;
            hash_path_bytes(&mut hasher, &target);
        }
        if entry.meta.is_file() && is_racy_mtime(&entry.meta, now) {
            if entry.meta.len() > MAX_RACY_HASH_BYTES {
                return None;
            }
            hash_file_contents(&mut hasher, &entry.full_path, &mut io_buf)?;
        }
    }
    Some(hasher.finalize().into())
}

fn same_cache_slot(left: &SkillsScanKey, right: &SkillsScanKey) -> bool {
    left.skills_dir == right.skills_dir
        && left.enabled == right.enabled
        && left.disabled == right.disabled
        && left.load_guard_mode == right.load_guard_mode
        && left.guard_mode == right.guard_mode
        && left.legacy_guard_mode == right.legacy_guard_mode
}

impl SkillsScanCache {
    fn lookup(&mut self, key: &SkillsScanKey) -> Option<ScannedSkillCommands> {
        let pos = self.entries.iter().position(|entry| entry.key == *key)?;
        if pos > 0 {
            if let Some(entry) = self.entries.remove(pos) {
                self.entries.push_front(entry);
            }
        }
        Some(Arc::clone(&self.entries[0].commands))
    }

    fn insert(
        &mut self,
        key: SkillsScanKey,
        commands: ScannedSkillCommands,
    ) -> ScannedSkillCommands {
        self.entries
            .retain(|entry| !same_cache_slot(&entry.key, &key));
        self.entries.push_front(SkillsScanCacheEntry {
            key,
            commands: Arc::clone(&commands),
        });
        if self.entries.len() > MAX_CACHE_ENTRIES {
            self.entries.pop_back();
        }
        commands
    }
}

pub(super) fn cached_scan_skill_commands<F>(
    skills_dir: &Path,
    enabled: &[String],
    disabled: &[String],
    scan_fn: F,
) -> ScannedSkillCommands
where
    F: FnOnce(&Path, &[String], &[String]) -> Vec<(String, SkillCommandInfo)>,
{
    if !skills_dir.exists() {
        return Arc::new(Vec::new());
    }
    let Some(fs_digest) = compute_skills_fs_digest(skills_dir, SystemTime::now()) else {
        return Arc::new(scan_fn(skills_dir, enabled, disabled));
    };
    let key = SkillsScanKey {
        skills_dir: skills_dir.to_path_buf(),
        enabled: enabled.to_vec(),
        disabled: disabled.to_vec(),
        load_guard_mode: std::env::var("HERMES_SKILL_LOAD_GUARD_MODE").ok(),
        guard_mode: std::env::var("HERMES_SKILL_GUARD_MODE").ok(),
        legacy_guard_mode: std::env::var("HERMES_GUARD_MODE").ok(),
        fs_digest,
    };
    {
        let mut cache = global_cache()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hit) = cache.lookup(&key) {
            return hit;
        }
    }
    let scanned = Arc::new(scan_fn(skills_dir, enabled, disabled));
    let mut cache = global_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.insert(key, scanned)
}
