//! Opt-in hashline read/edit addressing (`[tools] hashline_edit = false`).
//!
//! Uses a full-file SHA-256 `file_revision` precondition alongside compact
//! 4-hex-character per-line anchors (`L<1-based>:<4-hex>`) computed from
//! deterministic SHA-256 digests of each line's UTF-8 bytes (excluding its
//! trailing `\r\n` or `\n`).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

/// Rendered hashline view paired with the exact SHA-256 file revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HashlineView {
    pub file_revision: String,
    pub rendered: String,
    pub line_count: usize,
}

/// Inclusive range replacement anchored by `file_revision` and line hashes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HashlineEdit {
    pub file_revision: String,
    pub start: String,
    pub end: String,
    pub replacement_lines: Vec<String>,
}

/// Errors returned when validating or applying a hashline edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HashlineError {
    Disabled,
    StaleRevision {
        expected: String,
        actual: String,
    },
    InvalidAnchor(String),
    InvalidRange {
        start: usize,
        end: usize,
        line_count: usize,
    },
    HashMismatch {
        line: usize,
        expected: String,
        actual: String,
    },
}

impl fmt::Display for HashlineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => write!(
                f,
                "hashline editing is disabled (enable [tools] hashline_edit = true)"
            ),
            Self::StaleRevision { expected, actual } => write!(
                f,
                "stale file_revision: expected {expected}, current file is {actual}"
            ),
            Self::InvalidAnchor(raw) => write!(
                f,
                "invalid hashline anchor '{raw}': expected L<1-based-line>:<4-hex>"
            ),
            Self::InvalidRange {
                start,
                end,
                line_count,
            } => write!(
                f,
                "invalid line range L{start}..=L{end} for file with {line_count} line(s)"
            ),
            Self::HashMismatch {
                line,
                expected,
                actual,
            } => write!(
                f,
                "hash mismatch at L{line}: expected {expected}, current line is {actual}"
            ),
        }
    }
}

impl std::error::Error for HashlineError {}

/// Compute the deterministic lowercase hex SHA-256 revision of raw file bytes.
pub fn file_revision(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Compute the deterministic 4-hex-character anchor hash for a single line
/// (excluding any trailing `\r\n` or `\n`).
pub fn line_hash(line_without_ending: &str) -> String {
    let digest = Sha256::digest(line_without_ending.as_bytes());
    format!("{:02x}{:02x}", digest[0], digest[1])
}

/// Split file content into logical lines (without line endings), detected
/// line-ending separator (`"\r\n"` if any CRLF is present, else `"\n"`),
/// and whether the original file ended with a newline.
fn split_preserving_endings(content: &str) -> (Vec<&str>, &'static str, bool) {
    if content.is_empty() {
        return (Vec::new(), "\n", false);
    }
    let eol = if content.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let trailing_newline = content.ends_with('\n');
    let mut lines = Vec::new();
    for raw in content.split_inclusive('\n') {
        let stripped = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix('\n'))
            .unwrap_or(raw);
        lines.push(stripped);
    }
    (lines, eol, trailing_newline)
}

/// Render a file with 1-based `L<n>:<4-hex>| <line>` prefixes and its full
/// SHA-256 `file_revision`.
pub fn format_hashline_view(content: &str) -> HashlineView {
    let rev = file_revision(content.as_bytes());
    let (lines, _, _) = split_preserving_endings(content);
    let mut out = String::new();
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let num = idx + 1;
        let hash = line_hash(line);
        out.push_str(&format!("L{num}:{hash}| {line}"));
    }
    HashlineView {
        file_revision: rev,
        rendered: out,
        line_count: lines.len(),
    }
}

/// Parse an anchor of the form `L<1-based-line>:<4-lowercase-hex>`.
pub fn parse_anchor(anchor: &str) -> Result<(usize, String), HashlineError> {
    let rest = anchor
        .strip_prefix('L')
        .ok_or_else(|| HashlineError::InvalidAnchor(anchor.to_string()))?;
    let (num_str, hash_str) = rest
        .split_once(':')
        .ok_or_else(|| HashlineError::InvalidAnchor(anchor.to_string()))?;
    let line: usize = num_str
        .parse()
        .ok()
        .filter(|&n| n >= 1)
        .ok_or_else(|| HashlineError::InvalidAnchor(anchor.to_string()))?;
    if hash_str.len() != 4
        || !hash_str
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(HashlineError::InvalidAnchor(anchor.to_string()));
    }
    Ok((line, hash_str.to_string()))
}

/// Validate `file_revision`, anchor syntax, line bounds and both boundary line
/// hashes, then replace inclusive range `start..=end` with `replacement_lines`,
/// preserving existing line-ending conventions and untouched lines.
pub fn apply_hashline_edit(content: &str, edit: &HashlineEdit) -> Result<String, HashlineError> {
    let actual_rev = file_revision(content.as_bytes());
    if edit.file_revision != actual_rev {
        return Err(HashlineError::StaleRevision {
            expected: edit.file_revision.clone(),
            actual: actual_rev,
        });
    }
    let (start_line, start_hash) = parse_anchor(&edit.start)?;
    let (end_line, end_hash) = parse_anchor(&edit.end)?;
    let (lines, eol, trailing_newline) = split_preserving_endings(content);
    let line_count = lines.len();
    if start_line > end_line || end_line > line_count {
        return Err(HashlineError::InvalidRange {
            start: start_line,
            end: end_line,
            line_count,
        });
    }
    let actual_start = line_hash(lines[start_line - 1]);
    if actual_start != start_hash {
        return Err(HashlineError::HashMismatch {
            line: start_line,
            expected: start_hash,
            actual: actual_start,
        });
    }
    let actual_end = line_hash(lines[end_line - 1]);
    if actual_end != end_hash {
        return Err(HashlineError::HashMismatch {
            line: end_line,
            expected: end_hash,
            actual: actual_end,
        });
    }

    let mut next: Vec<&str> =
        Vec::with_capacity(line_count - (end_line - start_line + 1) + edit.replacement_lines.len());
    next.extend_from_slice(&lines[..start_line - 1]);
    for rep in &edit.replacement_lines {
        let trimmed = rep
            .strip_suffix("\r\n")
            .or_else(|| rep.strip_suffix('\n'))
            .unwrap_or(rep.as_str());
        next.push(trimmed);
    }
    next.extend_from_slice(&lines[end_line..]);

    if next.is_empty() {
        return Ok(String::new());
    }
    let mut result = next.join(eol);
    if trailing_newline {
        result.push_str(eol);
    }
    Ok(result)
}

/// Returns `true` when tool params explicitly request hashline addressing.
pub(crate) fn is_hashline_addressing(params: &serde_json::Value) -> bool {
    params
        .get("addressing")
        .and_then(|v| v.as_str())
        .is_some_and(|mode| mode.eq_ignore_ascii_case("hashline"))
}

/// Execute an opt-in hashline `read_file` with local-backend and size-limit enforcement.
pub(crate) async fn execute_hashline_read(
    effective_path: &str,
    display_path: &str,
    is_local: bool,
    enabled: bool,
    max_chars: usize,
) -> Result<String, hermes_core::ToolError> {
    if !enabled {
        return Err(hermes_core::ToolError::InvalidParams(
            HashlineError::Disabled.to_string(),
        ));
    }
    if !is_local {
        return Err(hermes_core::ToolError::InvalidParams(
            "hashline addressing is only supported on the local backend".into(),
        ));
    }
    let raw = tokio::fs::read_to_string(effective_path)
        .await
        .map_err(|err| hermes_core::ToolError::ExecutionFailed(err.to_string()))?;
    if raw.chars().count() > max_chars {
        return Err(hermes_core::ToolError::ExecutionFailed(format!(
            "Read safety limit exceeded for '{display_path}'; use offset and limit to read smaller chunks"
        )));
    }
    let view = format_hashline_view(&raw);
    Ok(serde_json::json!({
        "addressing": "hashline",
        "path": display_path,
        "file_revision": view.file_revision,
        "line_count": view.line_count,
        "content": view.rendered,
    })
    .to_string())
}

/// Parse hashline edit parameters from a `patch` tool call.
pub(crate) fn parse_hashline_edit(
    params: &serde_json::Value,
) -> Result<HashlineEdit, hermes_core::ToolError> {
    let get_str = |key: &str| -> Result<String, hermes_core::ToolError> {
        params
            .get(key)
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .ok_or_else(|| {
                hermes_core::ToolError::InvalidParams(format!(
                    "Missing '{key}' parameter for hashline patch"
                ))
            })
    };
    let replacement_lines = params
        .get("replacement_lines")
        .and_then(|v| v.as_array())
        .ok_or_else(|| {
            hermes_core::ToolError::InvalidParams(
                "Missing 'replacement_lines' array for hashline patch".into(),
            )
        })?
        .iter()
        .map(|item| {
            item.as_str().map(ToString::to_string).ok_or_else(|| {
                hermes_core::ToolError::InvalidParams(
                    "All entries in 'replacement_lines' must be strings".into(),
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;

    Ok(HashlineEdit {
        file_revision: get_str("file_revision")?,
        start: get_str("start")?,
        end: get_str("end")?,
        replacement_lines,
    })
}

/// Apply an opt-in hashline patch under the per-file edit lock and write guard.
pub(crate) async fn execute_hashline_patch(
    params: &serde_json::Value,
    is_local: bool,
    enabled: bool,
) -> Result<String, hermes_core::ToolError> {
    if !enabled {
        return Err(hermes_core::ToolError::InvalidParams(
            HashlineError::Disabled.to_string(),
        ));
    }
    if !is_local {
        return Err(hermes_core::ToolError::InvalidParams(
            "hashline addressing is only supported on the local backend".into(),
        ));
    }
    let path = params
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| hermes_core::ToolError::InvalidParams("Missing 'path' parameter".into()))?;
    let edit = parse_hashline_edit(params)?;
    let absolute = crate::credential_guard::local_write_path(std::path::Path::new(path))
        .unwrap_or_else(|| std::path::PathBuf::from(path));
    let guard = crate::credential_guard::CredentialGuard::new();
    guard.check_write_access(&absolute, "")?;
    let lock = hermes_core::file_edit::file_edit_lock(&absolute).await;
    let _guard = lock.lock().await;
    let current = tokio::fs::read_to_string(&absolute).await.map_err(|err| {
        hermes_core::ToolError::ExecutionFailed(format!(
            "Failed to read '{}' for hashline patch: {err}",
            path
        ))
    })?;
    let updated = apply_hashline_edit(&current, &edit)
        .map_err(|err| hermes_core::ToolError::InvalidParams(err.to_string()))?;
    guard.check_write_access(&absolute, &updated)?;
    hermes_config::atomic_write_bytes_no_follow(&absolute, updated.as_bytes(), None).map_err(
        |err| {
            hermes_core::ToolError::ExecutionFailed(format!(
                "Failed to write '{}' for hashline patch: {err}",
                path
            ))
        },
    )?;
    Ok(serde_json::json!({
        "addressing": "hashline",
        "path": path,
        "file_revision": file_revision(updated.as_bytes()),
        "status": "ok",
    })
    .to_string())
}

#[cfg(test)]
#[path = "hashline_tests.rs"]
mod tests;
