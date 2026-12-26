// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Streaming readers, path confinement, and recursive secret redaction for
//! RTK raw trace logs and exports.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use hermes_core::ToolError;
use regex::Regex;
use serde_json::Value;

use crate::backends::memory_scope::open_regular_file_nofollow;

const MAX_TRACE_LINE_BYTES: usize = 1 << 20;
const REDACTED: &str = "<redacted>";

/// Lowercase key assignments and flags the shared redactor leaves alone
/// (`aws_secret_access_key=…`, `--token …`, `Bearer …` after masking).
static SECRET_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)(?:([A-Za-z0-9_.-]*(?:api[_-]?key|token|secret|password|passwd)[A-Za-z0-9_.-]*)(?:\s*[:=]\s*|\s+)|(bearer)\s+)["']?([^\s"',;&]{8,})"#,
    )
    .expect("valid trace secret regex")
});

/// Streams `reader` line by line, holding at most one line of
/// `max_line_bytes` (newline included). An over-long line is skipped and
/// reported as `None`, so one huge tool output cannot stop later reads.
/// Returns the bytes read.
pub(super) fn for_each_log_line_from_reader<R: BufRead>(
    mut reader: R,
    path: &Path,
    max_line_bytes: usize,
    mut on_line: impl FnMut(Option<&str>),
) -> Result<u64, ToolError> {
    let read_err =
        |e: std::io::Error| ToolError::ExecutionFailed(format!("read {}: {e}", path.display()));
    let mut total_bytes: u64 = 0;
    let mut buf = Vec::new();
    let line_cap = (max_line_bytes as u64).saturating_add(1);
    loop {
        buf.clear();
        let read = reader
            .by_ref()
            .take(line_cap)
            .read_until(b'\n', &mut buf)
            .map_err(read_err)?;
        if read == 0 {
            break;
        }
        total_bytes = total_bytes.saturating_add(read as u64);
        if buf.len() > max_line_bytes {
            if buf.last() != Some(&b'\n') {
                let rest = reader.skip_until(b'\n').map_err(read_err)?;
                total_bytes = total_bytes.saturating_add(rest as u64);
            }
            on_line(None);
            continue;
        }
        let slice = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let slice = slice.strip_suffix(b"\r").unwrap_or(slice);
        let line = std::str::from_utf8(slice).map_err(|e| {
            ToolError::ExecutionFailed(format!("read {}: invalid UTF-8: {e}", path.display()))
        })?;
        on_line(Some(line));
    }
    Ok(total_bytes)
}

pub(super) fn for_each_log_line_bounded(
    path: &Path,
    on_line: impl FnMut(Option<&str>),
) -> Result<Option<u64>, ToolError> {
    let Some(file) = open_regular_file_nofollow(path)? else {
        return Ok(None);
    };
    let bytes =
        for_each_log_line_from_reader(BufReader::new(file), path, MAX_TRACE_LINE_BYTES, on_line)?;
    Ok(Some(bytes))
}

/// The last `limit` readable lines; over-long lines are left out.
pub(super) fn read_tail_lines(path: &Path, limit: usize) -> Result<VecDeque<String>, ToolError> {
    let mut ring = VecDeque::new();
    for_each_log_line_bounded(path, |line| {
        let Some(line) = line else {
            return;
        };
        if ring.len() == limit {
            ring.pop_front();
        }
        ring.push_back(line.to_owned());
    })?;
    Ok(ring)
}

pub(super) fn confine_export_rel(log_dir: &Path, rel: &str) -> Result<PathBuf, ToolError> {
    // A linked log folder (for example on a larger disk) is followed;
    // `join_confined` resolves the base and refuses links below it.
    match std::fs::metadata(log_dir) {
        Ok(meta) if !meta.is_dir() => {
            return Err(ToolError::InvalidParams(
                "output_path base RTK log dir must be a directory".into(),
            ));
        }
        Ok(_) => {}
        Err(_) => {
            std::fs::create_dir_all(log_dir).map_err(|err| {
                ToolError::ExecutionFailed(format!(
                    "create RTK log dir {}: {err}",
                    log_dir.display()
                ))
            })?;
        }
    }
    hermes_config::join_confined(log_dir, rel).ok_or_else(|| {
        ToolError::InvalidParams(format!(
            "output_path must stay confined under RTK log dir {} without symlinks",
            log_dir.display()
        ))
    })
}

pub(super) fn prepare_export_output_path(output_path: &Path) -> Result<(), ToolError> {
    if std::fs::symlink_metadata(output_path).is_ok_and(|meta| !meta.is_file()) {
        return Err(ToolError::ExecutionFailed(format!(
            "write {}: refusing symlink or non-regular export target",
            output_path.display()
        )));
    }
    let parent = output_path.parent().unwrap_or_else(|| Path::new("."));
    if std::fs::symlink_metadata(parent).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err(ToolError::ExecutionFailed(format!(
            "create export dir {}: refusing symlinked directory",
            parent.display()
        )));
    }
    std::fs::create_dir_all(parent).map_err(|e| {
        ToolError::ExecutionFailed(format!("create export dir {}: {e}", parent.display()))
    })?;
    Ok(())
}

/// The shared redactor first (token prefixes, upper-case env assignments,
/// JSON fields, auth headers, passwords), then `SECRET_RE` for the forms it
/// leaves alone.
pub(super) fn redact_secrets(input: &str) -> String {
    let masked = hermes_intelligence::redact_sensitive_text(input);
    SECRET_RE
        .replace_all(&masked, |caps: &regex::Captures| {
            let key = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map_or("", |m| m.as_str());
            format!("{key}={REDACTED}")
        })
        .into_owned()
}

/// Redacts every string, and replaces the whole value of any object key
/// that names a credential (`api_key`, `access_token`, `password`, …).
pub(super) fn redact_json_value(value: &mut Value) {
    match value {
        Value::String(text) => *text = redact_secrets(text),
        Value::Array(items) => {
            // In an argv array the flag and its value are separate strings.
            let mut redact_next = false;
            for item in items {
                if redact_next {
                    *item = Value::String(REDACTED.into());
                    redact_next = false;
                    continue;
                }
                if let Some(arg) = item.as_str().filter(|arg| arg.starts_with('-')) {
                    if let Some((flag, _)) = arg.split_once('=') {
                        if hermes_core::secret_values::is_secret_name(flag) {
                            *item = Value::String(format!("{flag}={REDACTED}"));
                            continue;
                        }
                    } else {
                        redact_next = hermes_core::secret_values::is_secret_name(arg);
                    }
                }
                redact_json_value(item);
            }
        }
        Value::Object(map) => {
            for (key, entry) in map.iter_mut() {
                if hermes_core::secret_values::is_secret_name(key) {
                    *entry = Value::String(REDACTED.into());
                } else {
                    redact_json_value(entry);
                }
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}
