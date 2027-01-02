// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Passive coding verification evidence.
//!
//! Terminal commands record bounded results here after execution. Consumers can
//! query the best known status for a workspace/session without running checks.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const MAX_OUTPUT_PREVIEW_BYTES: usize = 4_000;
const REVERSE_READ_CHUNK_BYTES: usize = 8_192;
const LEDGER_RELATIVE_PATH: &[&str] = &["verification", "terminal_evidence.jsonl"];

const PROJECT_MARKERS: &[&str] = &[
    ".git",
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "Makefile",
    "AGENTS.md",
    "CLAUDE.md",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationEvidence {
    pub command: String,
    pub canonical_command: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub exit_code: i32,
    pub output_preview: String,
    pub recorded_at: String,
    pub scope: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationStatus {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<VerificationEvidence>,
}

pub fn verification_ledger_path() -> PathBuf {
    LEDGER_RELATIVE_PATH
        .iter()
        .fold(hermes_config::hermes_home(), |path, part| path.join(part))
}

pub fn canonical_command(command: &str) -> String {
    command.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn output_preview(output: &str) -> String {
    if output.len() <= MAX_OUTPUT_PREVIEW_BYTES {
        return output.to_string();
    }
    let mut end = MAX_OUTPUT_PREVIEW_BYTES.min(output.len());
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n...(truncated)", output[..end].trim_end())
}

fn command_scope(command: &str) -> &'static str {
    let lower = command.to_ascii_lowercase();
    let full_markers = [
        "cargo test",
        "cargo check",
        "cargo build",
        "cargo fmt",
        "pytest",
        "npm run test",
        "npm test",
        "pnpm run test",
        "pnpm test",
        "yarn test",
        "bun test",
        "make test",
        "make check",
        "go test",
        "mvn test",
        "gradle test",
        "lint",
        "typecheck",
    ];
    if full_markers.iter().any(|marker| lower.contains(marker)) {
        "full"
    } else {
        "targeted"
    }
}

fn canonical_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn workspace_root_from_canonical(start: &Path, bound: Option<&Path>) -> Option<PathBuf> {
    if bound.is_some_and(|b| !start.starts_with(b)) {
        return None;
    }
    start
        .ancestors()
        .take_while(|candidate| bound.is_none_or(|b| candidate.starts_with(b)))
        .find_map(|candidate| {
            PROJECT_MARKERS
                .iter()
                .any(|marker| candidate.join(marker).exists())
                .then(|| candidate.to_path_buf())
        })
}

fn workspace_root_from_within(start: &Path, bound: Option<&Path>) -> Option<PathBuf> {
    let start = canonical_path(start);
    workspace_root_from_canonical(&start, bound)
}

fn cwd_or_current(cwd: Option<&Path>) -> PathBuf {
    cwd.map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn record_terminal_result(
    command: &str,
    cwd: Option<&Path>,
    session_id: Option<&str>,
    exit_code: i32,
    output: &str,
) -> std::io::Result<VerificationEvidence> {
    let cwd = canonical_path(&cwd_or_current(cwd));
    let canonical = canonical_command(command);
    let evidence = VerificationEvidence {
        command: command.to_string(),
        canonical_command: canonical.clone(),
        cwd: cwd.display().to_string(),
        session_id: session_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        exit_code,
        output_preview: output_preview(output),
        recorded_at: hermes_core::time::now_rfc3339(),
        scope: command_scope(&canonical).to_string(),
    };

    let path = verification_ledger_path();
    fs::create_dir_all(path.parent().expect("ledger path has parent"))?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    serde_json::to_writer(&mut file, &evidence).map_err(std::io::Error::other)?;
    file.write_all(b"\n")?;
    Ok(evidence)
}

pub fn verification_status(session_id: Option<&str>, cwd: Option<&Path>) -> VerificationStatus {
    verification_status_impl(session_id, cwd, None)
}

/// Like [`verification_status`], refusing to walk above `bound`.
pub fn verification_status_within(
    session_id: Option<&str>,
    cwd: Option<&Path>,
    bound: &Path,
) -> VerificationStatus {
    let bound = canonical_path(bound);
    verification_status_impl(session_id, cwd, Some(&bound))
}

#[derive(Deserialize)]
struct BorrowedStr<'a>(#[serde(borrow)] Cow<'a, str>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EvidenceFilter<'a> {
    #[serde(borrow)]
    cwd: Cow<'a, str>,
    #[serde(default, borrow)]
    session_id: Option<BorrowedStr<'a>>,
}

struct StatusQuery<'a> {
    root: &'a Path,
    bound: Option<&'a Path>,
    session_id: Option<&'a str>,
}

fn status_from_evidence(evidence: Option<VerificationEvidence>) -> VerificationStatus {
    match evidence {
        Some(evidence) => VerificationStatus {
            status: if evidence.exit_code == 0 {
                "passed".to_string()
            } else {
                "failed".to_string()
            },
            evidence: Some(evidence),
        },
        None => VerificationStatus {
            status: "unknown".to_string(),
            evidence: None,
        },
    }
}

fn parse_matching_evidence(
    raw_line: &[u8],
    query: &StatusQuery<'_>,
    cwd_matches: &mut HashMap<String, bool>,
) -> Option<VerificationEvidence> {
    let line = std::str::from_utf8(raw_line).ok()?;
    let trimmed = line.strip_suffix('\r').unwrap_or(line);
    if trimmed.is_empty() {
        return None;
    }
    let filter = serde_json::from_str::<EvidenceFilter<'_>>(trimmed).ok()?;
    if let Some(expected) = query.session_id {
        if filter.session_id.as_ref().map(|value| value.0.as_ref()) != Some(expected) {
            return None;
        }
    }
    let matches_root = if let Some(&cached) = cwd_matches.get(filter.cwd.as_ref()) {
        cached
    } else {
        let found = workspace_root_from_within(Path::new(filter.cwd.as_ref()), query.bound)
            .as_deref()
            == Some(query.root);
        cwd_matches.insert(filter.cwd.into_owned(), found);
        found
    };
    if !matches_root {
        return None;
    }
    serde_json::from_str::<VerificationEvidence>(trimmed).ok()
}

fn scan_chunk_reverse(
    chunk: &[u8],
    carry_rev: &mut Vec<u8>,
    query: &StatusQuery<'_>,
    cwd_matches: &mut HashMap<String, bool>,
) -> Option<VerificationEvidence> {
    let mut end = chunk.len();
    while let Some(nl) = chunk[..end].iter().rposition(|&b| b == b'\n') {
        let segment = &chunk[nl + 1..end];
        let found = if carry_rev.is_empty() {
            parse_matching_evidence(segment, query, cwd_matches)
        } else {
            carry_rev.extend(segment.iter().rev().copied());
            carry_rev.reverse();
            let parsed = parse_matching_evidence(carry_rev, query, cwd_matches);
            carry_rev.clear();
            parsed
        };
        if found.is_some() {
            return found;
        }
        end = nl;
    }
    carry_rev.extend(chunk[..end].iter().rev().copied());
    None
}

fn find_latest_evidence_with_chunk_size(
    file: &mut fs::File,
    query: &StatusQuery<'_>,
    cwd_matches: &mut HashMap<String, bool>,
    chunk_size: usize,
) -> std::io::Result<Option<VerificationEvidence>> {
    let mut pos = file.seek(SeekFrom::End(0))?;
    let mut chunk = vec![0u8; pos.min(chunk_size as u64) as usize];
    let mut carry_rev: Vec<u8> = Vec::new();
    while pos > 0 {
        let read_len = pos.min(chunk.len() as u64) as usize;
        pos -= read_len as u64;
        file.seek(SeekFrom::Start(pos))?;
        file.read_exact(&mut chunk[..read_len])?;
        if let Some(found) =
            scan_chunk_reverse(&chunk[..read_len], &mut carry_rev, query, cwd_matches)
        {
            return Ok(Some(found));
        }
    }
    if !carry_rev.is_empty() {
        carry_rev.reverse();
        return Ok(parse_matching_evidence(&carry_rev, query, cwd_matches));
    }
    Ok(None)
}

fn verification_status_impl(
    session_id: Option<&str>,
    cwd: Option<&Path>,
    bound: Option<&Path>,
) -> VerificationStatus {
    let canonical_cwd = canonical_path(&cwd_or_current(cwd));
    let Some(root) = workspace_root_from_canonical(&canonical_cwd, bound) else {
        return VerificationStatus {
            status: "not_applicable".to_string(),
            evidence: None,
        };
    };
    let query_session = session_id.map(str::trim).filter(|value| !value.is_empty());

    let path = verification_ledger_path();
    let Ok(mut file) = std::fs::File::open(path) else {
        return status_from_evidence(None);
    };

    let query = StatusQuery {
        root: &root,
        bound,
        session_id: query_session,
    };
    let mut cwd_matches = HashMap::new();
    if let Some(key) = canonical_cwd.to_str() {
        cwd_matches.insert(key.to_owned(), true);
    }

    let best = find_latest_evidence_with_chunk_size(
        &mut file,
        &query,
        &mut cwd_matches,
        REVERSE_READ_CHUNK_BYTES,
    )
    .ok()
    .flatten();
    status_from_evidence(best)
}

#[cfg(test)]
#[path = "verification_evidence_tests.rs"]
mod tests;
