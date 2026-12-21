//! Cross-process persistent revocation list for dashboard basic-auth sessions.
//!
//! Stores `{ "<sid>": <expiry_unix_seconds> }` atomically under
//! `<hermes_home>/dashboard_auth/basic-revoked-sessions.json` with owner-only
//! permissions (`0o600` on Unix and owner-only DACL on Windows).

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use hermes_config::loader::atomic_write_owner_only;
use hermes_config::owner_only::create_dir_owner_only;
use hermes_core::sync::MutexExt;
use serde_json::Value;

pub(super) const REVOKED_RELATIVE_PATH: &str = "dashboard_auth/basic-revoked-sessions.json";

#[derive(Debug)]
pub(super) struct RevocationStore {
    path: PathBuf,
    entries: Mutex<BTreeMap<String, i64>>,
}

impl RevocationStore {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// Returns `true` when `sid` is empty (fail-closed) or currently revoked.
    pub(super) fn is_revoked(&self, sid: &str, now_unix: i64) -> bool {
        if sid.is_empty() {
            return true;
        }
        let mut guard = self.entries.lock_or_recover();
        merge_disk_entries(&self.path, &mut guard);
        guard.get(sid).copied().unwrap_or(0) > now_unix
    }

    /// Records `sid` as revoked until `expires_at` and persists best-effort atomically.
    pub(super) fn revoke(&self, sid: &str, expires_at: i64, now_unix: i64) {
        if sid.is_empty() {
            return;
        }
        let mut guard = self.entries.lock_or_recover();
        merge_disk_entries(&self.path, &mut guard);
        guard.retain(|_, exp| *exp > now_unix);
        guard.insert(sid.to_string(), expires_at);
        if let Err(err) = write_revoked_atomically(&self.path, &guard) {
            tracing::warn!(error = %err, "dashboard-auth-basic: failed to persist revoked session");
        }
    }
}

fn merge_disk_entries(path: &Path, entries: &mut BTreeMap<String, i64>) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    for (sid, value) in map {
        if let Some(exp) = value.as_i64() {
            entries
                .entry(sid)
                .and_modify(|existing| *existing = (*existing).max(exp))
                .or_insert(exp);
        }
    }
}

fn write_revoked_atomically(
    path: &Path,
    entries: &BTreeMap<String, i64>,
) -> Result<(), Box<dyn std::error::Error>> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "revocation path has no parent directory",
            )
        })?;
    create_dir_owner_only(parent)?;
    let bytes = serde_json::to_vec(entries).expect("revocation map is serializable");
    atomic_write_owner_only(path, &bytes)?;
    Ok(())
}
