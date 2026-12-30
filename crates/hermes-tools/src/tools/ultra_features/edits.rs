// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

use crate::backends::memory_scope::{
    read_regular_bytes_nofollow_bounded, read_regular_string_nofollow_bounded,
};

const MAX_EDIT_FILE_BYTES: usize = 16 << 20;
const MAX_TRANSACTION_BYTES: usize = 2 << 20;

/// Held from reading a transaction's status until the final one is saved, so that no
/// transaction is settled twice. It covers all of them, as a transaction may name any file,
/// another transaction's included, and a lock per file could then wait on itself.
static TRANSACTION_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn read_edit_text(path: &Path, context: &'static str) -> Result<String, ToolError> {
    HostReadGuard::new().check(path)?;
    read_regular_string_nofollow_bounded(path, MAX_EDIT_FILE_BYTES)
        .map_err(|e| ToolError::ExecutionFailed(format!("{context}: {e}")))?
        .ok_or_else(|| ToolError::ExecutionFailed(format!("{context}: file not found")))
}

fn write_no_follow(path: &Path, bytes: &[u8], context: &'static str) -> Result<(), ToolError> {
    hermes_config::atomic_write_bytes_no_follow(path, bytes, None)
        .map_err(|e| ToolError::ExecutionFailed(format!("{context}: {e}")))
}

pub(super) async fn hash_edit(params: Value) -> Result<String, ToolError> {
    let path = clean_path(PathBuf::from(required_str(&params, "path")?));
    let new_string = params
        .get("new_string")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if content_looks_like_internal_read_status(&new_string) {
        return Err(ToolError::ExecutionFailed(
            "hash_edit denied: replacement appears to be internal status text".into(),
        ));
    }
    let dry_run = bool_param(&params, "dry_run", false);
    run_file_edit_checked(path, !dry_run, move |path| {
        hash_edit_locked(path, &params, &new_string)
    })
    .await
}

async fn run_file_edit_checked(
    path: PathBuf,
    check_write: bool,
    edit: impl FnOnce(&Path) -> Result<String, ToolError> + Send + 'static,
) -> Result<String, ToolError> {
    // Cancelling the caller does not cancel blocking I/O. Keep the turn until the write finishes.
    let turn = file_edit_lock(&path).await.lock_owned().await;
    if check_write {
        hermes_config::tool_guard::check_write(&path)
            .await
            .map_err(ToolError::ExecutionFailed)?;
    }
    run_blocking(move || {
        let _turn = turn;
        edit(&path)
    })
    .await
}

#[cfg(test)]
async fn run_file_edit(
    path: PathBuf,
    edit: impl FnOnce(&Path) -> Result<String, ToolError> + Send + 'static,
) -> Result<String, ToolError> {
    run_file_edit_checked(path, false, edit).await
}

fn hash_edit_locked(path: &Path, params: &Value, new_string: &str) -> Result<String, ToolError> {
    let content = read_edit_text(path, "read hash_edit file")?;
    let old_hash = sha256_hex(&content);
    if let Some(expected) = params.get("expected_hash").and_then(Value::as_str) {
        if !expected.trim().is_empty() && !old_hash.starts_with(expected.trim()) {
            return Ok(json!({"applied":false,"reason":"stale_hash","path":path,"expected_hash":expected,"current_hash":old_hash}).to_string());
        }
    }
    let edit = if let Some(old) = params.get("old_string").and_then(Value::as_str) {
        replace_anchor(
            &content,
            old,
            new_string,
            bool_param(params, "replace_all", false),
        )?
    } else {
        replace_line_range(&content, params, new_string)?
    };
    let new_hash = sha256_hex(&edit.content);
    let dry_run = bool_param(params, "dry_run", false);
    if !dry_run {
        CredentialGuard::new().check_write_access(path, &edit.content)?;
        write_no_follow(path, edit.content.as_bytes(), "write hash_edit file")?;
    }
    Ok(json!({
        "applied": !dry_run,
        "dry_run": dry_run,
        "path": path,
        "old_hash": old_hash,
        "new_hash": new_hash,
        "match_strategy": edit.strategy,
        "replacements": edit.replacements,
        "bytes_delta": edit.content.len() as i64 - content.len() as i64
    })
    .to_string())
}

pub(super) struct EditResult {
    pub(super) content: String,
    pub(super) strategy: &'static str,
    pub(super) replacements: usize,
}

pub(super) fn replace_anchor(
    content: &str,
    old_string: &str,
    new_string: &str,
    replace_all: bool,
) -> Result<EditResult, ToolError> {
    if old_string.is_empty() {
        return Err(ToolError::InvalidParams(
            "old_string cannot be empty".into(),
        ));
    }
    let count = content.matches(old_string).count();
    if count > 0 {
        if count > 1 && !replace_all {
            return Err(ToolError::ExecutionFailed(format!(
                "old_string matched {count} times; pass replace_all=true or narrow the anchor"
            )));
        }
        return Ok(EditResult {
            content: if replace_all {
                content.replace(old_string, new_string)
            } else {
                content.replacen(old_string, new_string, 1)
            },
            strategy: "exact",
            replacements: if replace_all { count } else { 1 },
        });
    }
    if let Some((start, end, strategy)) = find_recovered_anchor(content, old_string) {
        let mut out = String::new();
        out.push_str(&content[..start]);
        out.push_str(new_string);
        out.push_str(&content[end..]);
        return Ok(EditResult {
            content: out,
            strategy,
            replacements: 1,
        });
    }
    Err(ToolError::ExecutionFailed(
        "old_string did not match exact, line-trimmed, or whitespace-normalized strategies".into(),
    ))
}

pub(super) fn find_recovered_anchor(
    content: &str,
    old_string: &str,
) -> Option<(usize, usize, &'static str)> {
    let needle = old_string.lines().map(str::trim).collect::<Vec<_>>();
    let lines = content.lines().collect::<Vec<_>>();
    if !needle.is_empty() {
        for start in 0..lines.len() {
            if start + needle.len() <= lines.len()
                && needle
                    .iter()
                    .enumerate()
                    .all(|(idx, expected)| lines[start + idx].trim() == *expected)
            {
                let (a, b) = byte_range_for_lines(content, start + 1, start + needle.len());
                return Some((a, b, "line_trimmed"));
            }
        }
    }
    let normalized = normalize_ws(old_string);
    let needle_line_count = old_string.lines().count().max(1);
    for start in 0..lines.len() {
        for end in (start + 1)..=lines.len().min(start + needle_line_count + 3) {
            if normalize_ws(&lines[start..end].join("\n")) == normalized {
                let (a, b) = byte_range_for_lines(content, start + 1, end);
                return Some((a, b, "whitespace_normalized"));
            }
        }
    }
    None
}

pub(super) fn replace_line_range(
    content: &str,
    params: &Value,
    new_string: &str,
) -> Result<EditResult, ToolError> {
    let start = params
        .get("start_line")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .max(1) as usize;
    let end = params
        .get("end_line")
        .and_then(Value::as_u64)
        .unwrap_or(start as u64) as usize;
    let lines = content.lines().count().max(1);
    if start > end || end > lines {
        return Err(ToolError::InvalidParams(format!(
            "invalid line range {start}..{end} for {lines} lines"
        )));
    }
    let (a, b) = byte_range_for_lines(content, start, end);
    let mut out = String::new();
    out.push_str(&content[..a]);
    out.push_str(new_string);
    if !new_string.ends_with('\n') && b < content.len() {
        out.push('\n');
    }
    out.push_str(&content[b..]);
    Ok(EditResult {
        content: out,
        strategy: "line_range",
        replacements: 1,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ConflictHunk {
    uri: String,
    path: PathBuf,
    index: usize,
    start_line: usize,
    end_line: usize,
    ours: String,
    base: Option<String>,
    theirs: String,
}

pub(super) async fn resolve_conflict(params: Value) -> Result<String, ToolError> {
    let action = params
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("list");
    let path = clean_path(PathBuf::from(
        params.get("path").and_then(Value::as_str).unwrap_or("."),
    ));
    match action {
        "list" => {
            run_blocking(move || {
                let guard = HostReadGuard::new();
                let conflicts = find_conflicts(&guard, &path)?;
                Ok(guard.with_skipped(json!({"conflicts":conflicts})))
            })
            .await
        }
        "read" => {
            let idx = params.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            let conflict = run_blocking(move || find_conflict(&path, idx)).await?;
            Ok(json!(conflict).to_string())
        }
        "resolve" => resolve_conflict_hunk(path, &params).await,
        other => Err(ToolError::InvalidParams(format!(
            "unknown conflict action: {other}"
        ))),
    }
}

/// The conflict numbered `idx`. The error for an unknown number tells of files that could not be
/// read, as one of them may hold the conflict.
pub(super) fn find_conflict(path: &Path, idx: usize) -> Result<ConflictHunk, ToolError> {
    let guard = HostReadGuard::new();
    let found = find_conflicts(&guard, path)?.into_iter().nth(idx);
    found.ok_or_else(|| {
        let unread = match guard.skipped.borrow().len() {
            0 => String::new(),
            skipped => format!("; files that could not be read: {skipped}"),
        };
        ToolError::NotFound(format!("conflict index {idx} not found{unread}"))
    })
}

fn find_conflicts(guard: &HostReadGuard, path: &Path) -> Result<Vec<ConflictHunk>, ToolError> {
    guard.check_root(path)?;
    let files = if path.is_file() {
        vec![path.to_path_buf()]
    } else {
        collect_text_files(path, MAX_SCAN_FILES)
    };
    let mut out = Vec::new();
    for file in files {
        let read = guard
            .check(&file)
            .and_then(|_| read_regular_string_nofollow_bounded(&file, MAX_EDIT_FILE_BYTES));
        let Ok(Some(content)) = read else {
            guard.skip(&file);
            continue;
        };
        out.extend(parse_conflicts(&file, &content, out.len()));
    }
    Ok(out)
}

fn parse_conflicts(path: &Path, content: &str, start_index: usize) -> Vec<ConflictHunk> {
    let lines = content.lines().collect::<Vec<_>>();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        if !lines[i].starts_with("<<<<<<<") {
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        let mut ours = Vec::new();
        let mut base = Vec::new();
        let mut theirs = Vec::new();
        while i < lines.len()
            && !lines[i].starts_with("|||||||")
            && !lines[i].starts_with("=======")
        {
            ours.push(lines[i]);
            i += 1;
        }
        let has_base = i < lines.len() && lines[i].starts_with("|||||||");
        if has_base {
            i += 1;
            while i < lines.len() && !lines[i].starts_with("=======") {
                base.push(lines[i]);
                i += 1;
            }
        }
        if i < lines.len() && lines[i].starts_with("=======") {
            i += 1;
        }
        while i < lines.len() && !lines[i].starts_with(">>>>>>>") {
            theirs.push(lines[i]);
            i += 1;
        }
        if i < lines.len() && lines[i].starts_with(">>>>>>>") {
            let index = start_index + out.len();
            out.push(ConflictHunk {
                uri: format!("conflict://{index}"),
                path: path.to_path_buf(),
                index,
                start_line: start + 1,
                end_line: i + 1,
                ours: ours.join("\n"),
                base: has_base.then(|| base.join("\n")),
                theirs: theirs.join("\n"),
            });
        }
        i += 1;
    }
    out
}

/// The bytes of `content` that hold `conflict`. The file is read again after the conflict is
/// found, and another call may have settled it in between, so its lines must be the same.
fn conflict_range(conflict: &ConflictHunk, content: &str) -> Result<(usize, usize), ToolError> {
    let lines = (conflict.start_line, conflict.end_line);
    let text = (&conflict.ours, &conflict.base, &conflict.theirs);
    let same = |now: &ConflictHunk| {
        (now.start_line, now.end_line) == lines && (&now.ours, &now.base, &now.theirs) == text
    };
    if parse_conflicts(&conflict.path, content, 0).iter().any(same) {
        return Ok(byte_range_for_lines(content, lines.0, lines.1));
    }
    Err(ToolError::ExecutionFailed(
        "the conflict changed while it was being resolved; read the conflicts again".into(),
    ))
}

async fn resolve_conflict_hunk(path: PathBuf, params: &Value) -> Result<String, ToolError> {
    let idx = params
        .get("index")
        .and_then(Value::as_u64)
        .ok_or_else(|| ToolError::InvalidParams("resolve requires index".into()))?
        as usize;
    let conflict = run_blocking(move || find_conflict(&path, idx)).await?;
    let choice = required_str(params, "choice")?;
    let replacement = match choice {
        "ours" => conflict.ours.clone(),
        "theirs" => conflict.theirs.clone(),
        "base" => conflict.base.clone().ok_or_else(|| {
            ToolError::InvalidParams("choice=base but no base marker exists".into())
        })?,
        "manual" => required_str(params, "content")?.to_string(),
        other => {
            return Err(ToolError::InvalidParams(format!(
                "unknown conflict choice: {other}"
            )))
        }
    };
    let dry_run = bool_param(params, "dry_run", false);
    let read_path = conflict.path.clone();
    let content = run_blocking(move || read_edit_text(&read_path, "read conflict file")).await?;
    let expected_hash = sha256_hex(&content);
    let (a, b) = conflict_range(&conflict, &content)?;
    let mut next = String::new();
    next.push_str(&content[..a]);
    next.push_str(&replacement);
    if !replacement.ends_with('\n') && b < content.len() {
        next.push('\n');
    }
    next.push_str(&content[b..]);
    let new_hash = sha256_hex(&next);
    if !dry_run {
        let target_path = conflict.path.clone();
        let expected_hash_owned = expected_hash.clone();
        let content_owned = content.clone();
        let next_owned = next.clone();
        let turn = file_edit_lock(&target_path).await.lock_owned().await;
        hermes_config::tool_guard::check_write(&target_path)
            .await
            .map_err(ToolError::ExecutionFailed)?;
        tokio::task::spawn_blocking(move || -> Result<(), ToolError> {
            let _turn = turn;
            let current = read_edit_text(&target_path, "re-read conflict file")?;
            if sha256_hex(&current) != expected_hash_owned {
                return Err(ToolError::ExecutionFailed(
                    "conflict file changed while awaiting write guard; retry conflict resolution"
                        .into(),
                ));
            }
            CredentialGuard::new().check_write_access(&target_path, &next_owned)?;
            let backup = target_path.with_extension("hermes-conflict-backup");
            write_no_follow(&backup, content_owned.as_bytes(), "write conflict backup")?;
            write_no_follow(
                &target_path,
                next_owned.as_bytes(),
                "write conflict resolution",
            )
        })
        .await
        .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))?;
    }
    Ok(json!({"resolved":!dry_run,"dry_run":dry_run,"path":conflict.path,"index":idx,"choice":choice,"old_hash":expected_hash,"new_hash":new_hash}).to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PreviewTransaction {
    id: String,
    kind: String,
    status: String,
    created_at: String,
    updated_at: String,
    payload: Value,
}

pub(super) async fn transaction_preview(
    params: Value,
    state: &UltraFeatureState,
) -> Result<String, ToolError> {
    let action = required_str(&params, "action")?;
    match action {
        "create" => {
            let kind = required_str(&params, "kind")?.to_string();
            let id = format!("txn-{}", uuid::Uuid::new_v4());
            let now = hermes_core::time::now_rfc3339();
            let txn = PreviewTransaction {
                id: id.clone(),
                kind,
                status: "pending".into(),
                created_at: now.clone(),
                updated_at: now,
                payload: params.get("payload").cloned().unwrap_or_else(|| json!({})),
            };
            let save = save_transaction(state, &txn)?;
            save()?;
            Ok(json!(txn).to_string())
        }
        "list" => {
            let dir = state.transactions_dir();
            tokio::task::spawn_blocking(move || -> Result<String, ToolError> {
                let mut txns = Vec::new();
                for entry in fs::read_dir(dir)
                    .map_err(io_err("list transactions"))?
                    .flatten()
                {
                    if entry.path().extension().and_then(|s| s.to_str()) == Some("json") {
                        if let Ok(txn) = read_transaction_path(&entry.path()) {
                            txns.push(txn);
                        }
                    }
                }
                txns.sort_by(|a, b| a.id.cmp(&b.id));
                Ok(json!({"transactions":txns}).to_string())
            })
            .await
            .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
        }
        "read" => Ok(json!(read_transaction(state, required_str(&params, "id")?)?).to_string()),
        "accept" | "reject" => {
            let id = required_str(&params, "id")?;
            let turn = TRANSACTION_TURN.lock().await;
            let mut txn = read_transaction(state, id)?;
            if txn.status != "pending" {
                return Err(ToolError::ExecutionFailed(format!(
                    "cannot {action} transaction {}: status is '{}' (expected 'pending')",
                    txn.id, txn.status
                )));
            }
            if action == "accept" {
                txn.status = "accepted".into();
            } else {
                txn.status = "rejected".into();
            }
            txn.updated_at = hermes_core::time::now_rfc3339();
            // Older previews may already be too large, which this refuses before any change.
            let save = save_transaction(state, &txn)?;
            let save = move || {
                let _turn = turn;
                save()
            };
            if txn.status == "accepted" {
                apply_transaction(&txn, save).await?;
            } else {
                save()?;
            }
            Ok(json!(txn).to_string())
        }
        other => Err(ToolError::InvalidParams(format!(
            "unknown transaction action: {other}"
        ))),
    }
}

fn transaction_path(state: &UltraFeatureState, id: &str) -> PathBuf {
    state
        .transactions_dir()
        .join(format!("{}.json", safe_id(id)))
}

/// Checks that `txn` can be stored and returns the step that stores it.
fn save_transaction(
    state: &UltraFeatureState,
    txn: &PreviewTransaction,
) -> Result<impl FnOnce() -> Result<(), ToolError> + Send + 'static, ToolError> {
    let path = transaction_path(state, &txn.id);
    if fs::symlink_metadata(&path).is_ok_and(|meta| !meta.is_file()) {
        return Err(ToolError::ExecutionFailed(format!(
            "write transaction: refusing symlink or non-regular file {}",
            path.display()
        )));
    }
    let bytes = serde_json::to_vec_pretty(txn).map_err(to_tool_err)?;
    // Both final statuses grow by one byte. Fractional seconds can grow to nine digits.
    let reserve = if txn.status == "pending" {
        1 + "2026-01-01T00:00:00.000000000+00:00"
            .len()
            .saturating_sub(txn.updated_at.len())
    } else {
        0
    };
    if bytes.len() + reserve > MAX_TRANSACTION_BYTES {
        return Err(ToolError::ExecutionFailed(
            "Transaction exceeds 2 MiB".into(),
        ));
    }
    Ok(move || {
        hermes_config::atomic_write_owner_only(&path, &bytes)
            .map_err(|e| ToolError::ExecutionFailed(format!("write transaction: {e}")))
    })
}

fn read_transaction(state: &UltraFeatureState, id: &str) -> Result<PreviewTransaction, ToolError> {
    read_transaction_path(&transaction_path(state, id))
}

fn read_transaction_path(path: &Path) -> Result<PreviewTransaction, ToolError> {
    let bytes = read_regular_bytes_nofollow_bounded(path, MAX_TRANSACTION_BYTES)
        .map_err(|e| ToolError::ExecutionFailed(format!("read transaction: {e}")))?
        .ok_or_else(|| ToolError::ExecutionFailed("read transaction: file not found".into()))?;
    serde_json::from_slice(&bytes).map_err(to_tool_err)
}

/// Makes the edit `txn` describes, then runs `save` in the same blocking step, so that a
/// cancelled caller leaves both done or neither.
async fn apply_transaction(
    txn: &PreviewTransaction,
    save: impl FnOnce() -> Result<(), ToolError> + Send + 'static,
) -> Result<(), ToolError> {
    match txn.kind.as_str() {
        "file_write" => {
            let path = clean_path(PathBuf::from(
                txn.payload
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ToolError::InvalidParams("file_write requires payload.path".into())
                    })?,
            ));
            let content = txn
                .payload
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ToolError::InvalidParams("file_write requires payload.content".into())
                })?
                .to_owned();
            run_file_edit_checked(path, true, move |path| {
                CredentialGuard::new().check_write_access(path, &content)?;
                write_no_follow(path, content.as_bytes(), "transaction file_write")?;
                save()?;
                Ok(String::new())
            })
            .await?;
            Ok(())
        }
        "content_replace" => {
            let path = clean_path(PathBuf::from(
                txn.payload
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ToolError::InvalidParams("content_replace requires payload.path".into())
                    })?,
            ));
            let old = txn
                .payload
                .get("old_string")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    ToolError::InvalidParams("content_replace requires payload.old_string".into())
                })?
                .to_owned();
            let new = txn
                .payload
                .get("new_string")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            run_file_edit_checked(path, true, move |path| {
                let content = read_edit_text(path, "transaction read")?;
                let edit = replace_anchor(&content, &old, &new, false)?;
                CredentialGuard::new().check_write_access(path, &edit.content)?;
                write_no_follow(path, edit.content.as_bytes(), "transaction content_replace")?;
                save()?;
                Ok(String::new())
            })
            .await?;
            Ok(())
        }
        other => Err(ToolError::ExecutionFailed(format!(
            "transaction kind {other} is preview-only; use the dedicated tool to apply it"
        ))),
    }
}

#[cfg(test)]
mod security_tests;
