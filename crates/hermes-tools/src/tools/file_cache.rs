// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Metadata- and environment-invalidated cache for `ReadSafetyGuard`: avoids
//! rebuilding profile/credential base tables on every `read_file` or search
//! call whilst reflecting env and directory mutations immediately.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use hermes_config::file_safety::{deny_key, resolve_path_chain, ReadSafetyGuard};

/// Files or directories modified within this window are verified by content or
/// entry digest so rapid same-tick, same-length edits never read stale cache.
pub(super) const FRESH_WINDOW: Duration = Duration::from_secs(2);

/// Nested parent directories under a Hermes home that can hold credential
/// files, credential directories, or the skills hub cache.
const NESTED_WATCH_SUBDIRS: [&str; 10] = [
    "skills",
    "cache",
    "runtime",
    "hindsight",
    "platforms",
    "platforms/whatsapp",
    "platforms/matrix",
    "whatsapp",
    "matrix",
    "weixin",
];

#[derive(Clone, PartialEq, Eq)]
pub(super) struct EntryMeta {
    pub(super) len: u64,
    pub(super) is_dir: bool,
    pub(super) is_symlink: bool,
    pub(super) modified: Option<SystemTime>,
    #[cfg(unix)]
    unix: (u64, u64, u32, i64, i64),
    #[cfg(windows)]
    win: (Option<SystemTime>, u32),
}

impl EntryMeta {
    pub(super) fn from_path(path: &Path) -> Option<Self> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        let ft = meta.file_type();
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt;
        Some(Self {
            len: meta.len(),
            is_dir: ft.is_dir(),
            is_symlink: ft.is_symlink(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            unix: (
                meta.dev(),
                meta.ino(),
                meta.mode(),
                meta.ctime(),
                meta.ctime_nsec(),
            ),
            #[cfg(windows)]
            win: (meta.created().ok(), meta.file_attributes()),
        })
    }
}

pub(super) fn is_fresh(modified: Option<SystemTime>, now: SystemTime) -> bool {
    modified.is_none_or(|m| now.duration_since(m).map_or(true, |age| age < FRESH_WINDOW))
}

const SAFETY_ENV_VARS: [&str; 7] = [
    "HERMES_HOME",
    "REFORMED_AGENT_HOME",
    "HERMES_AGENT_ULTRA_HOME",
    "HOME",
    "USERPROFILE",
    "COMPUTERNAME",
    "USERDNSDOMAIN",
];

#[derive(Clone, PartialEq, Eq)]
struct SafetyEnvKey {
    raw_vars: [Option<OsString>; 7],
    active_home: PathBuf,
    user_home: PathBuf,
    cwd: Option<PathBuf>,
    has_dollar: bool,
}

impl SafetyEnvKey {
    fn current() -> Self {
        let raw_vars = SAFETY_ENV_VARS.map(std::env::var_os);
        let has_dollar = raw_vars[..3]
            .iter()
            .flatten()
            .any(|v| v.as_encoded_bytes().contains(&b'$'));
        let active_home = hermes_config::paths::hermes_home();
        let user_home = hermes_config::paths::user_home_dir();
        let cwd = (active_home.is_relative() || user_home.is_relative())
            .then(|| std::env::current_dir().ok())
            .flatten();
        Self {
            raw_vars,
            active_home,
            user_home,
            cwd,
            has_dollar,
        }
    }

    fn matches_current(&self) -> bool {
        if self.has_dollar {
            return *self == Self::current();
        }
        for (var, expected) in SAFETY_ENV_VARS.iter().zip(&self.raw_vars) {
            if std::env::var_os(var) != *expected {
                return false;
            }
        }
        self.cwd.is_none() || std::env::current_dir().ok() == self.cwd
    }
}

fn is_agent_home_entry_name(name: &std::ffi::OsStr) -> bool {
    let lower = name.to_string_lossy().to_ascii_lowercase();
    lower == ".reformed-agent"
        || lower.starts_with(".hermes-")
        || lower.starts_with(".reformed-agent-")
}

fn fnv1a_update(mut state: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        state ^= u64::from(b);
        state = state.wrapping_mul(0x0000_0100_0000_01b3);
    }
    state
}

fn hash_dir_entry(entry: &std::fs::DirEntry, name: &std::ffi::OsStr) -> Option<u64> {
    let ft = entry.file_type().ok()?;
    let tag = if ft.is_symlink() {
        2u8
    } else {
        u8::from(ft.is_dir())
    };
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    h = fnv1a_update(h, name.as_encoded_bytes());
    h = fnv1a_update(h, &[0xff, tag]);
    if tag == 2 {
        if let Ok(link) = std::fs::read_link(entry.path()) {
            h = fnv1a_update(h, &[0xfe]);
            h = fnv1a_update(h, link.as_os_str().as_encoded_bytes());
        }
    }
    Some(h)
}

/// Order-independent zero-`Vec` digest over a directory's entries (names, types,
/// and symlink targets) used only for recently modified directories.
fn dir_entries_digest(dir: &Path, filter_agent_prefix: bool) -> Option<(u64, u64, u64)> {
    let (mut xor_acc, mut sum_acc, mut count) = (0u64, 0u64, 0u64);
    for entry in std::fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        if filter_agent_prefix && !is_agent_home_entry_name(&name) {
            continue;
        }
        let h = hash_dir_entry(&entry, &name)?;
        xor_acc ^= h;
        sum_acc = sum_acc.wrapping_add(h.rotate_left(17));
        count += 1;
    }
    Some((xor_acc, sum_acc, count))
}

struct WatchedDir {
    path: PathBuf,
    stamp: Option<EntryMeta>,
    fresh_digest: Option<(u64, u64, u64)>,
    filter_agent_prefix: bool,
}

impl WatchedDir {
    fn capture(path: PathBuf, filter_agent_prefix: bool, now: SystemTime) -> Self {
        let stamp = EntryMeta::from_path(&path);
        let fresh_digest = stamp
            .as_ref()
            .filter(|m| m.is_dir && is_fresh(m.modified, now))
            .and_then(|_| dir_entries_digest(&path, filter_agent_prefix));
        Self {
            path,
            stamp,
            fresh_digest,
            filter_agent_prefix,
        }
    }

    fn matches(&self, now: SystemTime) -> bool {
        let cur = EntryMeta::from_path(&self.path);
        if cur != self.stamp {
            return false;
        }
        match cur {
            Some(m) if m.is_dir && is_fresh(m.modified, now) => {
                self.fresh_digest.is_some()
                    && dir_entries_digest(&self.path, self.filter_agent_prefix) == self.fresh_digest
            }
            _ => true,
        }
    }
}

pub(crate) struct CachedReadSafety {
    pub(crate) guard: Arc<ReadSafetyGuard>,
    env_key: SafetyEnvKey,
    watched_dirs: Vec<WatchedDir>,
    protected_keys: Vec<String>,
    always_check_safety: bool,
}

impl CachedReadSafety {
    fn is_valid(&self, now: SystemTime) -> bool {
        self.env_key.matches_current() && self.watched_dirs.iter().all(|w| w.matches(now))
    }

    /// Returns whether `real_root` (a canonical directory or file path) can
    /// overlap any protected base tracked by `ReadSafetyGuard`.
    pub(crate) fn may_contain_protected_bases(&self, real_root: &Path) -> bool {
        if self.always_check_safety || is_root_or_pseudo_fs(real_root) {
            return true;
        }
        let sep = if cfg!(windows) { '\\' } else { '/' };
        let root_key = deny_key(
            real_root,
            cfg!(windows),
            cfg!(any(windows, target_os = "macos")),
        );
        let root_trimmed = root_key.trim_end_matches(sep);
        self.protected_keys.iter().any(|key| {
            let key_trimmed = key.trim_end_matches(sep);
            path_key_overlaps(root_trimmed, key_trimmed, sep)
        })
    }
}

fn is_root_or_pseudo_fs(real_root: &Path) -> bool {
    if real_root.parent().is_none() {
        return true;
    }
    #[cfg(unix)]
    {
        real_root.starts_with("/dev") || real_root.starts_with("/proc")
    }
    #[cfg(not(unix))]
    {
        false
    }
}

fn path_key_overlaps(a: &str, b: &str, sep: char) -> bool {
    a == b
        || a.strip_prefix(b).is_some_and(|rest| rest.starts_with(sep))
        || b.strip_prefix(a).is_some_and(|rest| rest.starts_with(sep))
}

fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.contains(&path) {
        list.push(path);
    }
}

fn push_deny_key(keys: &mut Vec<String>, path: &Path) {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| {
        resolve_path_chain(path)
            .pop()
            .unwrap_or_else(|| path.to_path_buf())
    });
    let key = deny_key(
        &resolved,
        cfg!(windows),
        cfg!(any(windows, target_os = "macos")),
    );
    if !keys.contains(&key) {
        keys.push(key);
    }
}

fn add_install_root_if_profile(home: &Path, homes: &mut Vec<PathBuf>) {
    if let Some(root) = home
        .parent()
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("profiles"))
        })
        .and_then(Path::parent)
    {
        push_unique_path(homes, root.to_path_buf());
    }
}

fn discover_homes_and_profile_dirs(
    active_home: &Path,
    user_home: &Path,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut base_homes = vec![active_home.to_path_buf()];
    add_install_root_if_profile(active_home, &mut base_homes);
    push_unique_path(&mut base_homes, user_home.join(".reformed-agent"));
    for entry in std::fs::read_dir(user_home).into_iter().flatten().flatten() {
        if is_agent_home_entry_name(&entry.file_name()) {
            push_unique_path(&mut base_homes, entry.path());
        }
    }
    let (mut all_homes, mut profile_dirs) = (base_homes.clone(), Vec::new());
    for home in &base_homes {
        let profiles = home.join("profiles");
        push_unique_path(&mut profile_dirs, profiles.clone());
        if let Ok(entries) = std::fs::read_dir(&profiles) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    push_unique_path(&mut all_homes, path);
                }
            }
        }
    }
    (all_homes, profile_dirs)
}

fn record_symlink_targets_in_dir(dir: &Path, keys: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
            push_deny_key(keys, &entry.path());
        }
    }
}

fn collect_watch_state(env_key: &SafetyEnvKey, now: SystemTime) -> (Vec<WatchedDir>, Vec<String>) {
    let (homes, profile_dirs) =
        discover_homes_and_profile_dirs(&env_key.active_home, &env_key.user_home);
    let (mut watched_dirs, mut watched_paths, mut protected_keys) =
        (Vec::new(), Vec::new(), Vec::new());
    let mut watch = |path: PathBuf, filter: bool| {
        if !watched_paths.contains(&path) {
            watched_paths.push(path.clone());
            watched_dirs.push(WatchedDir::capture(path, filter, now));
        }
    };
    watch(env_key.user_home.clone(), true);
    for profiles in profile_dirs {
        watch(profiles, false);
    }
    for home in homes {
        push_deny_key(&mut protected_keys, &home);
        record_symlink_targets_in_dir(&home, &mut protected_keys);
        watch(home.clone(), false);
        for rel in NESTED_WATCH_SUBDIRS {
            let sub = home.join(rel);
            if std::fs::symlink_metadata(&sub).is_ok() {
                push_deny_key(&mut protected_keys, &sub);
                record_symlink_targets_in_dir(&sub, &mut protected_keys);
                watch(sub, false);
            }
        }
    }
    (watched_dirs, protected_keys)
}

fn build_cached_read_safety(
    env_key: SafetyEnvKey,
    now: SystemTime,
) -> (Arc<CachedReadSafety>, bool) {
    let guard = Arc::new(ReadSafetyGuard::new());
    if guard.is_resolved_entry_blocked(Path::new("__hermes_guard_probe__"), true) {
        return (
            Arc::new(CachedReadSafety {
                guard,
                env_key,
                watched_dirs: Vec::new(),
                protected_keys: Vec::new(),
                always_check_safety: true,
            }),
            false,
        );
    }
    let (watched_dirs, protected_keys) = collect_watch_state(&env_key, now);
    (
        Arc::new(CachedReadSafety {
            guard,
            env_key,
            watched_dirs,
            protected_keys,
            always_check_safety: false,
        }),
        true,
    )
}

static SAFETY_CACHE: LazyLock<Mutex<Option<Arc<CachedReadSafety>>>> = LazyLock::new(Mutex::default);

pub(crate) fn cached_read_safety() -> Arc<CachedReadSafety> {
    let now = SystemTime::now();
    let existing = SAFETY_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some(cached) = existing.filter(|c| c.is_valid(now)) {
        return cached;
    }
    let env_key = SafetyEnvKey::current();
    let (entry, cacheable) = build_cached_read_safety(env_key, now);
    *SAFETY_CACHE.lock().unwrap_or_else(PoisonError::into_inner) =
        cacheable.then(|| Arc::clone(&entry));
    entry
}

#[cfg(test)]
#[path = "file_cache_tests.rs"]
mod tests;
