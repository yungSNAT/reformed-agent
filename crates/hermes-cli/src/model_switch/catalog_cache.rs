// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::io::Write;
use std::path::PathBuf;

use hermes_core::AgentError;
use hmac::{Hmac, Mac};
use jiff::Timestamp;
use sha2::{Digest, Sha256};

pub(super) const PROVIDER_CATALOG_CACHE_VERSION: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCatalogEntry {
    pub provider: String,
    pub models: Vec<String>,
    pub total_models: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogCacheStatus {
    pub verified: bool,
    pub age_secs: Option<u64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct ProviderCatalogCacheRecord {
    pub(super) version: u32,
    pub(super) provider: String,
    pub(super) generated_at: String,
    pub(super) models: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct ProviderCatalogCacheSignature {
    version: u32,
    algorithm: String,
    key_id: String,
    payload_sha256: String,
    signature_hex: String,
    signed_at: String,
}

#[path = "catalog_verify.rs"]
mod catalog_verify;
#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
pub(super) use catalog_verify::{ensure_provenance_key, persist_catalog_cache_record};
#[cfg(not(all(test, any(coverage, feature = "coverage-gen"))))]
use catalog_verify::{ensure_provenance_key, persist_catalog_cache_record};
use catalog_verify::{read_catalog_cache_entry, PROVIDER_CATALOG_CACHE_ALGORITHM};

fn catalog_cache_ttl_secs() -> i64 {
    std::env::var("HERMES_PROVIDER_MODEL_CACHE_TTL_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|v| *v > 0)
        .unwrap_or(30 * 60)
}

fn provider_catalog_cache_dir() -> PathBuf {
    hermes_config::hermes_home()
        .join("cache")
        .join("provider-model-catalog")
}

/// The cache file stem for a provider, or `None` when the name could name a
/// file outside the cache folder or a Windows device (`con`, `nul.x`,
/// `com1`). Names come from `/model refresh`, `/model harness` and configured
/// provider keys; a name with no stem has no cache.
fn provider_catalog_cache_stem(provider: &str) -> Option<String> {
    let stem = provider.trim().to_ascii_lowercase();
    let plain = !stem.is_empty()
        && !stem.starts_with('.')
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    let base = stem.split('.').next().unwrap_or_default();
    let device = matches!(base, "con" | "prn" | "aux" | "nul")
        || (base.len() == 4
            && (base.starts_with("com") || base.starts_with("lpt"))
            && base.as_bytes()[3].is_ascii_digit());
    (plain && !device).then_some(stem)
}

pub(super) fn provider_catalog_cache_path(provider: &str) -> Option<PathBuf> {
    let stem = provider_catalog_cache_stem(provider)?;
    Some(provider_catalog_cache_dir().join(format!("{stem}.json")))
}

pub(super) fn provider_catalog_signature_path(provider: &str) -> Option<PathBuf> {
    let stem = provider_catalog_cache_stem(provider)?;
    Some(provider_catalog_cache_dir().join(format!("{stem}.sig.json")))
}

pub(super) fn parse_hex_key(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let decoded = hex::decode(trimmed).ok()?;
    if decoded.len() < 16 {
        return None;
    }
    Some(decoded)
}

fn cache_key_id(key: &[u8]) -> String {
    let digest = Sha256::digest(key);
    let hexed = hex::encode(digest);
    format!("k-{}", &hexed[..16])
}

pub(super) fn sign_cache_payload(bytes: &[u8]) -> Option<ProviderCatalogCacheSignature> {
    let key = ensure_provenance_key()?;
    let payload_sha = hex::encode(Sha256::digest(bytes));
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).ok()?;
    mac.update(payload_sha.as_bytes());
    let signature_hex = hex::encode(mac.finalize().into_bytes());
    Some(ProviderCatalogCacheSignature {
        version: PROVIDER_CATALOG_CACHE_VERSION,
        algorithm: PROVIDER_CATALOG_CACHE_ALGORITHM.to_string(),
        key_id: cache_key_id(&key),
        payload_sha256: payload_sha,
        signature_hex,
        signed_at: hermes_core::time::now_rfc3339(),
    })
}

fn provider_catalog_cache_status(provider: &str) -> Option<CatalogCacheStatus> {
    read_catalog_cache_entry(provider).map(|(status, _)| status)
}

pub fn cached_provider_catalog_status(provider: &str) -> Option<CatalogCacheStatus> {
    provider_catalog_cache_status(provider)
}

pub fn clear_provider_catalog_cache(provider: &str) -> Result<bool, AgentError> {
    let (Some(cache_path), Some(sig_path)) = (
        provider_catalog_cache_path(provider),
        provider_catalog_signature_path(provider),
    ) else {
        return Ok(false);
    };
    let mut removed = false;
    for path in [cache_path, sig_path] {
        match std::fs::remove_file(&path) {
            Ok(()) => removed = true,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(AgentError::Io(format!(
                    "Failed to clear provider catalog cache {}: {}",
                    path.display(),
                    err
                )));
            }
        }
    }
    Ok(removed)
}

pub(super) fn load_provider_catalog_cache(provider: &str) -> Option<Vec<String>> {
    let ttl = catalog_cache_ttl_secs();
    let (status, payload) = read_catalog_cache_entry(provider)?;
    if !status.verified {
        return None;
    }
    if status.age_secs.is_some_and(|age| age > ttl as u64) {
        return None;
    }
    if payload.version != PROVIDER_CATALOG_CACHE_VERSION {
        return None;
    }
    let normalized = provider.trim().to_ascii_lowercase();
    if payload.provider.trim().to_ascii_lowercase() != normalized {
        return None;
    }
    Some(payload.models)
}

pub(super) fn persist_provider_catalog_cache(provider: &str, models: &[String]) {
    let (Some(cache_path), Some(sig_path)) = (
        provider_catalog_cache_path(provider),
        provider_catalog_signature_path(provider),
    ) else {
        return;
    };
    let record = ProviderCatalogCacheRecord {
        version: PROVIDER_CATALOG_CACHE_VERSION,
        provider: provider.trim().to_ascii_lowercase(),
        generated_at: hermes_core::time::now_rfc3339(),
        models: models.to_vec(),
    };
    persist_catalog_cache_record(&cache_path, &sig_path, &record, sign_cache_payload);
}

/// Writes `bytes` to a new, randomly named owner-only file beside `path`,
/// then renames it over `path`, so no link planted in the folder is written
/// through. Returns whether `path` now holds `bytes`.
pub(super) fn write_by_rename(path: &std::path::Path, bytes: &[u8]) -> bool {
    let Some(dir) = path.parent() else {
        return false;
    };
    let Ok(mut file) = tempfile::NamedTempFile::new_in(dir) else {
        return false;
    };
    file.write_all(bytes).and_then(|()| file.flush()).is_ok() && file.persist(path).is_ok()
}
