//! Versioned, cross-process-locked traceable memory metadata store and scope separation
//! (`personal` vs `project`) with runtime-generated provenance and optimistic revisions.

use std::path::{Path, PathBuf};

use hermes_core::ToolError;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::memory::{ENTRY_DELIMITER, MEMORY_CHAR_LIMIT};
use super::memory_scope::{
    acquire_store_lock, ensure_private_project_memory_dir, write_private_atomic, ProvenanceKey,
    WorkspaceBinding, PROVENANCE_HMAC_VERSION,
};

const USER_CHAR_LIMIT: usize = 1375;
const META_SIDECAR_FILE: &str = "memory_meta.v1.json";
const META_SCHEMA_VERSION: u8 = 1;

/// Storage and authorization scope for a memory operation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    /// Profile-level memory under `HERMES_HOME/memories` (visible across workspaces).
    #[default]
    Personal,
    /// Workspace-bound memory under `<workspace>/.hermes/project-memory` (isolated per workspace).
    Project,
}

impl MemoryScope {
    pub fn parse(raw: Option<&str>) -> Result<Self, ToolError> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None | Some("personal") => Ok(Self::Personal),
            Some("project") => Ok(Self::Project),
            Some(other) => Err(ToolError::InvalidParams(format!(
                "Invalid 'scope' parameter '{}'. Use 'personal' or 'project'.",
                other
            ))),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Project => "project",
        }
    }
}

/// Trusted runtime context injected by the agent loop; never populated from model tool params.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryContext {
    pub session_id: String,
    pub turn_index: u64,
    pub workspace_id: Option<String>,
    pub recorded_at_unix_ms: u64,
    /// Optional raw source excerpt hashed via keyed HMAC-SHA-256 and never stored or returned.
    pub source_excerpt: Option<String>,
}

/// Provenance metadata recorded alongside a memory entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryProvenance {
    pub session_id: String,
    pub turn_index: u64,
    pub recorded_at_unix_ms: u64,
    pub workspace_id: Option<String>,
    pub source_type: String,
    pub excerpt_hmac: Option<String>,
    pub hmac_version: u8,
    pub key_id: String,
}

/// Metadata sidecar record for one memory entry (`entry_id` stays stable across revisions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntryMeta {
    pub entry_id: String,
    pub revision: u64,
    pub scope: MemoryScope,
    pub target: String,
    pub content_index: usize,
    pub provenance: Option<MemoryProvenance>,
}

/// Safe provenance trace returned by `action: "trace"` (never exposes content or raw excerpts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryTrace {
    pub entry_id: String,
    pub revision: u64,
    pub scope: MemoryScope,
    pub target: String,
    pub provenance: Option<MemoryProvenance>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MetaSidecar {
    version: u8,
    entries: Vec<MemoryEntryMeta>,
}

impl Default for MetaSidecar {
    fn default() -> Self {
        Self {
            version: META_SCHEMA_VERSION,
            entries: Vec::new(),
        }
    }
}

fn resolve_scope_dir(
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

fn target_file(dir: &Path, target: &str) -> Result<PathBuf, ToolError> {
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

fn read_entries(path: &Path) -> Result<Vec<String>, ToolError> {
    match std::fs::read_to_string(path) {
        Ok(raw) => Ok(raw
            .split(ENTRY_DELIMITER)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(ToolError::ExecutionFailed(format!(
            "Failed to read '{}': {e}",
            path.display()
        ))),
    }
}

fn load_sidecar(dir: &Path) -> Result<MetaSidecar, ToolError> {
    let path = dir.join(META_SIDECAR_FILE);
    match std::fs::read_to_string(&path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(|e| {
            ToolError::ExecutionFailed(format!("Corrupt memory metadata '{}': {e}", path.display()))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(MetaSidecar::default()),
        Err(e) => Err(ToolError::ExecutionFailed(format!(
            "Failed to read memory metadata '{}': {e}",
            path.display()
        ))),
    }
}

fn reconcile_sidecar(
    sidecar: &mut MetaSidecar,
    entries: &[String],
    scope: MemoryScope,
    target: &str,
) {
    // Drop metadata entries whose index is out of bounds for this target.
    sidecar
        .entries
        .retain(|m| m.target != target || m.content_index < entries.len());
    // Ensure every legacy or untagged entry has a stable entry_id (with provenance: None).
    for idx in 0..entries.len() {
        let exists = sidecar
            .entries
            .iter()
            .any(|m| m.target == target && m.content_index == idx);
        if !exists {
            sidecar.entries.push(MemoryEntryMeta {
                entry_id: format!("mem_{}", uuid::Uuid::new_v4().simple()),
                revision: 1,
                scope,
                target: target.to_owned(),
                content_index: idx,
                provenance: None,
            });
        }
    }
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

fn persist_store(
    dir: &Path,
    target: &str,
    entries: &[String],
    sidecar: &MetaSidecar,
) -> Result<(), ToolError> {
    let file_path = target_file(dir, target)?;
    let rendered = entries.join(ENTRY_DELIMITER);
    write_private_atomic(&file_path, rendered.as_bytes())?;
    let meta_bytes = serde_json::to_vec_pretty(sidecar).map_err(|e| {
        ToolError::ExecutionFailed(format!("Failed to serialise memory metadata: {e}"))
    })?;
    write_private_atomic(&dir.join(META_SIDECAR_FILE), &meta_bytes)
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
    let dir = resolve_scope_dir(personal_dir, workspace, scope, target)?;
    let _lock = acquire_store_lock(&dir)?;
    let file_path = target_file(&dir, target)?;
    let mut entries = read_entries(&file_path)?;
    let mut sidecar = load_sidecar(&dir)?;
    reconcile_sidecar(&mut sidecar, &entries, scope, target);

    if let Some(pos) = entries.iter().position(|e| e == trimmed) {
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
        provenance,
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

/// Selector and optimistic revision guard for scoped replace/remove operations.
#[derive(Debug, Clone, Default)]
pub struct MemorySelector<'a> {
    pub memory_id: Option<&'a str>,
    pub old_text: Option<&'a str>,
    pub expected_revision: Option<u64>,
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
    };
    serde_json::to_string(&trace)
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to serialise trace: {e}")))
}
