//! Durable atomic replay store scoped to `(profile, route)`.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// Minimum retention window for admitted authenticated request digests (seconds).
pub const REPLAY_TTL_SECS: i64 = 600;
/// Hard ceiling on retained entries to bound memory and disk usage (fail closed when full).
pub const MAX_REPLAY_ENTRIES: usize = 16_384;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ReplayFile {
    entries: HashMap<String, i64>,
}

/// Thread-safe, fail-closed replay cache with optional durable atomic file persistence.
pub struct WebhookReplayStore {
    path: Option<PathBuf>,
    max_entries: usize,
    state: Mutex<ReplayState>,
}

struct ReplayState {
    loaded: bool,
    entries: HashMap<String, i64>,
}

impl WebhookReplayStore {
    /// Creates a store persisted atomically at `path` (when `Some`) or in-memory (when `None`).
    pub fn new(path: Option<PathBuf>) -> Self {
        Self::with_capacity(path, MAX_REPLAY_ENTRIES)
    }

    pub fn with_capacity(path: Option<PathBuf>, max_entries: usize) -> Self {
        Self {
            path,
            max_entries: max_entries.max(1),
            state: Mutex::new(ReplayState {
                loaded: false,
                entries: HashMap::new(),
            }),
        }
    }

    /// Atomically checks whether `(profile, route, digest)` was already admitted within
    /// `REPLAY_TTL_SECS`, and if not, persists it before returning `Ok(true)`.
    /// Returns `Ok(false)` on replay, and `Err` on persistence failure or capacity exhaustion.
    pub fn check_and_record(
        &self,
        profile: &str,
        route: &str,
        digest: &str,
        now_secs: i64,
    ) -> io::Result<bool> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("replay store lock poisoned"))?;
        if !guard.loaded {
            if let Some(path) = self.path.as_deref() {
                guard.entries = load_file(path)?;
            }
            guard.loaded = true;
        }
        guard
            .entries
            .retain(|_, &mut seen_at| now_secs.saturating_sub(seen_at) <= REPLAY_TTL_SECS);
        let key = format!("{profile}\0{route}\0{digest}");
        if guard.entries.contains_key(&key) {
            return Ok(false);
        }
        if guard.entries.len() >= self.max_entries {
            return Err(io::Error::other("webhook replay store capacity exhausted"));
        }
        guard.entries.insert(key.clone(), now_secs);
        if let Some(path) = self.path.as_deref() {
            if let Err(err) = persist_atomic(path, &guard.entries) {
                guard.entries.remove(&key);
                return Err(err);
            }
        }
        Ok(true)
    }
}

fn load_file(path: &Path) -> io::Result<HashMap<String, i64>> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            let parsed: ReplayFile = serde_json::from_str(&contents)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            Ok(parsed.entries)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(err) => Err(err),
    }
}

fn persist_atomic(path: &Path, entries: &HashMap<String, i64>) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let payload = serde_json::to_vec(&ReplayFile {
        entries: entries.clone(),
    })
    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("replay"),
        uuid::Uuid::new_v4()
    );
    let tmp_path = path.with_file_name(tmp_name);
    let mut file = File::create(&tmp_path)?;
    file.write_all(&payload)?;
    file.sync_all()?;
    drop(file);
    #[cfg(windows)]
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp_path, path)
}
