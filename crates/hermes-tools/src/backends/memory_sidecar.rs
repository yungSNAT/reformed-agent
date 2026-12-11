//! Sidecar loading, validation, deterministic provisional IDs, crash-safe two-phase
//! persistence, and content-fingerprint reconciliation for `memory_meta.v1.json`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use hermes_core::ToolError;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::super::memory::ENTRY_DELIMITER;
use super::super::memory_scope::{hex_encode, read_regular_file_nofollow, write_private_atomic};
use super::super::memory_types::{MemoryEntryMeta, MemoryFreshness, MemoryScope};
use super::target_file;

const META_SIDECAR_FILE: &str = "memory_meta.v1.json";
const META_SCHEMA_VERSION: u8 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(in crate::backends) struct MetaSidecar {
    version: u8,
    pub(in crate::backends) entries: Vec<MemoryEntryMeta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::backends) recovery: Vec<MemoryEntryMeta>,
}

impl Default for MetaSidecar {
    fn default() -> Self {
        Self {
            version: META_SCHEMA_VERSION,
            entries: Vec::new(),
            recovery: Vec::new(),
        }
    }
}

pub(super) fn content_hash(content: &str) -> String {
    hex_encode(&Sha256::digest(content.as_bytes()))
}

fn provisional_entry_id(
    dir: &Path,
    scope: MemoryScope,
    target: &str,
    digest: &str,
    occurrence: usize,
) -> String {
    let canonical = std::fs::canonicalize(dir).ok();
    let store = canonical.as_deref().unwrap_or(dir).to_string_lossy();
    let mut hasher = Sha256::new();
    hasher.update(b"hermes-provisional-memory-id-v1\0");
    hasher.update(store.as_bytes());
    hasher.update(b"\0");
    hasher.update(scope.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(target.as_bytes());
    hasher.update(b"\0");
    hasher.update(digest.as_bytes());
    hasher.update(b"\0");
    hasher.update(occurrence.to_le_bytes());
    let hash = hasher.finalize();
    format!("mem_{}", hex_encode(&hash[..16]))
}

fn validate_sidecar_entries(
    entries: &[MemoryEntryMeta],
    expected_scope: MemoryScope,
    path: &Path,
) -> Result<(), ToolError> {
    let mut seen: HashSet<(&str, &str)> = HashSet::with_capacity(entries.len());
    for entry in entries {
        if entry.scope != expected_scope {
            return Err(ToolError::ExecutionFailed(format!(
                "Corrupt memory metadata '{}': entry '{}' has scope '{}' in '{}' store",
                path.display(),
                entry.entry_id,
                entry.scope.as_str(),
                expected_scope.as_str()
            )));
        }
        if !seen.insert((entry.target.as_str(), entry.entry_id.as_str())) {
            return Err(ToolError::ExecutionFailed(format!(
                "Corrupt memory metadata '{}': duplicate entry_id '{}' for target '{}'",
                path.display(),
                entry.entry_id,
                entry.target
            )));
        }
    }
    Ok(())
}

pub(in crate::backends) fn load_sidecar(
    dir: &Path,
    expected_scope: MemoryScope,
) -> Result<MetaSidecar, ToolError> {
    let path = dir.join(META_SIDECAR_FILE);
    match read_regular_file_nofollow(&path)? {
        Some(raw) => {
            let sidecar: MetaSidecar = serde_json::from_str(&raw).map_err(|e| {
                ToolError::ExecutionFailed(format!(
                    "Corrupt memory metadata '{}': {e}",
                    path.display()
                ))
            })?;
            if sidecar.version != META_SCHEMA_VERSION {
                return Err(ToolError::ExecutionFailed(format!(
                    "Unsupported memory metadata schema version {} in '{}' (expected {META_SCHEMA_VERSION})",
                    sidecar.version,
                    path.display()
                )));
            }
            validate_sidecar_entries(&sidecar.entries, expected_scope, &path)?;
            validate_sidecar_entries(&sidecar.recovery, expected_scope, &path)?;
            Ok(sidecar)
        }
        None => Ok(MetaSidecar::default()),
    }
}

fn digests_match_pool_exact(digests: &[String], pool: &[MemoryEntryMeta]) -> bool {
    if digests.len() != pool.len() {
        return false;
    }
    let mut used = vec![false; pool.len()];
    for digest in digests {
        let Some(pos) = pool.iter().enumerate().position(|(i, meta)| {
            !used[i] && meta.content_sha256.as_deref() == Some(digest.as_str())
        }) else {
            return false;
        };
        used[pos] = true;
    }
    true
}

fn select_reconcile_pool(
    existing: Vec<MemoryEntryMeta>,
    recovery: Vec<MemoryEntryMeta>,
    digests: &[String],
) -> (Vec<MemoryEntryMeta>, bool) {
    if recovery.is_empty() {
        return (existing, false);
    }
    if digests_match_pool_exact(digests, &existing) {
        return (existing, true);
    }
    let mut merged = recovery;
    for meta in existing {
        if !merged.iter().any(|m| m.entry_id == meta.entry_id) {
            merged.push(meta);
        }
    }
    (merged, true)
}

fn take_matching_meta(
    existing: &mut Vec<MemoryEntryMeta>,
    idx: usize,
    digest: &str,
) -> Option<MemoryEntryMeta> {
    let pos = existing
        .iter()
        .position(|m| m.content_sha256.as_deref() == Some(digest))
        .or_else(|| {
            existing
                .iter()
                .position(|m| m.content_sha256.is_none() && m.content_index == idx)
        })?;
    Some(existing.remove(pos))
}

fn partition_by_target(
    items: &mut Vec<MemoryEntryMeta>,
    target: &str,
) -> (Vec<MemoryEntryMeta>, Vec<MemoryEntryMeta>) {
    let mut matching = Vec::new();
    let mut others = Vec::new();
    for item in items.drain(..) {
        if item.target == target {
            matching.push(item);
        } else {
            others.push(item);
        }
    }
    (matching, others)
}

fn make_provisional_meta(
    dir: &Path,
    scope: MemoryScope,
    target: &str,
    digest: &str,
    idx: usize,
    occurrence: usize,
) -> MemoryEntryMeta {
    MemoryEntryMeta {
        entry_id: provisional_entry_id(dir, scope, target, digest, occurrence),
        revision: 1,
        scope,
        target: target.to_owned(),
        content_index: idx,
        content_sha256: Some(digest.to_owned()),
        provenance: None,
        freshness: MemoryFreshness::default(),
    }
}

/// Reconciles sidecar metadata against `entries` using `content_sha256` fingerprints,
/// recovering prior metadata if a previous mutation was interrupted before Markdown
/// publication, and assigning deterministic provisional IDs when sidecar metadata is absent.
/// Returns `true` if any sidecar record was created, updated, recovered or removed.
pub(in crate::backends) fn reconcile_sidecar(
    dir: &Path,
    sidecar: &mut MetaSidecar,
    entries: &[String],
    scope: MemoryScope,
    target: &str,
) -> bool {
    let (raw_existing, other_targets) = partition_by_target(&mut sidecar.entries, target);
    let (target_recovery, other_recovery) = partition_by_target(&mut sidecar.recovery, target);
    let digests: Vec<String> = entries.iter().map(|c| content_hash(c)).collect();
    let (mut existing, mut changed) =
        select_reconcile_pool(raw_existing, target_recovery, &digests);
    let mut seen_digests: HashMap<&str, usize> = HashMap::with_capacity(digests.len());
    let mut matched = Vec::with_capacity(entries.len());

    for (idx, digest) in digests.iter().enumerate() {
        let occurrence = *seen_digests
            .entry(digest.as_str())
            .and_modify(|n| *n += 1)
            .or_insert(0);
        if let Some(mut meta) = take_matching_meta(&mut existing, idx, digest) {
            if meta.content_index != idx || meta.content_sha256.as_deref() != Some(digest.as_str())
            {
                meta.content_index = idx;
                meta.content_sha256 = Some(digest.clone());
                changed = true;
            }
            matched.push(meta);
        } else {
            changed = true;
            matched.push(make_provisional_meta(
                dir, scope, target, digest, idx, occurrence,
            ));
        }
    }
    changed |= !existing.is_empty();
    sidecar.entries = other_targets;
    sidecar.entries.extend(matched);
    sidecar.recovery = other_recovery;
    changed
}

pub(super) fn target_entries_snapshot(sidecar: &MetaSidecar, target: &str) -> Vec<MemoryEntryMeta> {
    sidecar
        .entries
        .iter()
        .filter(|m| m.target == target)
        .cloned()
        .collect()
}

fn sidecar_json_err(err: serde_json::Error) -> ToolError {
    ToolError::ExecutionFailed(format!(
        "Failed to serialize memory sidecar metadata: {err}"
    ))
}

pub(in crate::backends) fn persist_sidecar(
    dir: &Path,
    sidecar: &MetaSidecar,
) -> Result<(), ToolError> {
    let meta_bytes = serde_json::to_vec_pretty(sidecar).map_err(sidecar_json_err)?;
    write_private_atomic(&dir.join(META_SIDECAR_FILE), &meta_bytes)
}

pub(super) fn persist_store_with(
    dir: &Path,
    target: &str,
    entries: &[String],
    sidecar: &MetaSidecar,
    prior_target_meta: &[MemoryEntryMeta],
    write_content: impl FnOnce(&Path, &[u8]) -> Result<(), ToolError>,
) -> Result<(), ToolError> {
    let mut prepared = sidecar.clone();
    prepared.recovery.retain(|m| m.target != target);
    prepared.recovery.extend(prior_target_meta.iter().cloned());
    persist_sidecar(dir, &prepared)?;
    let file_path = target_file(dir, target)?;
    let rendered = entries.join(ENTRY_DELIMITER);
    write_content(&file_path, rendered.as_bytes())?;
    persist_sidecar(dir, sidecar)
}

pub(super) fn persist_store(
    dir: &Path,
    target: &str,
    entries: &[String],
    sidecar: &MetaSidecar,
    prior_target_meta: &[MemoryEntryMeta],
) -> Result<(), ToolError> {
    persist_store_with(
        dir,
        target,
        entries,
        sidecar,
        prior_target_meta,
        write_private_atomic,
    )
}

#[cfg(test)]
#[path = "memory_sidecar_tests.rs"]
mod tests;
