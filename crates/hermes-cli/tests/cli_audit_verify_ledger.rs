//! Integration tests for offline `reformed audit verify-ledger` CLI command (C2C-3).

use std::fs;
use std::process::Command;

use hermes_core::audit_ledger::canonical_checkpoint_json;
use hermes_core::audit_ledger::store::FileDecisionLedger;
use hermes_core::authority::{
    ActionKind, ApprovalPolicy, AuthorityDecision, AuthorityDecisionSink, DecisionOutcome,
    DecisionReason, ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy,
    PolicyRevision, PolicyRule, PrincipalId, PrincipalKind, ProfileId, RequestId, RequestScope,
    TargetDescriptor,
};

fn build_sample_ledger(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let ledger_path = dir.join("refusal-ledger.ndjson");
    let ledger = FileDecisionLedger::open(ledger_path.clone(), "ledger:cli-test").unwrap();
    let auth = ExecutionAuthority::new(
        ExecutionOrigin::Cron,
        PrincipalId::opaque(PrincipalKind::Cron, "job-1"),
        ProfileId::default_profile(),
        ExecutionAttendance::Unattended,
        ApprovalPolicy::Strict,
        NetworkPolicy::LocalOnly,
    );
    let decision = AuthorityDecision::from_authority(
        &auth,
        RequestId::opaque(RequestScope::Req, "cli-1"),
        ActionKind::ShipCode,
        TargetDescriptor::ShipCodeGitPush,
        DecisionOutcome::Denied,
        PolicyRule::UnattendedShipCode,
        PolicyRevision::V1,
        DecisionReason::InteractiveApprovalRequired,
    );
    ledger.record(&decision).unwrap();

    let cp = ledger.checkpoint().unwrap();
    let cp_path = dir.join("trusted-checkpoint.json");
    fs::write(&cp_path, canonical_checkpoint_json(&cp).unwrap()).unwrap();
    (ledger_path, cp_path)
}

#[test]
fn cli_audit_verify_ledger_offline_json_anchored_and_tamper_exit_codes() {
    let dir = tempfile::tempdir().unwrap();
    let (ledger_path, cp_path) = build_sample_ledger(dir.path());
    let bin = env!("CARGO_BIN_EXE_reformed");

    // 1. Unanchored verification succeeds (exit 0) and marks authenticity_verified = false.
    let unanchored = Command::new(bin)
        .args(["audit", "verify-ledger"])
        .arg(&ledger_path)
        .arg("--json")
        .output()
        .expect("run reformed audit verify-ledger");
    assert!(
        unanchored.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&unanchored.stderr)
    );
    let v: serde_json::Value = serde_json::from_slice(&unanchored.stdout).unwrap();
    assert_eq!(v["valid"], true);
    assert_eq!(v["authenticity_verified"], false);
    assert_eq!(v["reason_code"], "ok_unanchored");

    // 2. Anchored verification with matching checkpoint succeeds (exit 0) and proves authenticity.
    let anchored = Command::new(bin)
        .args(["audit", "verify-ledger"])
        .arg(&ledger_path)
        .arg("--expected-checkpoint")
        .arg(&cp_path)
        .arg("--json")
        .output()
        .expect("run anchored verify-ledger");
    assert!(anchored.status.success());
    let v2: serde_json::Value = serde_json::from_slice(&anchored.stdout).unwrap();
    assert_eq!(v2["valid"], true);
    assert_eq!(v2["authenticity_verified"], true);
    assert_eq!(v2["reason_code"], "ok_anchored");

    // 3. Tampered ledger exits non-zero with deterministic reason_code.
    let raw = fs::read_to_string(&ledger_path).unwrap();
    let tampered_raw = raw.replacen("\"decision\":\"denied\"", "\"decision\":\"approved\"", 1);
    assert_ne!(tampered_raw, raw);
    fs::write(&ledger_path, tampered_raw).unwrap();
    let tampered = Command::new(bin)
        .args(["audit", "verify-ledger"])
        .arg(&ledger_path)
        .arg("--json")
        .output()
        .expect("run tampered verify-ledger");
    assert!(!tampered.status.success());
    let v3: serde_json::Value = serde_json::from_slice(&tampered.stdout).unwrap();
    assert_eq!(v3["valid"], false);
    assert_eq!(v3["reason_code"], "entry_hash_mismatch");

    // 4. Missing checkpoint file exits non-zero.
    let missing_cp = Command::new(bin)
        .args(["audit", "verify-ledger"])
        .arg(&ledger_path)
        .arg("--expected-checkpoint")
        .arg(dir.path().join("does-not-exist.json"))
        .arg("--json")
        .output()
        .expect("run missing checkpoint");
    assert!(!missing_cp.status.success());

    // 5. Direct in-process coverage of human-readable and checkpoint error formatting.
    let dir2 = tempfile::tempdir().unwrap();
    let (lp2, cp2) = build_sample_ledger(dir2.path());
    let (code_u, out_u) = hermes_cli::commands::run_verify_ledger(&lp2, None, false);
    assert_eq!(code_u, 0);
    assert!(out_u.contains("PASS") && out_u.contains("unanchored"));

    let (code_a, out_a) = hermes_cli::commands::run_verify_ledger(&lp2, Some(&cp2), false);
    assert_eq!(code_a, 0);
    assert!(out_a.contains("PASS (anchored)"));

    let (code_miss, out_miss) =
        hermes_cli::commands::run_verify_ledger(&lp2, Some(&dir2.path().join("nope.json")), true);
    assert_eq!(code_miss, 2);
    assert!(out_miss.contains("checkpoint_read_error"));

    let bad_cp = dir2.path().join("bad-cp.json");
    fs::write(&bad_cp, "not-json").unwrap();
    let (code_parse, out_parse) =
        hermes_cli::commands::run_verify_ledger(&lp2, Some(&bad_cp), false);
    assert_eq!(code_parse, 2);
    assert!(out_parse.contains("FAIL") && out_parse.contains("checkpoint_parse_error"));
}
