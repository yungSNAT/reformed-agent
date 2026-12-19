use std::fs;
use std::io;

use crate::authority::{
    ActionKind, ApprovalPolicy, AuthorityDecision, DecisionOutcome, DecisionReason,
    ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy, PolicyRevision,
    PolicyRule, PrincipalId, PrincipalKind, ProfileId, RequestId, RequestScope, TargetDescriptor,
};

use super::*;

#[test]
fn ledger_open_and_append_decision_commit_through_durable_helpers() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let ledger_path = dir.path().join("decisions.ndjson");
    let ledger = FileDecisionLedger::open(ledger_path.clone(), "ledger:durable")
        .expect("opening fresh decision ledger must succeed");
    let authority = ExecutionAuthority::new(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(PrincipalKind::Cli, "operator"),
        ProfileId::default_profile(),
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::Restricted,
    );
    let decision = AuthorityDecision::from_authority(
        &authority,
        RequestId::opaque(RequestScope::Req, "durable-append-1"),
        ActionKind::CommandExec,
        TargetDescriptor::ProtectedCommand,
        DecisionOutcome::Approved,
        PolicyRule::CommandApproval,
        PolicyRevision::V1,
        DecisionReason::UserApproved,
    );
    let committed = ledger
        .append_decision(&decision, Vec::new())
        .expect("appending valid decision must succeed");
    assert_eq!(committed.seq, 1);
    assert_eq!(committed.ledger_id, "ledger:durable");
    assert!(ledger_path.is_file(), "committed ledger file must exist");
}

#[test]
fn ledger_durable_write_helpers_surface_structured_diagnostics_on_io_failure() {
    let dir = tempfile::tempdir().expect("create tempdir");

    let blocker = dir.path().join("blocker");
    fs::write(&blocker, b"not a directory").expect("write blocker file");
    let blocked_ledger = blocker.join("nested").join("ledger.ndjson");
    let open_err = FileDecisionLedger::open(blocked_ledger, "ledger:blocked")
        .expect_err("opening ledger under regular file must fail");
    assert!(
        open_err.contains("create ledger directory failed for"),
        "expected structured directory error, got: {open_err}"
    );

    let line_path = dir.path().join("append-ok.ndjson");
    append_ledger_line(&line_path, b"{\"seq\":1}\n").expect("append to valid file");
    let append_err = append_ledger_line(dir.path(), b"{\"seq\":2}\n")
        .expect_err("appending to a directory must fail");
    assert!(
        append_err.contains("append ledger record failed for"),
        "expected structured append error, got: {append_err}"
    );

    let lock_path = dir.path().join("valid.lock");
    let lock_file = acquire_ledger_lock(&lock_path).expect("acquire valid ledger lock");
    let _ = lock_file.unlock();
    let lock_err = acquire_ledger_lock(dir.path()).expect_err("locking a directory path must fail");
    assert!(
        lock_err.contains("acquire exclusive ledger lock failed for"),
        "expected structured lock error, got: {lock_err}"
    );

    let enospc = io::Error::new(io::ErrorKind::StorageFull, "no free blocks");
    let formatted = format_durable_write_error("append ledger record", &line_path, &enospc);
    assert!(
        formatted.contains("disk full"),
        "expected explicit disk full cause, got: {formatted}"
    );
}
