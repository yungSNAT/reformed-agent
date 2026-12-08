//! Independent offline audit ledger verification CLI handler (C2C-3).
//!
//! Performs zero provider, credential, network, config-home, or agent-loop initialisation.

use std::path::Path;

use hermes_core::audit_ledger::verify::{verify_ledger_file, VerificationReport};
use hermes_core::audit_ledger::LedgerCheckpoint;

/// Runs offline ledger verification and returns `(exit_code, formatted_stdout)`.
pub fn run_verify_ledger(
    ledger_path: &Path,
    expected_checkpoint_path: Option<&Path>,
    json_output: bool,
) -> (i32, String) {
    let checkpoint = match expected_checkpoint_path {
        Some(cp_path) => match std::fs::read_to_string(cp_path) {
            Ok(raw) => match serde_json::from_str::<LedgerCheckpoint>(&raw) {
                Ok(cp) => Some(cp),
                Err(e) => {
                    let report = VerificationReport {
                        valid: false,
                        authenticity_verified: false,
                        ledger_id: None,
                        record_count: 0,
                        last_seq: 0,
                        head_hash: None,
                        artifacts_checked: 0,
                        reason_code: "checkpoint_parse_error".to_string(),
                        message: format!("failed to parse expected checkpoint JSON: {e}"),
                    };
                    return (2, format_report(&report, json_output));
                }
            },
            Err(e) => {
                let report = VerificationReport {
                    valid: false,
                    authenticity_verified: false,
                    ledger_id: None,
                    record_count: 0,
                    last_seq: 0,
                    head_hash: None,
                    artifacts_checked: 0,
                    reason_code: "checkpoint_read_error".to_string(),
                    message: format!("failed to read expected checkpoint file: {e}"),
                };
                return (2, format_report(&report, json_output));
            }
        },
        None => None,
    };

    let report = verify_ledger_file(ledger_path, checkpoint.as_ref());
    let exit_code = if report.valid { 0 } else { 1 };
    (exit_code, format_report(&report, json_output))
}

fn format_report(report: &VerificationReport, json_output: bool) -> String {
    if json_output {
        return serde_json::to_string(report).unwrap_or_else(|_| {
            "{\"valid\":false,\"reason_code\":\"serialize_error\"}".to_string()
        });
    }
    let status = if report.valid { "PASS" } else { "FAIL" };
    let auth_line = if report.authenticity_verified {
        "External checkpoint: PASS (anchored)"
    } else {
        "External checkpoint: Not supplied (unanchored)"
    };
    format!(
        "Decision ledger verification: {status}\nRecords: {}\nLast seq: {}\nArtifacts checked: {}\n{auth_line}\nReason code: {}\n{}",
        report.record_count,
        report.last_seq,
        report.artifacts_checked,
        report.reason_code,
        report.message
    )
}
