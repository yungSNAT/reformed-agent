// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Signed provider catalogue cache: bounded no-follow reads and constant-time HMAC checks.

use super::*;

pub(super) const PROVIDER_CATALOG_CACHE_ALGORITHM: &str = "hmac-sha256";
const MAX_PROVENANCE_KEY_BYTES: usize = 4 * 1024;
const MAX_CATALOG_CACHE_BYTES: usize = 4 * 1024 * 1024;
const MAX_CATALOG_SIGNATURE_BYTES: usize = 16 * 1024;

pub(in crate::model_switch) fn persist_catalog_cache_record<
    R: serde::Serialize,
    S: serde::Serialize,
>(
    cache_path: &std::path::Path,
    sig_path: &std::path::Path,
    record: &R,
    signer: impl FnOnce(&[u8]) -> Option<S>,
) -> bool {
    let Ok(payload_bytes) = serde_json::to_vec_pretty(record) else {
        return false;
    };
    if payload_bytes.len() > MAX_CATALOG_CACHE_BYTES {
        return false;
    }
    let Some(signature) = signer(&payload_bytes) else {
        return false;
    };
    let Ok(sig_bytes) = serde_json::to_vec_pretty(&signature) else {
        return false;
    };
    if sig_bytes.len() > MAX_CATALOG_SIGNATURE_BYTES {
        return false;
    }
    if let Some(parent) = cache_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    write_by_rename(cache_path, &payload_bytes) && write_by_rename(sig_path, &sig_bytes)
}

pub(in crate::model_switch) fn ensure_provenance_key() -> Option<Vec<u8>> {
    if let Ok(raw) = std::env::var("HERMES_PROVENANCE_SIGNING_KEY") {
        if let Some(key) = parse_hex_key(&raw) {
            return Some(key);
        }
    }
    let key_path = hermes_config::hermes_home()
        .join("auth")
        .join("provenance.key");
    match crate::fs_bounded::read_regular_file_bounded_utf8(&key_path, MAX_PROVENANCE_KEY_BYTES) {
        Ok(raw) => {
            if let Some(key) = parse_hex_key(&raw) {
                return Some(key);
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }

    let mut key = [0u8; 32];
    rand::fill(&mut key[..]);
    let encoded = hex::encode(key);
    hermes_config::atomic_write_owner_only(&key_path, format!("{encoded}\n").as_bytes())
        .is_ok()
        .then(|| key.to_vec())
}

fn verify_cache_payload(bytes: &[u8], signature: &ProviderCatalogCacheSignature) -> Option<bool> {
    if signature.version != PROVIDER_CATALOG_CACHE_VERSION
        || signature.algorithm != PROVIDER_CATALOG_CACHE_ALGORITHM
    {
        return Some(false);
    }
    let key = ensure_provenance_key()?;
    let payload_sha = hex::encode(Sha256::digest(bytes));
    if payload_sha != signature.payload_sha256 {
        return Some(false);
    }
    let Ok(sig_bytes) = hex::decode(&signature.signature_hex) else {
        return Some(false);
    };
    let mut mac = Hmac::<Sha256>::new_from_slice(&key).ok()?;
    mac.update(payload_sha.as_bytes());
    Some(mac.verify_slice(&sig_bytes).is_ok())
}

pub(super) fn read_catalog_cache_entry(
    provider: &str,
) -> Option<(CatalogCacheStatus, ProviderCatalogCacheRecord)> {
    let path = provider_catalog_cache_path(provider)?;
    let sig_path = provider_catalog_signature_path(provider)?;
    let payload_bytes =
        crate::fs_bounded::read_regular_file_bounded(&path, MAX_CATALOG_CACHE_BYTES).ok()?;
    let payload: ProviderCatalogCacheRecord = serde_json::from_slice(&payload_bytes).ok()?;
    let sig_raw =
        crate::fs_bounded::read_regular_file_bounded_utf8(&sig_path, MAX_CATALOG_SIGNATURE_BYTES)
            .ok()?;
    let signature: ProviderCatalogCacheSignature = serde_json::from_str(&sig_raw).ok()?;
    let verified = verify_cache_payload(&payload_bytes, &signature).unwrap_or(false);
    let age_secs = hermes_core::time::parse_rfc3339(&payload.generated_at)
        .map(|ts| Timestamp::now().duration_since(ts))
        .and_then(|delta| u64::try_from(delta.as_secs().max(0)).ok());
    Some((CatalogCacheStatus { verified, age_secs }, payload))
}

#[cfg(test)]
#[path = "catalog_cache_sec_tests.rs"]
mod catalog_cache_sec_tests;
