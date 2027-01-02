// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Real memory backend: read/write MEMORY.md and USER.md in ~/.hermes/

use async_trait::async_trait;
use serde_json::json;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::memory_freshness::{scoped_record_delivery, scoped_search};
use super::memory_guard::scan_memory_content as guard_scan_memory_content;
use super::memory_scope::{acquire_store_lock, WorkspaceBinding};
use super::memory_store::{
    scoped_add, scoped_remove, scoped_replace, scoped_trace, settle_pending_recovery_locked,
    DeliveryOutcome, DeliveryRecord, MemoryContext, MemoryScope, MemorySearchHit, MemorySelector,
};
use crate::tools::memory::MemoryBackend;
use hermes_core::ToolError;

/// Separates the entries of `MEMORY.md` and `USER.md`.
pub const ENTRY_DELIMITER: &str = "\n§\n";
/// Characters `MEMORY.md` may hold, delimiters included.
pub const MEMORY_CHAR_LIMIT: usize = 2200;
const USER_CHAR_LIMIT: usize = 1375;

mod io;

/// Memory text with LF line endings: an editor that saves CRLF would otherwise
/// hide every [`ENTRY_DELIMITER`] and turn the file into one entry.
fn with_lf_endings(raw: &str) -> String {
    raw.replace("\r\n", "\n")
}

/// The entries of a memory file, trimmed, without the blank ones.
pub(super) fn split_entries(raw: &str) -> Vec<String> {
    with_lf_endings(raw)
        .split(ENTRY_DELIMITER)
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Real memory backend that stores entries in `memories/MEMORY.md` and
/// `USER.md` under the home directory.
pub struct FileMemoryBackend {
    hermes_dir: std::path::PathBuf,
    workspace: Option<WorkspaceBinding>,
}

impl FileMemoryBackend {
    pub fn new() -> Self {
        Self {
            hermes_dir: hermes_config::hermes_home().join("memories"),
            workspace: None,
        }
    }

    pub fn with_dir(dir: std::path::PathBuf) -> Self {
        Self {
            hermes_dir: dir,
            workspace: None,
        }
    }

    pub fn with_workspace(dir: std::path::PathBuf, workspace: Option<WorkspaceBinding>) -> Self {
        Self {
            hermes_dir: dir,
            workspace,
        }
    }

    fn path_for(&self, target: &str) -> Result<std::path::PathBuf, ToolError> {
        match target {
            "memory" => Ok(self.hermes_dir.join("MEMORY.md")),
            "user" => Ok(self.hermes_dir.join("USER.md")),
            _ => Err(ToolError::InvalidParams(format!(
                "Invalid target '{}'. Use 'memory' or 'user'.",
                target
            ))),
        }
    }

    fn ensure_dir_sync(&self) -> Result<(), ToolError> {
        std::fs::create_dir_all(&self.hermes_dir).map_err(|e| {
            ToolError::ExecutionFailed(format!(
                "Failed to create {}: {}",
                self.hermes_dir.display(),
                e
            ))
        })
    }

    #[cfg(test)]
    async fn ensure_dir(&self) -> Result<(), ToolError> {
        self.ensure_dir_sync()
    }

    fn read_file_sync(&self, path: &std::path::Path) -> Result<String, ToolError> {
        io::read_memory_file_sync(path)
    }

    fn write_file_sync(&self, path: &std::path::Path, content: &str) -> Result<(), ToolError> {
        self.ensure_dir_sync()?;
        let target = io::resolve_checked_memory_target(path)?;
        hermes_config::atomic_write_bytes(&target, content.as_bytes()).map_err(|e| {
            ToolError::ExecutionFailed(format!(
                "Failed to write memory file '{}': {e}",
                path.display()
            ))
        })
    }

    #[cfg(test)]
    async fn write_file(&self, path: &std::path::Path, content: &str) -> Result<(), ToolError> {
        self.write_file_sync(path, content)
    }

    fn format_entries(entries: &[String]) -> String {
        entries.join(ENTRY_DELIMITER)
    }

    fn preview(text: &str) -> String {
        if text.chars().count() <= 80 {
            text.to_string()
        } else {
            let head: String = text.chars().take(80).collect();
            format!("{head}...")
        }
    }

    fn success_response(target: &str, entries: &[String], message: &str) -> String {
        let limit = if target == "user" {
            USER_CHAR_LIMIT
        } else {
            MEMORY_CHAR_LIMIT
        };
        let current = entries.join(ENTRY_DELIMITER).chars().count();
        let pct = (current * 100)
            .checked_div(limit)
            .map_or(0, |pct| pct.min(100));
        json!({
            "success": true,
            "target": target,
            "message": message,
            "entries": entries,
            "entry_count": entries.len(),
            "usage": format!("{pct}% - {current}/{limit} chars")
        })
        .to_string()
    }

    fn char_limit_for(target: &str) -> usize {
        if target == "user" {
            USER_CHAR_LIMIT
        } else {
            MEMORY_CHAR_LIMIT
        }
    }

    fn dedupe_entries(entries: Vec<String>) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for entry in entries {
            if seen.insert(entry.clone()) {
                out.push(entry);
            }
        }
        out
    }

    fn now_nanos() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    }

    fn backup_path_for(path: &Path) -> PathBuf {
        let mut name = path.as_os_str().to_os_string();
        name.push(format!(".bak.{}", Self::now_nanos()));
        PathBuf::from(name)
    }

    fn drift_error(path: &Path, bak_path: &Path) -> ToolError {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("memory");
        ToolError::ExecutionFailed(format!(
            "Refusing to write {name}: file on disk has content that would not round-trip through the memory tool, likely from a patch tool, shell append, manual edit, or concurrent session. A snapshot was saved to {}. Resolve the drift first as a clean §-delimited list of entries, then retry. This guard prevents silent data loss (issue #26045).",
            bak_path.display()
        ))
    }

    fn detect_external_drift_sync(
        &self,
        target: &str,
        path: &Path,
        raw: &str,
    ) -> Result<Option<PathBuf>, ToolError> {
        if raw.trim().is_empty() {
            return Ok(None);
        }

        let parsed = split_entries(raw);
        let roundtrip = Self::format_entries(&parsed);
        let max_entry_len = parsed
            .iter()
            .map(|entry| entry.chars().count())
            .max()
            .unwrap_or(0);
        let drift_detected = with_lf_endings(raw).trim() != roundtrip
            || max_entry_len > Self::char_limit_for(target);
        if !drift_detected {
            return Ok(None);
        }

        let bak_path = Self::backup_path_for(path);
        io::write_drift_backup_sync(path, &bak_path, raw)?;
        Ok(Some(bak_path))
    }

    #[cfg(test)]
    async fn detect_external_drift(
        &self,
        target: &str,
        path: &Path,
        raw: &str,
    ) -> Result<Option<PathBuf>, ToolError> {
        self.detect_external_drift_sync(target, path, raw)
    }

    fn read_entries_for_mutation(
        &self,
        target: &str,
        path: &Path,
        lock: &std::fs::File,
    ) -> Result<Vec<String>, ToolError> {
        settle_pending_recovery_locked(&self.hermes_dir, target, lock)?;
        let content = self.read_file_sync(path)?;
        if let Some(bak) = self.detect_external_drift_sync(target, path, &content)? {
            return Err(Self::drift_error(path, &bak));
        }
        Ok(Self::dedupe_entries(split_entries(&content)))
    }

    fn select_unique_match(entries: &[String], old_text: &str) -> Result<usize, ToolError> {
        let matches: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(idx, e)| e.contains(old_text).then_some(idx))
            .collect();
        if matches.is_empty() {
            return Err(ToolError::ExecutionFailed(format!(
                "No entry matched '{old_text}'."
            )));
        }
        if matches.len() > 1 {
            let distinct: HashSet<&str> = matches.iter().map(|&i| entries[i].as_str()).collect();
            if distinct.len() > 1 {
                let previews: Vec<String> = matches
                    .iter()
                    .map(|&i| Self::preview(&entries[i]))
                    .collect();
                return Err(ToolError::ExecutionFailed(format!(
                    "Multiple entries matched '{old_text}'. Be more specific. Matches: {}",
                    previews.join(" | ")
                )));
            }
        }
        Ok(matches[0])
    }

    /// Refuses content that must not reach the system prompt: invisible
    /// characters, injection or exfiltration patterns, credentials/secrets
    /// and recalled-memory echoes.
    pub fn scan_memory_content(content: &str) -> Result<(), ToolError> {
        guard_scan_memory_content(content)
    }

    /// Read-only case-insensitive substring search in `(scope, target)`.
    /// Never advances entry freshness.
    pub fn search_scoped(
        &self,
        scope: MemoryScope,
        target: &str,
        query: &str,
    ) -> Result<Vec<MemorySearchHit>, ToolError> {
        scoped_search(
            &self.hermes_dir,
            self.workspace.as_ref(),
            scope,
            target,
            query,
        )
    }

    /// Records a delivery outcome for `entry_ids` within `(scope, target)`.
    /// Only [`DeliveryOutcome::Confirmed`] advances freshness; [`DeliveryOutcome::Failed`]
    /// leaves freshness unchanged.
    pub fn record_delivery_scoped(
        &self,
        scope: MemoryScope,
        target: &str,
        entry_ids: &[&str],
        outcome: DeliveryOutcome,
    ) -> Result<usize, ToolError> {
        scoped_record_delivery(
            &self.hermes_dir,
            self.workspace.as_ref(),
            scope,
            target,
            DeliveryRecord { entry_ids, outcome },
        )
    }
}

impl Default for FileMemoryBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl MemoryBackend for FileMemoryBackend {
    async fn add(&self, target: &str, content: &str) -> Result<String, ToolError> {
        let path = self.path_for(target)?;
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err(ToolError::InvalidParams(
                "Content cannot be empty for action='add'.".to_string(),
            ));
        }
        Self::scan_memory_content(trimmed)?;

        let _store_lock = acquire_store_lock(&self.hermes_dir)?;
        let mut entries = self.read_entries_for_mutation(target, &path, &_store_lock)?;

        if entries.iter().any(|e| e == trimmed) {
            return Ok(Self::success_response(
                target,
                &entries,
                "Entry already exists (no duplicate added).",
            ));
        }

        let mut new_entries = entries.clone();
        new_entries.push(trimmed.to_string());
        let new_total = new_entries.join(ENTRY_DELIMITER).chars().count();
        let limit = Self::char_limit_for(target);
        if new_total > limit {
            let current = entries.join(ENTRY_DELIMITER).chars().count();
            return Err(ToolError::ExecutionFailed(format!(
                "Memory at {current}/{limit} chars. Adding this entry ({}) would exceed the limit.",
                trimmed.chars().count()
            )));
        }

        entries = new_entries;
        self.write_file_sync(&path, &Self::format_entries(&entries))?;
        drop(_store_lock);
        Ok(Self::success_response(target, &entries, "Entry added."))
    }

    async fn replace(
        &self,
        target: &str,
        old_text: &str,
        new_content: &str,
    ) -> Result<String, ToolError> {
        let path = self.path_for(target)?;
        let old_text = old_text.trim();
        let new_content = new_content.trim();
        if old_text.is_empty() {
            return Err(ToolError::InvalidParams(
                "old_text cannot be empty for action='replace'.".to_string(),
            ));
        }
        if new_content.is_empty() {
            return Err(ToolError::InvalidParams(
                "content cannot be empty for action='replace'.".to_string(),
            ));
        }
        Self::scan_memory_content(new_content)?;

        let _store_lock = acquire_store_lock(&self.hermes_dir)?;
        let mut entries = self.read_entries_for_mutation(target, &path, &_store_lock)?;
        let idx = Self::select_unique_match(&entries, old_text)?;
        let mut candidate = entries.clone();
        candidate[idx] = new_content.to_string();
        let new_total = candidate.join(ENTRY_DELIMITER).chars().count();
        let limit = Self::char_limit_for(target);
        if new_total > limit {
            return Err(ToolError::ExecutionFailed(format!(
                "Replacement would put memory at {new_total}/{limit} chars."
            )));
        }
        entries = candidate;
        self.write_file_sync(&path, &Self::format_entries(&entries))?;
        drop(_store_lock);
        Ok(Self::success_response(target, &entries, "Entry replaced."))
    }

    async fn remove(&self, target: &str, old_text: &str) -> Result<String, ToolError> {
        let path = self.path_for(target)?;
        let old_text = old_text.trim();
        if old_text.is_empty() {
            return Err(ToolError::InvalidParams(
                "old_text cannot be empty for action='remove'.".to_string(),
            ));
        }

        let _store_lock = acquire_store_lock(&self.hermes_dir)?;
        let mut entries = self.read_entries_for_mutation(target, &path, &_store_lock)?;
        let idx = Self::select_unique_match(&entries, old_text)?;
        entries.remove(idx);
        self.write_file_sync(&path, &Self::format_entries(&entries))?;
        drop(_store_lock);

        Ok(Self::success_response(target, &entries, "Entry removed."))
    }

    async fn add_scoped(
        &self,
        scope: MemoryScope,
        target: &str,
        content: &str,
        ctx: Option<&MemoryContext>,
    ) -> Result<String, ToolError> {
        scoped_add(
            &self.hermes_dir,
            self.workspace.as_ref(),
            scope,
            target,
            content,
            ctx,
        )
    }

    async fn replace_scoped(
        &self,
        scope: MemoryScope,
        target: &str,
        selector: &MemorySelector<'_>,
        new_content: &str,
        ctx: Option<&MemoryContext>,
    ) -> Result<String, ToolError> {
        scoped_replace(
            &self.hermes_dir,
            self.workspace.as_ref(),
            scope,
            target,
            selector,
            new_content,
            ctx,
        )
    }

    async fn remove_scoped(
        &self,
        scope: MemoryScope,
        target: &str,
        selector: &MemorySelector<'_>,
    ) -> Result<String, ToolError> {
        scoped_remove(
            &self.hermes_dir,
            self.workspace.as_ref(),
            scope,
            target,
            selector,
        )
    }

    async fn trace(
        &self,
        scope: MemoryScope,
        target: &str,
        memory_id: &str,
    ) -> Result<String, ToolError> {
        scoped_trace(
            &self.hermes_dir,
            self.workspace.as_ref(),
            scope,
            target,
            memory_id,
        )
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod security_tests;
