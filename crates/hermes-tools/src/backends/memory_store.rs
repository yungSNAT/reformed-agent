//! Versioned, cross-process-locked traceable memory metadata store and scope separation
//! (`personal` vs `project`) with runtime-generated provenance and optimistic revisions.

use std::path::{Path, PathBuf};

use hermes_core::ToolError;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::memory::{ENTRY_DELIMITER, MEMORY_CHAR_LIMIT};
use super::memory_guard::scan_memory_content;
use super::memory_scope::{
    acquire_store_lock, ensure_private_project_memory_dir, hex_encode, read_regular_file_nofollow,
    write_private_atomic, ProvenanceKey, WorkspaceBinding, PROVENANCE_HMAC_VERSION,
};
use sha2::{Digest, Sha256};

const USER_CHAR_LIMIT: usize = 1375;
const META_SIDECAR_FILE: &str = "memory_meta.v1.json";
const META_SCHEMA_VERSION: u8 = 1;

pub use super::memory_types::{
    DeliveryOutcome, DeliveryRecord, MemoryContext, MemoryEntryMeta, MemoryFreshness,
    MemoryProvenance, MemoryScope, MemorySearchHit, MemorySelector, MemoryTrace,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct MetaSidecar {
    version: u8,
    pub(super) entries: Vec<MemoryEntryMeta>,
}

impl Default for MetaSidecar {
    fn default() -> Self {
        Self {
            version: META_SCHEMA_VERSION,
            entries: Vec::new(),
        }
    }
}

pub(super) fn resolve_scope_dir(
    personal_dir: &Path,
    workspace: Option<&WorkspaceBinding>,
    scope: MemoryScope,
    target: &str,
) -> Result<PathBuf, ToolError> {
    match scope {
        MemoryScope::Personal => Ok(personal_dir.to_path_buf()),
        MemoryScope::Project => {
            if target == "user" {
                return Err(ToolError::InvalidParams(
                    "target='user' is not permitted with scope='project'".into(),
                ));
            }
            let binding = workspace.ok_or_else(|| {
                ToolError::ExecutionFailed(
                    "Project-scoped memory requires an active bound workspace".into(),
                )
            })?;
            ensure_private_project_memory_dir(binding)
        }
    }
}

pub(super) fn target_file(dir: &Path, target: &str) -> Result<PathBuf, ToolError> {
    match target {
        "memory" => Ok(dir.join("MEMORY.md")),
        "user" => Ok(dir.join("USER.md")),
        other => Err(ToolError::InvalidParams(format!(
            "Invalid target '{other}'. Use 'memory' or 'user'."
        ))),
    }
}

fn char_limit(target: &str) -> usize {
    if target == "user" {
        USER_CHAR_LIMIT
    } else {
        MEMORY_CHAR_LIMIT
    }
}

fn content_hash(content: &str) -> String {
    hex_encode(&Sha256::digest(content.as_bytes()))
}

pub(super) fn read_entries(path: &Path) -> Result<Vec<String>, ToolError> {
    match read_regular_file_nofollow(path)? {
        Some(raw) => Ok(raw
            .split(ENTRY_DELIMITER)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()),
        None => Ok(Vec::new()),
    }
}

pub(super) fn load_sidecar(dir: &Path) -> Result<MetaSidecar, ToolError> {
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
            Ok(sidecar)
        }
        None => Ok(MetaSidecar::default()),
    }
}

/// Reconciles sidecar metadata against `entries` using `content_sha256` fingerprints so external
/// edits, reorders or interrupted writes never misattribute provenance to a different entry.
/// Returns `true` if any sidecar record was created, updated or removed.
pub(super) fn reconcile_sidecar(
    sidecar: &mut MetaSidecar,
    entries: &[String],
    scope: MemoryScope,
    target: &str,
) -> bool {
    let mut existing: Vec<MemoryEntryMeta> = Vec::new();
    let mut other_targets: Vec<MemoryEntryMeta> = Vec::new();
    for m in sidecar.entries.drain(..) {
        if m.target == target {
            existing.push(m);
        } else {
            other_targets.push(m);
        }
    }
    let mut changed = false;
    let mut matched = Vec::with_capacity(entries.len());
    for (idx, content) in entries.iter().enumerate() {
        let digest = content_hash(content);
        let found_pos = existing
            .iter()
            .position(|m| m.content_sha256.as_deref() == Some(digest.as_str()))
            .or_else(|| {
                existing
                    .iter()
                    .position(|m| m.content_sha256.is_none() && m.content_index == idx)
            });
        if let Some(pos) = found_pos {
            let mut m = existing.remove(pos);
            if m.content_index != idx || m.content_sha256.as_deref() != Some(digest.as_str()) {
                m.content_index = idx;
                m.content_sha256 = Some(digest);
                changed = true;
            }
            matched.push(m);
        } else {
            changed = true;
            matched.push(MemoryEntryMeta {
                entry_id: format!("mem_{}", uuid::Uuid::new_v4().simple()),
                revision: 1,
                scope,
                target: target.to_owned(),
                content_index: idx,
                content_sha256: Some(digest),
                provenance: None,
                freshness: MemoryFreshness::default(),
            });
        }
    }
    if !existing.is_empty() {
        changed = true;
    }
    sidecar.entries = other_targets;
    sidecar.entries.extend(matched);
    changed
}

fn build_provenance(
    personal_dir: &Path,
    ctx: Option<&MemoryContext>,
    workspace: Option<&WorkspaceBinding>,
) -> Result<Option<MemoryProvenance>, ToolError> {
    let Some(ctx) = ctx else {
        return Ok(None);
    };
    let key = ProvenanceKey::load_or_create(personal_dir)?;
    let excerpt_hmac = ctx
        .source_excerpt
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| key.hmac_sha256_hex(s.as_bytes()));
    Ok(Some(MemoryProvenance {
        session_id: ctx.session_id.clone(),
        turn_index: ctx.turn_index,
        recorded_at_unix_ms: ctx.recorded_at_unix_ms,
        workspace_id: ctx
            .workspace_id
            .clone()
            .or_else(|| workspace.map(|w| w.workspace_id().to_owned())),
        source_type: "agent_runtime".to_owned(),
        excerpt_hmac,
        hmac_version: PROVENANCE_HMAC_VERSION,
        key_id: key.key_id().to_owned(),
    }))
}

fn sidecar_json_err(err: serde_json::Error) -> ToolError {
    ToolError::ExecutionFailed(format!(
        "Failed to serialize memory sidecar metadata: {err}"
    ))
}

pub(super) fn persist_sidecar(dir: &Path, sidecar: &MetaSidecar) -> Result<(), ToolError> {
    let meta_bytes = serde_json::to_vec_pretty(sidecar).map_err(sidecar_json_err)?;
    write_private_atomic(&dir.join(META_SIDECAR_FILE), &meta_bytes)
}

fn persist_store(
    dir: &Path,
    target: &str,
    entries: &[String],
    sidecar: &MetaSidecar,
) -> Result<(), ToolError> {
    // Persist fingerprinted sidecar first so a crash before content publication leaves
    // existing content intact and reconciles cleanly by content_sha256 on next load.
    persist_sidecar(dir, sidecar)?;
    let file_path = target_file(dir, target)?;
    let rendered = entries.join(ENTRY_DELIMITER);
    write_private_atomic(&file_path, rendered.as_bytes())
}

/// Cross-process locked scoped `add` with runtime provenance and stable `entry_id`.
pub fn scoped_add(
    personal_dir: &Path,
    workspace: Option<&WorkspaceBinding>,
    scope: MemoryScope,
    target: &str,
    content: &str,
    ctx: Option<&MemoryContext>,
) -> Result<String, ToolError> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(ToolError::InvalidParams("Content cannot be empty.".into()));
    }
    scan_memory_content(trimmed)?;
    let dir = resolve_scope_dir(personal_dir, workspace, scope, target)?;
    let _lock = acquire_store_lock(&dir)?;
    let file_path = target_file(&dir, target)?;
    let mut entries = read_entries(&file_path)?;
    let mut sidecar = load_sidecar(&dir)?;
    let reconciled = reconcile_sidecar(&mut sidecar, &entries, scope, target);

    if let Some(pos) = entries.iter().position(|e| e == trimmed) {
        if reconciled {
            persist_sidecar(&dir, &sidecar)?;
        }
        let meta = sidecar
            .entries
            .iter()
            .find(|m| m.target == target && m.content_index == pos)
            .cloned();
        return Ok(json!({
            "success": true,
            "scope": scope.as_str(),
            "target": target,
            "entry_id": meta.as_ref().map(|m| m.entry_id.as_str()),
            "revision": meta.as_ref().map(|m| m.revision).unwrap_or(1),
            "message": "Entry already exists (no duplicate added).",
        })
        .to_string());
    }

    let next_len = if entries.is_empty() {
        trimmed.chars().count()
    } else {
        entries.join(ENTRY_DELIMITER).chars().count()
            + ENTRY_DELIMITER.chars().count()
            + trimmed.chars().count()
    };
    let limit = char_limit(target);
    if next_len > limit {
        return Err(ToolError::ExecutionFailed(format!(
            "Memory budget exceeded ({next_len}/{limit} chars) for scope '{}' target '{}'",
            scope.as_str(),
            target
        )));
    }

    let idx = entries.len();
    entries.push(trimmed.to_owned());
    let entry_id = format!("mem_{}", uuid::Uuid::new_v4().simple());
    let provenance = build_provenance(personal_dir, ctx, workspace)?;
    sidecar.entries.push(MemoryEntryMeta {
        entry_id: entry_id.clone(),
        revision: 1,
        scope,
        target: target.to_owned(),
        content_index: idx,
        content_sha256: Some(content_hash(trimmed)),
        provenance,
        freshness: MemoryFreshness::default(),
    });
    persist_store(&dir, target, &entries, &sidecar)?;

    Ok(json!({
        "success": true,
        "scope": scope.as_str(),
        "target": target,
        "entry_id": entry_id,
        "revision": 1,
        "message": "Entry added.",
    })
    .to_string())
}

fn find_entry_index(
    entries: &[String],
    sidecar: &MetaSidecar,
    target: &str,
    memory_id: Option<&str>,
    old_text: Option<&str>,
) -> Result<usize, ToolError> {
    if let Some(id) = memory_id.map(str::trim).filter(|s| !s.is_empty()) {
        return sidecar
            .entries
            .iter()
            .find(|m| m.target == target && m.entry_id == id)
            .map(|m| m.content_index)
            .ok_or_else(|| ToolError::ExecutionFailed(format!("Memory entry '{id}' not found.")));
    }
    let needle = old_text
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ToolError::InvalidParams("Missing 'old_text' or 'memory_id' parameter".into())
        })?;
    let matches: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| e.contains(needle))
        .map(|(i, _)| i)
        .collect();
    match matches.as_slice() {
        [] => Err(ToolError::ExecutionFailed(format!(
            "No entry matched '{needle}'."
        ))),
        [only] => Ok(*only),
        _ => Err(ToolError::ExecutionFailed(format!(
            "Multiple entries matched '{needle}'; supply memory_id or a more specific substring."
        ))),
    }
}

/// Cross-process locked scoped `replace` with optimistic `expected_revision` fencing.
pub fn scoped_replace(
    personal_dir: &Path,
    workspace: Option<&WorkspaceBinding>,
    scope: MemoryScope,
    target: &str,
    selector: &MemorySelector<'_>,
    new_content: &str,
    ctx: Option<&MemoryContext>,
) -> Result<String, ToolError> {
    let trimmed = new_content.trim();
    if trimmed.is_empty() {
        return Err(ToolError::InvalidParams("Content cannot be empty.".into()));
    }
    scan_memory_content(trimmed)?;
    let dir = resolve_scope_dir(personal_dir, workspace, scope, target)?;
    let _lock = acquire_store_lock(&dir)?;
    let file_path = target_file(&dir, target)?;
    let mut entries = read_entries(&file_path)?;
    let mut sidecar = load_sidecar(&dir)?;
    reconcile_sidecar(&mut sidecar, &entries, scope, target);

    let idx = find_entry_index(
        &entries,
        &sidecar,
        target,
        selector.memory_id,
        selector.old_text,
    )?;
    let meta = sidecar
        .entries
        .iter_mut()
        .find(|m| m.target == target && m.content_index == idx)
        .ok_or_else(|| ToolError::ExecutionFailed("Memory metadata missing for entry".into()))?;
    if let Some(expected) = selector.expected_revision {
        if meta.revision != expected {
            return Err(ToolError::ExecutionFailed(format!(
                "stale_revision: expected revision {expected}, current revision {}",
                meta.revision
            )));
        }
    }
    let prev = std::mem::replace(&mut entries[idx], trimmed.to_owned());
    let limit = char_limit(target);
    let total = entries.join(ENTRY_DELIMITER).chars().count();
    if total > limit {
        entries[idx] = prev;
        return Err(ToolError::ExecutionFailed(format!(
            "Memory budget exceeded ({total}/{limit} chars)"
        )));
    }
    meta.revision = meta.revision.saturating_add(1);
    meta.content_sha256 = Some(content_hash(trimmed));
    if let Some(prov) = build_provenance(personal_dir, ctx, workspace)? {
        meta.provenance = Some(prov);
    }
    let entry_id = meta.entry_id.clone();
    let revision = meta.revision;
    persist_store(&dir, target, &entries, &sidecar)?;

    Ok(json!({
        "success": true,
        "scope": scope.as_str(),
        "target": target,
        "entry_id": entry_id,
        "revision": revision,
        "message": "Entry replaced.",
    })
    .to_string())
}

/// Cross-process locked scoped `remove` with optimistic `expected_revision` fencing.
pub fn scoped_remove(
    personal_dir: &Path,
    workspace: Option<&WorkspaceBinding>,
    scope: MemoryScope,
    target: &str,
    selector: &MemorySelector<'_>,
) -> Result<String, ToolError> {
    let dir = resolve_scope_dir(personal_dir, workspace, scope, target)?;
    let _lock = acquire_store_lock(&dir)?;
    let file_path = target_file(&dir, target)?;
    let mut entries = read_entries(&file_path)?;
    let mut sidecar = load_sidecar(&dir)?;
    reconcile_sidecar(&mut sidecar, &entries, scope, target);

    let idx = find_entry_index(
        &entries,
        &sidecar,
        target,
        selector.memory_id,
        selector.old_text,
    )?;
    let meta = sidecar
        .entries
        .iter()
        .find(|m| m.target == target && m.content_index == idx)
        .ok_or_else(|| ToolError::ExecutionFailed("Memory metadata missing for entry".into()))?;
    if let Some(expected) = selector.expected_revision {
        if meta.revision != expected {
            return Err(ToolError::ExecutionFailed(format!(
                "stale_revision: expected revision {expected}, current revision {}",
                meta.revision
            )));
        }
    }
    let removed_id = meta.entry_id.clone();
    entries.remove(idx);
    sidecar
        .entries
        .retain(|m| !(m.target == target && m.content_index == idx));
    for m in &mut sidecar.entries {
        if m.target == target && m.content_index > idx {
            m.content_index -= 1;
        }
    }
    persist_store(&dir, target, &entries, &sidecar)?;

    Ok(json!({
        "success": true,
        "scope": scope.as_str(),
        "target": target,
        "entry_id": removed_id,
        "message": "Entry removed.",
    })
    .to_string())
}

/// Inspects safe provenance metadata for `memory_id` in `scope` without returning raw content
/// or conversation excerpts.
pub fn scoped_trace(
    personal_dir: &Path,
    workspace: Option<&WorkspaceBinding>,
    scope: MemoryScope,
    target: &str,
    memory_id: &str,
) -> Result<String, ToolError> {
    let id = memory_id.trim();
    if id.is_empty() {
        return Err(ToolError::InvalidParams(
            "Missing 'memory_id' parameter for trace action".into(),
        ));
    }
    let dir = resolve_scope_dir(personal_dir, workspace, scope, target)?;
    let _lock = acquire_store_lock(&dir)?;
    let file_path = target_file(&dir, target)?;
    let entries = read_entries(&file_path)?;
    let mut sidecar = load_sidecar(&dir)?;
    reconcile_sidecar(&mut sidecar, &entries, scope, target);

    let meta = sidecar
        .entries
        .iter()
        .find(|m| m.target == target && m.entry_id == id)
        .ok_or_else(|| ToolError::ExecutionFailed(format!("Memory entry '{id}' not found.")))?;

    let trace = MemoryTrace {
        entry_id: meta.entry_id.clone(),
        revision: meta.revision,
        scope: meta.scope,
        target: meta.target.clone(),
        provenance: meta.provenance.clone(),
        freshness: meta.freshness,
    };
    serde_json::to_string(&trace)
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to serialise trace: {e}")))
}

#[cfg(test)]
mod sidecar_error_tests {
    use super::sidecar_json_err;

    #[test]
    fn formats_sidecar_json_error() {
        let err = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
        assert!(sidecar_json_err(err)
            .to_string()
            .contains("Failed to serialize memory sidecar metadata"));
    }
}
