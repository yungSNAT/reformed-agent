//! Read-only scoped memory search and confirmed-delivery freshness tracking.
//!
//! Passive reads (`scoped_search`, `scoped_trace`) and failed delivery attempts
//! leave entry freshness unchanged. Only [`DeliveryOutcome::Confirmed`] advances
//! `delivery_count` and monotonically advances `last_delivered_at_unix_ms`.

use std::collections::HashSet;
use std::path::Path;

use hermes_core::ToolError;

use super::memory_scope::{acquire_store_lock, WorkspaceBinding};
use super::memory_store::{
    load_sidecar, persist_sidecar, read_entries, reconcile_sidecar, resolve_scope_dir, target_file,
};
use super::memory_types::{
    DeliveryOutcome, DeliveryRecord, MemoryEntryMeta, MemoryScope, MemorySearchHit,
};

fn unicode_case_fold(input: &str) -> String {
    let mut folded = String::with_capacity(input.len());
    for ch in input.chars() {
        for lower in ch.to_lowercase() {
            folded.push(if lower == '\u{03C2}' {
                '\u{03C3}'
            } else {
                lower
            });
        }
    }
    folded
}

/// Case-insensitive substring search across `(scope, target)` entries.
///
/// Strictly read-only: never mutates `freshness` or writes to disk.
pub fn scoped_search(
    personal_dir: &Path,
    workspace: Option<&WorkspaceBinding>,
    scope: MemoryScope,
    target: &str,
    query: &str,
) -> Result<Vec<MemorySearchHit>, ToolError> {
    let needle = unicode_case_fold(query.trim());
    if needle.is_empty() {
        return Err(ToolError::InvalidParams(
            "Search query cannot be empty.".into(),
        ));
    }
    let dir = resolve_scope_dir(personal_dir, workspace, scope, target)?;
    let _lock = acquire_store_lock(&dir)?;
    let file_path = target_file(&dir, target)?;
    let entries = read_entries(&file_path)?;
    let mut sidecar = load_sidecar(&dir, scope)?;
    reconcile_sidecar(&dir, &mut sidecar, &entries, scope, target);

    let mut hits = Vec::new();
    for meta in sidecar
        .entries
        .iter()
        .filter(|m| m.scope == scope && m.target == target)
    {
        if let Some(content) = entries
            .get(meta.content_index)
            .filter(|c| unicode_case_fold(c).contains(&needle))
        {
            hits.push(MemorySearchHit {
                entry_id: meta.entry_id.clone(),
                revision: meta.revision,
                scope: meta.scope,
                target: meta.target.clone(),
                content: content.clone(),
                freshness: meta.freshness,
            });
        }
    }
    Ok(hits)
}

fn apply_confirmed_delivery(
    entries: &mut [MemoryEntryMeta],
    scope: MemoryScope,
    target: &str,
    wanted: &HashSet<&str>,
    delivered_at: u64,
) -> usize {
    let mut updated = 0usize;
    for meta in entries
        .iter_mut()
        .filter(|m| m.scope == scope && m.target == target && wanted.contains(m.entry_id.as_str()))
    {
        meta.freshness.delivery_count = meta.freshness.delivery_count.saturating_add(1);
        let next_ts = meta
            .freshness
            .last_delivered_at_unix_ms
            .map_or(delivered_at, |prev| prev.max(delivered_at));
        meta.freshness.last_delivered_at_unix_ms = Some(next_ts);
        updated += 1;
    }
    updated
}

/// Records a memory delivery outcome for `record.entry_ids` within `(scope, target)`.
///
/// - [`DeliveryOutcome::Failed`] (or an empty `entry_ids` slice) is a strict no-op
///   that leaves freshness and the metadata sidecar untouched, returning `Ok(0)`.
/// - [`DeliveryOutcome::Confirmed`] increments `delivery_count` once per unique
///   active `entry_id` and monotonically advances `last_delivered_at_unix_ms`.
///   Unknown or previously removed `entry_ids` are ignored and never resurrected.
pub fn scoped_record_delivery(
    personal_dir: &Path,
    workspace: Option<&WorkspaceBinding>,
    scope: MemoryScope,
    target: &str,
    record: DeliveryRecord<'_>,
) -> Result<usize, ToolError> {
    let dir = resolve_scope_dir(personal_dir, workspace, scope, target)?;
    let file_path = target_file(&dir, target)?;
    let delivered_at = match record.outcome {
        DeliveryOutcome::Failed => return Ok(0),
        DeliveryOutcome::Confirmed {
            delivered_at_unix_ms,
        } => delivered_at_unix_ms,
    };
    let wanted: HashSet<&str> = record
        .entry_ids
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .collect();
    if wanted.is_empty() {
        return Ok(0);
    }

    let _lock = acquire_store_lock(&dir)?;
    let entries = read_entries(&file_path)?;
    let mut sidecar = load_sidecar(&dir, scope)?;
    reconcile_sidecar(&dir, &mut sidecar, &entries, scope, target);

    let updated =
        apply_confirmed_delivery(&mut sidecar.entries, scope, target, &wanted, delivered_at);
    if updated > 0 {
        persist_sidecar(&dir, &sidecar)?;
    }
    Ok(updated)
}
