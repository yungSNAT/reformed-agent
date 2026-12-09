//! Independent offline verifier for canonical NDJSON decision ledgers (C2C-3).
//!
//! Operates strictly on raw ledger bytes, optional content-addressed artifacts beneath
//! the export root, and an optional independently trusted external checkpoint. Performs
//! zero network, provider, credential, or agent-loop initialisation.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::json_scan::reject_duplicate_json_keys;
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
    fn failed_empty(reason_code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            valid: false,
            authenticity_verified: false,
            ledger_id: None,
            record_count: 0,
            last_seq: 0,
            head_hash: None,
            artifacts_checked: 0,
            reason_code: reason_code.into(),
            message: message.into(),
        }
    }
}

struct VerifyState {
    expected_seq: u64,
    expected_prev: String,
    ledger_id: Option<String>,
    head_hash: Option<String>,
    artifacts_checked: u64,
}

impl VerifyState {
    fn new() -> Self {
        Self {
            expected_seq: 1,
            expected_prev: GENESIS_PREV_HASH.to_string(),
            ledger_id: None,
            head_hash: None,
            artifacts_checked: 0,
        }
    }

    fn fail(
        self,
        reason_code: impl Into<String>,
        message: impl Into<String>,
    ) -> VerificationReport {
        let count = self.expected_seq - 1;
        VerificationReport {
            valid: false,
            authenticity_verified: false,
            ledger_id: self.ledger_id,
            record_count: count,
            last_seq: count,
            head_hash: self.head_hash,
            artifacts_checked: self.artifacts_checked,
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
            return VerificationReport::failed_empty(
                "ledger_read_error",
                format!("failed to read ledger: {e}"),
            );
        }
    };
    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return VerificationReport::failed_empty(
            "utf8_bom_prohibited",
            "ledger must be UTF-8 without BOM",
        );
    }
    if raw.contains(&b'\r') {
        return VerificationReport::failed_empty(
            "crlf_prohibited",
            "ledger must use LF line delimiters only",
        );
    }
    let text = match std::str::from_utf8(&raw) {
        Ok(s) => s,
        Err(e) => {
            return VerificationReport::failed_empty(
                "invalid_utf8",
                format!("ledger is not valid UTF-8: {e}"),
            );
        }
    };
    if text.is_empty() {
        return match expected_checkpoint {
            Some(cp) => VerificationReport::failed_empty(
                "checkpoint_mismatch",
                format!(
                    "ledger is empty but expected checkpoint requires last_seq={}",
                    cp.last_seq
                ),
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
        return VerificationReport::failed_empty(
            "partial_final_record",
            "ledger does not terminate with LF (partial or truncated final record)",
        );
    }

    let export_root = ledger_path.parent().unwrap_or_else(|| Path::new("."));
    let mut state = VerifyState::new();

    for (idx, line) in text[..text.len() - 1].split('\n').enumerate() {
        let line_no = idx + 1;
        if line.is_empty() {
            return state.fail("blank_line", format!("blank line at record {line_no}"));
        }
        if line.len() > MAX_RECORD_BYTES {
            return state.fail(
                "record_too_large",
                format!("record {line_no} exceeds {MAX_RECORD_BYTES} bytes"),
            );
        }
        if let Err(err) = reject_duplicate_json_keys(line) {
            return state.fail("duplicate_json_key", format!("record {line_no}: {err}"));
        }
        let record: LedgerRecord = match serde_json::from_str(line) {
            Ok(rec) => rec,
            Err(e) => {
                return state.fail(
                    "malformed_record",
                    format!("record {line_no} failed schema v1 parse: {e}"),
                );
            }
        };
        if let Err(err) = validate_record_fields(&record) {
            return state.fail("invalid_record_field", format!("record {line_no}: {err}"));
        }
        if let Some(ref existing_id) = state.ledger_id {
            if existing_id != &record.ledger_id {
                let msg = format!(
                    "record {line_no} ledger_id '{}' != '{}'",
                    record.ledger_id, existing_id
                );
                return state.fail("ledger_id_mismatch", msg);
            }
        } else {
            state.ledger_id = Some(record.ledger_id.clone());
        }
        if record.seq != state.expected_seq {
            let msg = format!(
                "record {line_no} has seq={} (expected contiguous seq={})",
                record.seq, state.expected_seq
            );
            return state.fail("sequence_gap", msg);
        }
        if record.prev_hash != state.expected_prev {
            return state.fail(
                "prev_hash_mismatch",
                format!("record {line_no} prev_hash does not match preceding entry_hash"),
            );
        }
        let recomputed = compute_entry_hash(&record).unwrap_or_default();
        if record.entry_hash != recomputed {
            return state.fail(
                "entry_hash_mismatch",
                format!("record {line_no} entry_hash mismatch"),
            );
        }
        let expected_canonical = canonical_record_line(&record).unwrap_or_default();
        if line != expected_canonical {
            return state.fail(
                "non_canonical_record",
                format!("record {line_no} raw bytes do not match RFC 8785 canonical JSON"),
            );
        }
        for art in &record.artifacts {
            if let Err((code, msg)) = verify_artifact(export_root, art) {
                return state.fail(code, format!("record {line_no}: {msg}"));
            }
            state.artifacts_checked += 1;
        }
        state.expected_prev = record.entry_hash.clone();
        state.head_hash = Some(record.entry_hash);
        state.expected_seq += 1;
    }

    let last_seq = state.expected_seq - 1;
    if let Some(cp) = expected_checkpoint {
        if cp.schema_version != LEDGER_SCHEMA_VERSION
            || !is_valid_sha256_hex(&cp.head_hash)
            || state.ledger_id.as_deref() != Some(cp.ledger_id.as_str())
            || last_seq != cp.last_seq
            || state.head_hash.as_deref() != Some(cp.head_hash.as_str())
        {
            return state.fail(
                "checkpoint_mismatch",
                "ledger head does not match expected external checkpoint",
            );
        }
        return VerificationReport {
            valid: true,
            authenticity_verified: true,
            ledger_id: state.ledger_id,
            record_count: last_seq,
            last_seq,
            head_hash: state.head_hash,
            artifacts_checked: state.artifacts_checked,
            reason_code: "ok_anchored".to_string(),
            message: "Internal integrity and external checkpoint match verified.".to_string(),
        };
    }

    VerificationReport {
        valid: true,
        authenticity_verified: false,
        ledger_id: state.ledger_id,
        record_count: last_seq,
        last_seq,
        head_hash: state.head_hash,
        artifacts_checked: state.artifacts_checked,
        reason_code: "ok_unanchored".to_string(),
        message: "Internal integrity established. Authenticity and completeness against an external checkpoint remain unverified.".to_string(),
    }
}

fn hash_artifact_io(art_path: &Path) -> std::io::Result<(String, u64)> {
    let mut file = File::open(art_path)?;
    let mut hasher = Sha256::new();
    let mut total_bytes: u64 = 0;
    let mut buf = [0u8; 8192];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total_bytes = total_bytes.saturating_add(n as u64);
    }
    Ok((super::encode_lower_hex(&hasher.finalize()), total_bytes))
}

fn verify_artifact(export_root: &Path, art: &ArtifactRef) -> Result<(), (&'static str, String)> {
    let artifacts_dir = export_root.join("artifacts");
    let sha_dir = artifacts_dir.join("sha256");
    let art_path = sha_dir.join(&art.sha256);

    let mut leaf_meta = None;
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
        leaf_meta = Some(meta);
    }
    if !leaf_meta.is_some_and(|m| m.file_type().is_file()) {
        return Err((
            "artifact_not_regular_file",
            format!("artifact {} is not a regular file", art.sha256),
        ));
    }
    let (actual_digest, total_bytes) = hash_artifact_io(&art_path)
        .map_err(|e| ("artifact_read_error", format!("read artifact failed: {e}")))?;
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
