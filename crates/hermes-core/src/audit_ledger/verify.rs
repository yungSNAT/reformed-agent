//! Independent offline verifier for canonical NDJSON decision ledgers (C2C-3).
//!
//! Operates strictly on raw ledger bytes, optional content-addressed artifacts beneath
//! the export root, and an optional independently trusted external checkpoint. Performs
//! zero network, provider, credential, or agent-loop initialisation.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    canonical_record_line, compute_entry_hash, is_valid_sha256_hex, validate_record_fields,
    ArtifactRef, LedgerCheckpoint, LedgerRecord, GENESIS_PREV_HASH, LEDGER_SCHEMA_VERSION,
    MAX_RECORD_BYTES,
};

/// Machine-readable verification report returned by [`verify_ledger_file`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationReport {
    pub valid: bool,
    pub authenticity_verified: bool,
    pub ledger_id: Option<String>,
    pub record_count: u64,
    pub last_seq: u64,
    pub head_hash: Option<String>,
    pub artifacts_checked: u64,
    pub reason_code: String,
    pub message: String,
}

impl VerificationReport {
    fn failed(
        reason_code: impl Into<String>,
        message: impl Into<String>,
        record_count: u64,
        last_seq: u64,
        ledger_id: Option<String>,
        head_hash: Option<String>,
        artifacts_checked: u64,
    ) -> Self {
        Self {
            valid: false,
            authenticity_verified: false,
            ledger_id,
            record_count,
            last_seq,
            head_hash,
            artifacts_checked,
            reason_code: reason_code.into(),
            message: message.into(),
        }
    }
}

/// Independently verifies a canonical NDJSON decision ledger file and its referenced
/// content-addressed artifacts (`<ledger_dir>/artifacts/sha256/<digest>`), optionally
/// anchoring authenticity and completeness against an externally trusted checkpoint.
pub fn verify_ledger_file(
    ledger_path: &Path,
    expected_checkpoint: Option<&LedgerCheckpoint>,
) -> VerificationReport {
    let raw = match std::fs::read(ledger_path) {
        Ok(bytes) => bytes,
        Err(e) => {
            return VerificationReport::failed(
                "ledger_read_error",
                format!("failed to read ledger: {e}"),
                0,
                0,
                None,
                None,
                0,
            );
        }
    };
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return VerificationReport::failed(
            "utf8_bom_prohibited",
            "ledger must be UTF-8 without BOM",
            0,
            0,
            None,
            None,
            0,
        );
    }
    if raw.contains(&b'\r') {
        return VerificationReport::failed(
            "crlf_prohibited",
            "ledger must use LF line delimiters only",
            0,
            0,
            None,
            None,
            0,
        );
    }
    let text = match std::str::from_utf8(&raw) {
        Ok(s) => s,
        Err(e) => {
            return VerificationReport::failed(
                "invalid_utf8",
                format!("ledger is not valid UTF-8: {e}"),
                0,
                0,
                None,
                None,
                0,
            );
        }
    };
    if text.is_empty() {
        return match expected_checkpoint {
            Some(cp) => VerificationReport::failed(
                "checkpoint_mismatch",
                format!(
                    "ledger is empty but expected checkpoint requires last_seq={}",
                    cp.last_seq
                ),
                0,
                0,
                None,
                None,
                0,
            ),
            None => VerificationReport {
                valid: true,
                authenticity_verified: false,
                ledger_id: None,
                record_count: 0,
                last_seq: 0,
                head_hash: None,
                artifacts_checked: 0,
                reason_code: "ok_empty_unanchored".to_string(),
                message: "Empty ledger verified. Authenticity and completeness against an external checkpoint remain unverified.".to_string(),
            },
        };
    }
    if !text.ends_with('\n') {
        return VerificationReport::failed(
            "partial_final_record",
            "ledger does not terminate with LF (partial or truncated final record)",
            0,
            0,
            None,
            None,
            0,
        );
    }

    let export_root = ledger_path.parent().unwrap_or_else(|| Path::new("."));
    let mut expected_seq: u64 = 1;
    let mut expected_prev = GENESIS_PREV_HASH.to_string();
    let mut ledger_id: Option<String> = None;
    let mut head_hash: Option<String> = None;
    let mut artifacts_checked: u64 = 0;

    for (idx, line) in text[..text.len() - 1].split('\n').enumerate() {
        let line_no = idx + 1;
        if line.is_empty() {
            return VerificationReport::failed(
                "blank_line",
                format!("blank line at record {line_no}"),
                expected_seq - 1,
                expected_seq - 1,
                ledger_id,
                head_hash,
                artifacts_checked,
            );
        }
        if line.len() > MAX_RECORD_BYTES {
            return VerificationReport::failed(
                "record_too_large",
                format!("record {line_no} exceeds {MAX_RECORD_BYTES} bytes"),
                expected_seq - 1,
                expected_seq - 1,
                ledger_id,
                head_hash,
                artifacts_checked,
            );
        }
        if let Err(err) = reject_duplicate_json_keys(line) {
            return VerificationReport::failed(
                "duplicate_json_key",
                format!("record {line_no}: {err}"),
                expected_seq - 1,
                expected_seq - 1,
                ledger_id,
                head_hash,
                artifacts_checked,
            );
        }
        let record: LedgerRecord = match serde_json::from_str(line) {
            Ok(rec) => rec,
            Err(e) => {
                return VerificationReport::failed(
                    "malformed_record",
                    format!("record {line_no} failed schema v1 parse: {e}"),
                    expected_seq - 1,
                    expected_seq - 1,
                    ledger_id,
                    head_hash,
                    artifacts_checked,
                );
            }
        };
        if let Err(err) = validate_record_fields(&record) {
            return VerificationReport::failed(
                "invalid_record_field",
                format!("record {line_no}: {err}"),
                expected_seq - 1,
                expected_seq - 1,
                ledger_id,
                head_hash,
                artifacts_checked,
            );
        }
        if let Some(ref existing_id) = ledger_id {
            if existing_id != &record.ledger_id {
                return VerificationReport::failed(
                    "ledger_id_mismatch",
                    format!(
                        "record {line_no} ledger_id '{}' != '{}'",
                        record.ledger_id, existing_id
                    ),
                    expected_seq - 1,
                    expected_seq - 1,
                    ledger_id,
                    head_hash,
                    artifacts_checked,
                );
            }
        } else {
            ledger_id = Some(record.ledger_id.clone());
        }
        if record.seq != expected_seq {
            return VerificationReport::failed(
                "sequence_gap",
                format!(
                    "record {line_no} has seq={} (expected contiguous seq={expected_seq})",
                    record.seq
                ),
                expected_seq - 1,
                expected_seq - 1,
                ledger_id,
                head_hash,
                artifacts_checked,
            );
        }
        if record.prev_hash != expected_prev {
            return VerificationReport::failed(
                "prev_hash_mismatch",
                format!("record {line_no} prev_hash does not match preceding entry_hash"),
                expected_seq - 1,
                expected_seq - 1,
                ledger_id,
                head_hash,
                artifacts_checked,
            );
        }
        let recomputed = match compute_entry_hash(&record) {
            Ok(h) => h,
            Err(err) => {
                return VerificationReport::failed(
                    "hash_computation_error",
                    format!("record {line_no}: {err}"),
                    expected_seq - 1,
                    expected_seq - 1,
                    ledger_id,
                    head_hash,
                    artifacts_checked,
                );
            }
        };
        if record.entry_hash != recomputed {
            return VerificationReport::failed(
                "entry_hash_mismatch",
                format!("record {line_no} entry_hash mismatch"),
                expected_seq - 1,
                expected_seq - 1,
                ledger_id,
                head_hash,
                artifacts_checked,
            );
        }
        let expected_canonical = match canonical_record_line(&record) {
            Ok(s) => s,
            Err(err) => {
                return VerificationReport::failed(
                    "canonical_encode_error",
                    format!("record {line_no}: {err}"),
                    expected_seq - 1,
                    expected_seq - 1,
                    ledger_id,
                    head_hash,
                    artifacts_checked,
                );
            }
        };
        if line != expected_canonical {
            return VerificationReport::failed(
                "non_canonical_record",
                format!("record {line_no} raw bytes do not match RFC 8785 canonical JSON"),
                expected_seq - 1,
                expected_seq - 1,
                ledger_id,
                head_hash,
                artifacts_checked,
            );
        }
        for art in &record.artifacts {
            if let Err((code, msg)) = verify_artifact(export_root, art) {
                return VerificationReport::failed(
                    code,
                    format!("record {line_no}: {msg}"),
                    expected_seq - 1,
                    expected_seq - 1,
                    ledger_id,
                    head_hash,
                    artifacts_checked,
                );
            }
            artifacts_checked += 1;
        }
        expected_prev = record.entry_hash.clone();
        head_hash = Some(record.entry_hash);
        expected_seq += 1;
    }

    let last_seq = expected_seq - 1;
    if let Some(cp) = expected_checkpoint {
        if cp.schema_version != LEDGER_SCHEMA_VERSION
            || !is_valid_sha256_hex(&cp.head_hash)
            || ledger_id.as_deref() != Some(cp.ledger_id.as_str())
            || last_seq != cp.last_seq
            || head_hash.as_deref() != Some(cp.head_hash.as_str())
        {
            return VerificationReport::failed(
                "checkpoint_mismatch",
                "ledger head does not match expected external checkpoint",
                last_seq,
                last_seq,
                ledger_id,
                head_hash,
                artifacts_checked,
            );
        }
        return VerificationReport {
            valid: true,
            authenticity_verified: true,
            ledger_id,
            record_count: last_seq,
            last_seq,
            head_hash,
            artifacts_checked,
            reason_code: "ok_anchored".to_string(),
            message: "Internal integrity and external checkpoint match verified.".to_string(),
        };
    }

    VerificationReport {
        valid: true,
        authenticity_verified: false,
        ledger_id,
        record_count: last_seq,
        last_seq,
        head_hash,
        artifacts_checked,
        reason_code: "ok_unanchored".to_string(),
        message: "Internal integrity established. Authenticity and completeness against an external checkpoint remain unverified.".to_string(),
    }
}

fn verify_artifact(export_root: &Path, art: &ArtifactRef) -> Result<(), (&'static str, String)> {
    let artifacts_dir = export_root.join("artifacts");
    let sha_dir = artifacts_dir.join("sha256");
    let art_path = sha_dir.join(&art.sha256);

    for ancestor in [&artifacts_dir, &sha_dir, &art_path] {
        let meta = std::fs::symlink_metadata(ancestor).map_err(|e| {
            (
                "artifact_missing",
                format!("artifact {} unavailable: {e}", art.sha256),
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err((
                "artifact_symlink_prohibited",
                format!("artifact path {} must not traverse symlinks", art.sha256),
            ));
        }
    }
    let meta = std::fs::symlink_metadata(&art_path)
        .map_err(|e| ("artifact_missing", format!("artifact metadata error: {e}")))?;
    if !meta.file_type().is_file() {
        return Err((
            "artifact_not_regular_file",
            format!("artifact {} is not a regular file", art.sha256),
        ));
    }
    let mut file = File::open(&art_path)
        .map_err(|e| ("artifact_read_error", format!("open artifact failed: {e}")))?;
    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;
    let mut buf = [0u8; 8192];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| ("artifact_read_error", format!("read artifact failed: {e}")))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total_bytes = total_bytes.saturating_add(n as u64);
    }
    let actual_digest = super::encode_lower_hex(&hasher.finalize());
    if total_bytes != art.byte_length {
        return Err((
            "artifact_length_mismatch",
            format!(
                "artifact {} byte_length mismatch (expected {}, got {total_bytes})",
                art.sha256, art.byte_length
            ),
        ));
    }
    if actual_digest != art.sha256 {
        return Err((
            "artifact_digest_mismatch",
            format!("artifact {} sha256 mismatch", art.sha256),
        ));
    }
    Ok(())
}

/// Scans a raw JSON line to reject duplicate object keys before `serde_json` deduplicates them.
fn reject_duplicate_json_keys(input: &str) -> Result<(), String> {
    let bytes = input.as_bytes();
    let mut pos = 0;
    scan_value(bytes, &mut pos)?;
    skip_ws(bytes, &mut pos);
    if pos != bytes.len() {
        return Err("trailing characters after JSON object".into());
    }
    Ok(())
}

fn skip_ws(b: &[u8], pos: &mut usize) {
    while *pos < b.len() && matches!(b[*pos], b' ' | b'\t' | b'\n' | b'\r') {
        *pos += 1;
    }
}

fn scan_string(b: &[u8], pos: &mut usize) -> Result<String, String> {
    if b.get(*pos) != Some(&b'"') {
        return Err("expected string".into());
    }
    let start = *pos;
    *pos += 1;
    while *pos < b.len() {
        match b[*pos] {
            b'\\' => *pos += 2,
            b'"' => {
                *pos += 1;
                let slice = std::str::from_utf8(&b[start..*pos]).map_err(|e| e.to_string())?;
                return serde_json::from_str(slice).map_err(|e| e.to_string());
            }
            _ => *pos += 1,
        }
    }
    Err("unterminated JSON string".into())
}

fn scan_value(b: &[u8], pos: &mut usize) -> Result<(), String> {
    skip_ws(b, pos);
    match b.get(*pos) {
        Some(b'{') => {
            *pos += 1;
            let mut seen = HashSet::new();
            skip_ws(b, pos);
            if b.get(*pos) == Some(&b'}') {
                *pos += 1;
                return Ok(());
            }
            loop {
                skip_ws(b, pos);
                let key = scan_string(b, pos)?;
                if !seen.insert(key.clone()) {
                    return Err(format!("duplicate JSON key '{key}'"));
                }
                skip_ws(b, pos);
                if b.get(*pos) != Some(&b':') {
                    return Err("expected ':' after object key".into());
                }
                *pos += 1;
                scan_value(b, pos)?;
                skip_ws(b, pos);
                match b.get(*pos) {
                    Some(b',') => *pos += 1,
                    Some(b'}') => {
                        *pos += 1;
                        return Ok(());
                    }
                    _ => return Err("expected ',' or '}' in object".into()),
                }
            }
        }
        Some(b'[') => {
            *pos += 1;
            skip_ws(b, pos);
            if b.get(*pos) == Some(&b']') {
                *pos += 1;
                return Ok(());
            }
            loop {
                scan_value(b, pos)?;
                skip_ws(b, pos);
                match b.get(*pos) {
                    Some(b',') => *pos += 1,
                    Some(b']') => {
                        *pos += 1;
                        return Ok(());
                    }
                    _ => return Err("expected ',' or ']' in array".into()),
                }
            }
        }
        Some(b'"') => {
            scan_string(b, pos)?;
            Ok(())
        }
        Some(_) => {
            while *pos < b.len() && !matches!(b[*pos], b',' | b'}' | b']' | b' ' | b'\t') {
                *pos += 1;
            }
            Ok(())
        }
        None => Err("unexpected end of JSON".into()),
    }
}
