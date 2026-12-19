//! Bounded streaming readers, path confinement, and recursive secret redaction
//! for RTK raw trace logs and exports.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use hermes_core::ToolError;
use regex::Regex;
use serde_json::Value;

use crate::backends::memory_scope::open_regular_file_nofollow;

const MAX_TRACE_LOG_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TRACE_LINE_BYTES: usize = 1024 * 1024;
const SECRET_PATTERN: &str = r#"(?i)\b(?:(api[_-]?key|token|secret|password)\b\s*[:=]|(bearer)\s+)\s*["']?([A-Za-z0-9_\-./]{8,})"#;

pub(super) fn for_each_log_line_from_reader<R: BufRead>(
    mut reader: R,
    path: &Path,
    max_file_bytes: u64,
    max_line_bytes: usize,
    mut on_line: impl FnMut(&str),
) -> Result<u64, ToolError> {
    let mut total_bytes: u64 = 0;
    let mut buf = Vec::new();
    let line_cap = (max_line_bytes as u64).saturating_add(1);
    loop {
        buf.clear();
        let read = reader
            .by_ref()
            .take(line_cap)
            .read_until(b'\n', &mut buf)
            .map_err(|e| ToolError::ExecutionFailed(format!("read {}: {e}", path.display())))?;
        if read == 0 {
            break;
        }
        if buf.len() > max_line_bytes {
            return Err(ToolError::ExecutionFailed(format!(
                "read {}: line exceeds maximum length ({max_line_bytes} bytes)",
                path.display()
            )));
        }
        total_bytes = total_bytes.saturating_add(read as u64);
        if total_bytes > max_file_bytes {
            return Err(ToolError::ExecutionFailed(format!(
                "read {}: log exceeds maximum size ({max_file_bytes} bytes)",
                path.display()
            )));
        }
        let slice = buf.strip_suffix(b"\n").unwrap_or(&buf);
        let slice = slice.strip_suffix(b"\r").unwrap_or(slice);
        let line = std::str::from_utf8(slice).map_err(|e| {
            ToolError::ExecutionFailed(format!("read {}: invalid UTF-8: {e}", path.display()))
        })?;
        on_line(line);
    }
    Ok(total_bytes)
}

pub(super) fn for_each_log_line_bounded(
    path: &Path,
    on_line: impl FnMut(&str),
) -> Result<Option<u64>, ToolError> {
    let Some(file) = open_regular_file_nofollow(path)? else {
        return Ok(None);
    };
    let reader = BufReader::new(file.take(MAX_TRACE_LOG_BYTES.saturating_add(1)));
    let bytes = for_each_log_line_from_reader(
        reader,
        path,
        MAX_TRACE_LOG_BYTES,
        MAX_TRACE_LINE_BYTES,
        on_line,
    )?;
    Ok(Some(bytes))
}

pub(super) fn read_tail_lines(
    path: &Path,
    limit: usize,
    max_cap: usize,
) -> Result<VecDeque<String>, ToolError> {
    let mut ring = VecDeque::with_capacity(limit.min(max_cap));
    for_each_log_line_bounded(path, |line| {
        if ring.len() == limit {
            ring.pop_front();
        }
        ring.push_back(line.to_owned());
    })?;
    Ok(ring)
}

pub(super) fn confine_export_rel(log_dir: &Path, rel: &str) -> Result<PathBuf, ToolError> {
    match std::fs::symlink_metadata(log_dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            return Err(ToolError::InvalidParams(
                "output_path base RTK log dir must be a real directory without symlinks".into(),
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
    if std::fs::symlink_metadata(output_path)
        .is_ok_and(|meta| meta.file_type().is_symlink() || !meta.is_file())
    {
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

pub(super) fn redact_secrets(input: &str) -> String {
    secret_regex()
        .replace_all(input, |caps: &regex::Captures| {
            let key = caps
                .get(1)
                .or_else(|| caps.get(2))
                .map_or("token", |m| m.as_str());
            format!("{key}=<redacted>")
        })
        .into_owned()
}

pub(super) fn redact_json_value(value: &mut Value) {
    match value {
        Value::String(text) => *text = redact_secrets(text),
        Value::Array(items) => {
            for item in items {
                redact_json_value(item);
            }
        }
        Value::Object(map) => {
            for entry in map.values_mut() {
                redact_json_value(entry);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn secret_regex() -> &'static Regex {
    static RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(SECRET_PATTERN).unwrap_or_else(|e| panic!("invalid static regex: {e}"))
    });
    &RE
}
