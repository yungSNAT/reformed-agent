// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::{BTreeMap, HashMap};
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use sha2::{Digest, Sha256};

use super::{OAuthStoreCredential, UNSAVED_OAUTH_CREDENTIALS};

/// Deterministic provider list checked on each turn.
pub(super) const OAUTH_REFRESH_PROVIDERS: [&str; 5] =
    ["openai", "openai-codex", "nous", "qwen-oauth", "anthropic"];

/// Filesystem mtime safety window. When a store's mtime is younger than this,
/// the fast path verifies the file's SHA-256 digest before skipping a full
/// locked parse so same-tick external writes are never missed.
const RACY_MTIME_WINDOW: Duration = Duration::from_secs(2);
const MAX_CACHE_ENTRIES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    file_attributes: u32,
}

impl FileFingerprint {
    fn from_metadata(meta: &Metadata) -> Self {
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(windows)]
        let file_attributes = {
            use std::os::windows::fs::MetadataExt;
            meta.file_attributes()
        };
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            created: meta.created().ok(),
            #[cfg(unix)]
            dev,
            #[cfg(unix)]
            ino,
            #[cfg(windows)]
            file_attributes,
        }
    }

    fn is_settled(&self, now: SystemTime) -> bool {
        self.modified
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_some_and(|age| age >= RACY_MTIME_WINDOW)
    }
}

#[derive(Debug, Clone)]
pub(super) struct OAuthStoreSnapshot {
    fingerprint: FileFingerprint,
    content_sha256: [u8; 32],
}

#[derive(Debug, Clone)]
struct CachedOAuthFreshness {
    canonical_path: PathBuf,
    snapshot: OAuthStoreSnapshot,
    earliest_expiry: Option<Timestamp>,
}

static OAUTH_FRESHNESS_CACHE: Mutex<BTreeMap<PathBuf, CachedOAuthFreshness>> =
    Mutex::new(BTreeMap::new());

fn content_sha256_bytes(raw_bytes: &[u8]) -> [u8; 32] {
    let trimmed = raw_bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(raw_bytes);
    Sha256::digest(trimmed).into()
}

pub(super) fn snapshot_from_path_and_text(path: &Path, text: &str) -> Option<OAuthStoreSnapshot> {
    let meta = std::fs::metadata(path).ok()?;
    Some(OAuthStoreSnapshot {
        fingerprint: FileFingerprint::from_metadata(&meta),
        content_sha256: content_sha256_bytes(text.as_bytes()),
    })
}

fn has_unsaved_credentials_for(canonical_path: &Path) -> bool {
    UNSAVED_OAUTH_CREDENTIALS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keys()
        .any(|(store, _)| store == canonical_path)
}

fn earliest_refreshable_expiry(
    entries: &HashMap<String, OAuthStoreCredential>,
) -> Option<Timestamp> {
    OAUTH_REFRESH_PROVIDERS
        .iter()
        .filter_map(|key| entries.get(*key))
        .filter(|cred| cred.refresh_token.is_some())
        .filter_map(|cred| cred.expires_at)
        .min()
}

fn probe_store_fresh_or_missing_sync(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        OAUTH_FRESHNESS_CACHE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(path);
        return true;
    };
    let current_fp = FileFingerprint::from_metadata(&meta);
    let cached = OAUTH_FRESHNESS_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(path)
        .cloned();
    let Some(cached) = cached else {
        return false;
    };
    if has_unsaved_credentials_for(&cached.canonical_path)
        || cached.snapshot.fingerprint != current_fp
        || cached
            .earliest_expiry
            .is_some_and(|exp| exp <= Timestamp::now())
    {
        return false;
    }
    if current_fp.is_settled(SystemTime::now()) {
        return true;
    }
    std::fs::read(path)
        .ok()
        .is_some_and(|bytes| content_sha256_bytes(&bytes) == cached.snapshot.content_sha256)
}

/// Fast-path check before taking the OAuth store file lock or parsing JSON.
/// Runs filesystem checks inside `spawn_blocking` so async workers never block.
pub(super) async fn is_store_fresh_or_missing(path: PathBuf) -> bool {
    tokio::task::spawn_blocking(move || probe_store_fresh_or_missing_sync(&path))
        .await
        .unwrap_or(false)
}

pub(super) fn record_freshness(
    tokens_path: &Path,
    canonical_path: &Path,
    snapshot: OAuthStoreSnapshot,
    entries: &HashMap<String, OAuthStoreCredential>,
) {
    if has_unsaved_credentials_for(canonical_path) {
        return;
    }
    let earliest_expiry = earliest_refreshable_expiry(entries);
    if earliest_expiry.is_some_and(|exp| exp <= Timestamp::now()) {
        return;
    }
    insert_freshness_entry(
        tokens_path,
        CachedOAuthFreshness {
            canonical_path: canonical_path.to_path_buf(),
            snapshot,
            earliest_expiry,
        },
    );
}

fn insert_freshness_entry(tokens_path: &Path, entry: CachedOAuthFreshness) {
    let mut cache = OAUTH_FRESHNESS_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if cache.len() >= MAX_CACHE_ENTRIES && !cache.contains_key(tokens_path) {
        cache.clear();
    }
    cache.insert(tokens_path.to_path_buf(), entry);
}

pub(super) fn invalidate_canonical_path(canonical_path: &Path) {
    OAUTH_FRESHNESS_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|key, entry| key != canonical_path && entry.canonical_path != canonical_path);
}

#[cfg(test)]
pub(super) fn cache_contains(path: &Path) -> bool {
    OAUTH_FRESHNESS_CACHE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .contains_key(path)
}

#[cfg(test)]
pub(super) fn fill_cache_to_capacity_for_test(prefix: &Path) {
    let dummy_snap = OAuthStoreSnapshot {
        fingerprint: FileFingerprint {
            len: 0,
            modified: None,
            created: None,
            #[cfg(unix)]
            dev: 0,
            #[cfg(unix)]
            ino: 0,
            #[cfg(windows)]
            file_attributes: 0,
        },
        content_sha256: [0; 32],
    };
    for i in 0..MAX_CACHE_ENTRIES {
        let p = prefix.join(format!("dummy-{i}.json"));
        insert_freshness_entry(
            &p,
            CachedOAuthFreshness {
                canonical_path: p.clone(),
                snapshot: dummy_snap.clone(),
                earliest_expiry: None,
            },
        );
    }
}
