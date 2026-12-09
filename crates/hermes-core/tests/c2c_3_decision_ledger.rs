//! Integration tests for C2C-3 canonical NDJSON decision ledger, content-addressed
//! artifacts, external checkpoint anchoring, concurrency, and fail-closed verification.

use std::fs;
use std::sync::{Arc, Barrier};
use std::thread;

use hermes_core::audit_ledger::store::FileDecisionLedger;
use hermes_core::audit_ledger::verify::verify_ledger_file;
use hermes_core::audit_ledger::{canonical_checkpoint_json, to_canonical_json, GENESIS_PREV_HASH};
use hermes_core::authority::{
    ActionKind, ApprovalPolicy, AuthorityDecision, AuthorityDecisionSink, DecisionOutcome,
    DecisionReason, ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy,
    PolicyRevision, PolicyRule, PrincipalId, PrincipalKind, ProfileId, RequestId, RequestScope,
    TargetDescriptor,
};

fn sample_decision(req: &str, outcome: DecisionOutcome) -> AuthorityDecision {
    let auth = ExecutionAuthority::new(
        ExecutionOrigin::Cron,
        PrincipalId::opaque(PrincipalKind::Cron, "nightly"),
        ProfileId::default_profile(),
        ExecutionAttendance::Unattended,
        ApprovalPolicy::Strict,
        NetworkPolicy::Restricted,
    );
    AuthorityDecision::from_authority(
        &auth,
        RequestId::opaque(RequestScope::Req, req),
        ActionKind::ShipCode,
        TargetDescriptor::ShipCodeGitPush,
        outcome,
        PolicyRule::UnattendedShipCode,
        PolicyRevision::V1,
        DecisionReason::InteractiveApprovalRequired,
    )
}

#[test]
fn canonical_json_golden_vector_and_float_rejection() {
    let v = serde_json::json!({"b": 1, "a": "x\n\"y\"", "c": [true, null, -5]});
    let canon = to_canonical_json(&v).expect("canonical encode");
    assert_eq!(canon, r#"{"a":"x\n\"y\"","b":1,"c":[true,null,-5]}"#);

    let with_float = serde_json::json!({"x": 1.5});
    assert!(to_canonical_json(&with_float).is_err());
}

#[test]
fn ledger_roundtrip_artifacts_and_external_checkpoint_anchoring() {
    let dir = tempfile::tempdir().unwrap();
    let ledger_path = dir.path().join("refusal-ledger.ndjson");
    let ledger = FileDecisionLedger::open(ledger_path.clone(), "ledger:prod-1").unwrap();

    let art = ledger
        .store_artifact("verification_output", b"all tests passed\n")
        .unwrap();
    let r1 = ledger
        .append_decision(
            &sample_decision("req-1", DecisionOutcome::Denied),
            vec![art],
        )
        .unwrap();
    assert_eq!(r1.seq, 1);
    assert_eq!(r1.prev_hash, GENESIS_PREV_HASH);

    ledger
        .record(&sample_decision("req-2", DecisionOutcome::Escalated))
        .unwrap();

    // Unanchored verification establishes structural validity, NOT external authenticity.
    let unanchored = verify_ledger_file(&ledger_path, None);
    assert!(unanchored.valid);
    assert!(!unanchored.authenticity_verified);
    assert_eq!(unanchored.record_count, 2);
    assert_eq!(unanchored.artifacts_checked, 1);

    // Anchored verification against trusted external checkpoint proves authenticity.
    let cp = ledger.checkpoint().unwrap();
    assert!(canonical_checkpoint_json(&cp)
        .unwrap()
        .contains("\"last_seq\":2"));
    let anchored = verify_ledger_file(&ledger_path, Some(&cp));
    assert!(anchored.valid && anchored.authenticity_verified);
    assert_eq!(anchored.reason_code, "ok_anchored");

    // Truncating the final record is caught by the external checkpoint.
    let raw = fs::read_to_string(&ledger_path).unwrap();
    let first_line_only = format!("{}\n", raw.lines().next().unwrap());
    fs::write(&ledger_path, &first_line_only).unwrap();
    let after_trunc = verify_ledger_file(&ledger_path, Some(&cp));
    assert!(!after_trunc.valid);
    assert_eq!(after_trunc.reason_code, "checkpoint_mismatch");
}

#[test]
fn verifier_detects_tampering_non_canonical_bom_duplicate_keys_and_corrupt_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let ledger_path = dir.path().join("refusal-ledger.ndjson");
    let ledger = FileDecisionLedger::open(ledger_path.clone(), "ledger:tamper").unwrap();
    let art = ledger
        .store_artifact("verification_output", b"evidence-bytes")
        .unwrap();
    ledger
        .append_decision(
            &sample_decision("req-1", DecisionOutcome::Denied),
            vec![art.clone()],
        )
        .unwrap();
    ledger
        .append_decision(&sample_decision("req-2", DecisionOutcome::Denied), vec![])
        .unwrap();
    let good_bytes = fs::read(&ledger_path).unwrap();

    // 1. UTF-8 BOM rejected.
    let mut with_bom = vec![0xEF, 0xBB, 0xBF];
    with_bom.extend_from_slice(&good_bytes);
    fs::write(&ledger_path, &with_bom).unwrap();
    assert_eq!(
        verify_ledger_file(&ledger_path, None).reason_code,
        "utf8_bom_prohibited"
    );

    // 2. Partial/unterminated final record rejected and writer fails closed.
    fs::write(&ledger_path, &good_bytes[..good_bytes.len() - 5]).unwrap();
    assert_eq!(
        verify_ledger_file(&ledger_path, None).reason_code,
        "partial_final_record"
    );
    assert!(ledger
        .record(&sample_decision("req-3", DecisionOutcome::Denied))
        .is_err());

    // 3. Reordered records rejected.
    let text = String::from_utf8(good_bytes.clone()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    fs::write(&ledger_path, format!("{}\n{}\n", lines[1], lines[0])).unwrap();
    assert_eq!(
        verify_ledger_file(&ledger_path, None).reason_code,
        "sequence_gap"
    );

    // 4. Modified field without recomputing hash rejected.
    let tampered = text.replacen("\"decision\":\"denied\"", "\"decision\":\"approved\"", 1);
    assert_ne!(tampered, text);
    fs::write(&ledger_path, tampered).unwrap();
    assert_eq!(
        verify_ledger_file(&ledger_path, None).reason_code,
        "entry_hash_mismatch"
    );

    // 5. Non-canonical whitespace rejected even with valid JSON.
    let spaced = text.replacen(":", ": ", 1);
    fs::write(&ledger_path, spaced).unwrap();
    assert_eq!(
        verify_ledger_file(&ledger_path, None).reason_code,
        "non_canonical_record"
    );

    // 6. Duplicate JSON key rejected.
    let dup_key = text.replacen("\"seq\":1", "\"seq\":1,\"seq\":1", 1);
    fs::write(&ledger_path, dup_key).unwrap();
    assert_eq!(
        verify_ledger_file(&ledger_path, None).reason_code,
        "duplicate_json_key"
    );

    // 7. Restored ledger with modified artifact fails artifact verification.
    fs::write(&ledger_path, &good_bytes).unwrap();
    let art_path = dir
        .path()
        .join("artifacts")
        .join("sha256")
        .join(&art.sha256);
    fs::write(&art_path, b"corrupted-same").unwrap();
    assert_eq!(
        verify_ledger_file(&ledger_path, None).reason_code,
        "artifact_digest_mismatch"
    );
}

#[test]
fn concurrent_appends_preserve_contiguous_sequence_and_valid_hash_chain() {
    let dir = tempfile::tempdir().unwrap();
    let ledger_path = dir.path().join("concurrent.ndjson");
    let ledger = Arc::new(FileDecisionLedger::open(ledger_path.clone(), "ledger:conc").unwrap());
    let barrier = Arc::new(Barrier::new(4));

    let mut handles = Vec::new();
    for t in 0..4 {
        let l = Arc::clone(&ledger);
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            b.wait();
            for i in 0..5 {
                l.record(&sample_decision(
                    &format!("req-{t}-{i}"),
                    DecisionOutcome::Denied,
                ))
                .expect("locked append succeeds");
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let report = verify_ledger_file(&ledger_path, None);
    assert!(report.valid, "concurrent ledger failed: {report:?}");
    assert_eq!(report.record_count, 20);
    assert_eq!(report.last_seq, 20);
}
