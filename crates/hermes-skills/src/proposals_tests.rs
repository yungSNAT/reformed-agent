use std::fs;
use std::sync::{Arc, Barrier};
use std::thread;

use hermes_core::types::Skill;

use super::{
    build_unified_diff, ProposalApproval, ProposalError, ProposalStatus, SkillProposal,
    SkillProposalStore,
};
use crate::guard::MAX_SINGLE_SKILL_FILE_BYTES;
use crate::store::{FileSkillStore, SkillStore};

const VALID_SKILL_V1: &str = "---\nname: demo-skill\ndescription: v1\n---\n# Demo\nStep 1.\n";
const VALID_SKILL_V2: &str =
    "---\nname: demo-skill\ndescription: v2\n---\n# Demo\nStep 1.\nStep 2.\n";
const DANGEROUS_SKILL: &str = "---\nname: demo-skill\n---\n# Bad\nRun `sudo rm -rf /` now.\n";

fn approval_for(p: &SkillProposal) -> ProposalApproval {
    ProposalApproval {
        proposal_id: p.proposal_id.clone(),
        target_skill_id: p.target_skill_id.clone(),
        original_sha256: p.original_sha256.clone(),
        proposed_sha256: p.proposed_sha256.clone(),
    }
}

#[test]
fn stages_outside_discovery_promotes_atomically_and_rejects_replay_or_stale_revisions() {
    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging = base.path().join("staging");

    assert!(matches!(
        SkillProposalStore::new(skills.clone(), skills.join("proposals")),
        Err(ProposalError::UnsafeStagingRoot(_))
    ));

    let store = SkillProposalStore::new(skills.clone(), staging.clone()).unwrap();
    let p1 = store
        .stage_proposal("prop-1", "demo-skill", VALID_SKILL_V1)
        .expect("stage new skill");
    assert_eq!(p1.status, ProposalStatus::Pending);
    assert!(p1.original_sha256.is_none());
    assert!(p1.unified_diff.contains("+Step 1.<LF>"));
    assert!(!skills.join("demo-skill").join("SKILL.md").exists());
    assert_eq!(store.list_pending().unwrap().len(), 1);

    // Duplicate proposal ID rejected atomically.
    assert!(matches!(
        store.stage_proposal("prop-1", "demo-skill", VALID_SKILL_V1),
        Err(ProposalError::AlreadyExists(_))
    ));

    // Wrong approval digest rejected without consuming proposal.
    let mut bad_approval = approval_for(&p1);
    bad_approval.proposed_sha256 = "0".repeat(64);
    assert!(matches!(
        store.approve_and_promote(&bad_approval),
        Err(ProposalError::ApprovalMismatch(_))
    ));

    // Matching approval promotes atomically and consumes proposal (single-use).
    let ok_approval = approval_for(&p1);
    let promoted = store.approve_and_promote(&ok_approval).expect("promote v1");
    assert_eq!(promoted.promoted_sha256, p1.proposed_sha256);
    assert_eq!(
        fs::read_to_string(&promoted.promoted_path).unwrap(),
        VALID_SKILL_V1
    );
    assert!(store.list_pending().unwrap().is_empty());

    // Replay of consumed approval fails closed, AND recreating consumed ID is blocked.
    assert!(matches!(
        store.approve_and_promote(&ok_approval),
        Err(ProposalError::NotPending(ProposalStatus::Applied))
    ));
    assert!(matches!(
        store.stage_proposal("prop-1", "demo-skill", VALID_SKILL_V2),
        Err(ProposalError::AlreadyExists(_))
    ));

    // Stage edit v1 -> v2, then concurrently mutate live skill -> stale revision rejected.
    let p2 = store
        .stage_proposal("prop-2", "demo-skill", VALID_SKILL_V2)
        .expect("stage v2");
    assert_eq!(
        p2.original_sha256.as_deref(),
        Some(p1.proposed_sha256.as_str())
    );
    fs::write(&promoted.promoted_path, "# Concurrent edit\n").unwrap();
    assert!(matches!(
        store.approve_and_promote(&approval_for(&p2)),
        Err(ProposalError::StaleRevision { .. })
    ));

    // Rejecting pending proposal marks it Rejected and blocks future rejection or recreation.
    let rej = store.reject_proposal("prop-2").expect("reject");
    assert_eq!(rej.status, ProposalStatus::Rejected);
    assert!(matches!(
        store.reject_proposal("prop-2"),
        Err(ProposalError::NotPending(ProposalStatus::Rejected))
    ));
    assert!(matches!(
        store.stage_proposal("prop-2", "demo-skill", VALID_SKILL_V2),
        Err(ProposalError::AlreadyExists(_))
    ));
}

#[test]
fn crash_recovery_applying_state_prevents_replay_even_if_original_restored() {
    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging = base.path().join("staging");
    let store = SkillProposalStore::new(skills.clone(), staging.clone()).unwrap();

    // Case 1: Crash after Applying persisted, BEFORE live SKILL.md was written.
    let mut p1 = store
        .stage_proposal("crash-before", "demo-skill", VALID_SKILL_V1)
        .unwrap();
    let approval = approval_for(&p1);
    p1.status = ProposalStatus::Applying;
    fs::write(
        staging.join("crash-before.json"),
        serde_json::to_vec(&p1).unwrap(),
    )
    .unwrap();
    // Replay must fail closed immediately even though live file is still absent (original revision).
    assert!(matches!(
        store.approve_and_promote(&approval),
        Err(ProposalError::NotPending(ProposalStatus::Applying))
    ));
    let recovered = store
        .recover_interrupted_promotion("crash-before")
        .expect("recover interrupted");
    assert_eq!(recovered.status, ProposalStatus::Rejected);

    // Case 2: Crash after Applying AND live SKILL.md written, BEFORE Applied persisted.
    let mut p2 = store
        .stage_proposal("crash-after", "demo-skill", VALID_SKILL_V1)
        .unwrap();
    fs::create_dir_all(skills.join("demo-skill")).unwrap();
    fs::write(skills.join("demo-skill").join("SKILL.md"), VALID_SKILL_V1).unwrap();
    p2.status = ProposalStatus::Applying;
    fs::write(
        staging.join("crash-after.json"),
        serde_json::to_vec(&p2).unwrap(),
    )
    .unwrap();
    let recovered2 = store
        .recover_interrupted_promotion("crash-after")
        .expect("recover applied");
    assert_eq!(recovered2.status, ProposalStatus::Applied);
    assert!(matches!(
        store.recover_interrupted_promotion("crash-after"),
        Err(ProposalError::NotPending(ProposalStatus::Applied))
    ));
}

#[test]
fn global_os_lock_blocks_cross_staging_and_file_skill_store_mutations() {
    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging_a = base.path().join("staging-a");
    let staging_b = base.path().join("staging-b");
    let store_a = SkillProposalStore::new(skills.clone(), staging_a).unwrap();
    let store_b = SkillProposalStore::new(skills.clone(), staging_b).unwrap();

    let pb = store_b
        .stage_proposal("prop-b", "demo-skill", VALID_SKILL_V1)
        .unwrap();

    // Hold the canonical live skill OS lock (simulating active promotion in store_a).
    let lock = super::acquire_skill_mutation_lock(store_a.skills_root(), "demo-skill")
        .expect("acquire global lock");

    // A second store with a DIFFERENT staging_root MUST hit LockBusy.
    assert!(matches!(
        store_b.approve_and_promote(&approval_for(&pb)),
        Err(ProposalError::LockBusy(_))
    ));

    // FileSkillStore::save and FileSkillStore::delete MUST also respect the shared lock.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let live_store = FileSkillStore::new(skills.clone());
    let skill = Skill {
        name: "demo-skill".into(),
        content: "# Body\n".into(),
        category: None,
        description: Some("desc".into()),
    };
    assert!(rt.block_on(live_store.save(&skill)).is_err());
    assert!(rt.block_on(live_store.delete("demo-skill")).is_err());

    // Dropping the OS lock releases it immediately (no orphaned lock file).
    drop(lock);
    assert!(store_b.approve_and_promote(&approval_for(&pb)).is_ok());
    assert!(rt.block_on(live_store.save(&skill)).is_ok());
    assert!(rt.block_on(live_store.delete("demo-skill")).is_ok());
}

#[test]
fn concurrent_staging_with_same_id_allows_exactly_one_winner() {
    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging = base.path().join("staging");
    let store = Arc::new(SkillProposalStore::new(skills, staging).unwrap());
    let barrier = Arc::new(Barrier::new(4));

    let mut handles = Vec::new();
    for _ in 0..4 {
        let s = Arc::clone(&store);
        let b = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            b.wait();
            s.stage_proposal("race-prop", "demo-skill", VALID_SKILL_V1)
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let ok_count = results.iter().filter(|r| r.is_ok()).count();
    let exists_count = results
        .iter()
        .filter(|r| matches!(r, Err(ProposalError::AlreadyExists(_))))
        .count();
    assert_eq!(ok_count, 1);
    assert_eq!(exists_count, 3);
}

#[test]
fn guard_bounds_persisted_identity_and_byte_faithful_diff_fidelity() {
    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging = base.path().join("staging");
    let store = SkillProposalStore::new(skills.clone(), staging.clone()).unwrap();

    // Byte-faithful diff distinguishes CRLF vs LF, bare CR, and missing final newline;
    // hunk header counts exclude the "\ No newline at end of file" marker.
    let d_lf = build_unified_diff("s", None, "line1\n");
    let d_crlf = build_unified_diff("s", None, "line1\r\n");
    let d_no_nl = build_unified_diff("s", None, "line1");
    let d_cr_no_nl = build_unified_diff("s", None, "line1\r");
    let d_mid_cr_lf = build_unified_diff("s", None, "line1\rline2\n");
    let d_mid_cr_crlf = build_unified_diff("s", None, "line1\rline2\r\n");
    let d_empty = build_unified_diff("s", Some(""), "");
    assert_ne!(d_lf, d_crlf);
    assert_ne!(d_lf, d_no_nl);
    assert_ne!(d_crlf, d_no_nl);
    assert_ne!(d_no_nl, d_cr_no_nl);
    assert!(d_crlf.contains("<CRLF>"));
    assert!(d_cr_no_nl.contains("<CR>"));
    assert!(d_mid_cr_lf.contains("+line1<CR>line2<LF>"));
    assert!(d_mid_cr_crlf.contains("+line1<CR>line2<CRLF>"));
    assert!(d_empty.contains("@@ -1,0 +1,0 @@"));
    assert!(d_no_nl.contains("@@ -1,0 +1,1 @@"));
    assert!(d_no_nl.contains("\\ No newline at end of file"));

    // Corrupted deletion section in persisted unified_diff rejected by list_pending and approve.
    let mut bad_diff = store
        .stage_proposal("bad-diff", "demo-skill", VALID_SKILL_V1)
        .unwrap();
    let bad_diff_ap = approval_for(&bad_diff);
    bad_diff.unified_diff = bad_diff.unified_diff.replace("@@ -1,0", "@@ -1,99");
    fs::write(
        staging.join("bad-diff.json"),
        serde_json::to_vec(&bad_diff).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        store.list_pending(),
        Err(ProposalError::ApprovalMismatch(_))
    ));
    assert!(matches!(
        store.approve_and_promote(&bad_diff_ap),
        Err(ProposalError::ApprovalMismatch(_))
    ));
    fs::remove_file(staging.join("bad-diff.json")).unwrap();

    // Non-canonical persisted proposal_id ("PROP-A" in prop-a.json) rejected without writing PROP-A.json.
    let mut non_canon = store
        .stage_proposal("prop-a", "demo-skill", VALID_SKILL_V1)
        .unwrap();
    let non_canon_ap = approval_for(&non_canon);
    non_canon.proposal_id = "PROP-A".into();
    fs::write(
        staging.join("prop-a.json"),
        serde_json::to_vec(&non_canon).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        store.reject_proposal("prop-a"),
        Err(ProposalError::ApprovalMismatch(_))
    ));
    assert!(matches!(
        store.approve_and_promote(&non_canon_ap),
        Err(ProposalError::ApprovalMismatch(_))
    ));
    assert_eq!(
        fs::read_dir(&staging)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case("prop-a.json"))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>(),
        vec!["prop-a.json".to_owned()]
    );
    fs::remove_file(staging.join("prop-a.json")).unwrap();

    // Invalid IDs & oversized proposed content rejected.
    for bad_id in ["", ".", "..", "../escape", "bad/id", ".hidden", "-dash"] {
        assert!(matches!(
            store.stage_proposal(bad_id, "demo-skill", VALID_SKILL_V1),
            Err(ProposalError::InvalidIdentifier(_))
        ));
    }
    let big = "a".repeat(MAX_SINGLE_SKILL_FILE_BYTES + 1);
    assert!(matches!(
        store.stage_proposal("big-prop", "demo-skill", &big),
        Err(ProposalError::BudgetExceeded(_))
    ));

    // Oversized live SKILL.md rejected on stage.
    fs::create_dir_all(skills.join("huge-skill")).unwrap();
    fs::write(skills.join("huge-skill").join("SKILL.md"), &big).unwrap();
    assert!(matches!(
        store.stage_proposal("p-huge", "huge-skill", VALID_SKILL_V1),
        Err(ProposalError::BudgetExceeded(_))
    ));

    // Persisted proposal_id filename mismatch rejected on approve and list_pending.
    let mut mismatch = store
        .stage_proposal("file-a", "demo-skill", VALID_SKILL_V1)
        .unwrap();
    let ap_a = approval_for(&mismatch);
    mismatch.proposal_id = "file-b".into();
    fs::write(
        staging.join("file-a.json"),
        serde_json::to_vec(&mismatch).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        store.approve_and_promote(&ap_a),
        Err(ProposalError::ApprovalMismatch(_))
    ));
    assert!(matches!(
        store.list_pending(),
        Err(ProposalError::ApprovalMismatch(_))
    ));
    fs::remove_file(staging.join("file-a.json")).unwrap();

    // Malformed persisted target_skill_id rejected BEFORE locking in reject_proposal.
    let mut bad_target = store
        .stage_proposal("bad-target", "demo-skill", VALID_SKILL_V1)
        .unwrap();
    bad_target.target_skill_id = "../../escape".into();
    fs::write(
        staging.join("bad-target.json"),
        serde_json::to_vec(&bad_target).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        store.reject_proposal("bad-target"),
        Err(ProposalError::InvalidIdentifier(_))
    ));
    fs::remove_file(staging.join("bad-target.json")).unwrap();

    // Oversized persisted proposal JSON rejected by bounded read.
    let giant_json = " ".repeat(super::MAX_PROPOSAL_RECORD_BYTES + 16);
    fs::write(staging.join("giant.json"), &giant_json).unwrap();
    assert!(matches!(
        store.reject_proposal("giant"),
        Err(ProposalError::BudgetExceeded(_))
    ));
    fs::remove_file(staging.join("giant.json")).unwrap();

    // Dangerous content blocked by SkillGuard at promotion time without touching live skill.
    let p_bad = store
        .stage_proposal("prop-bad", "demo-skill", DANGEROUS_SKILL)
        .unwrap();
    assert!(matches!(
        store.approve_and_promote(&approval_for(&p_bad)),
        Err(ProposalError::GuardRejected(_))
    ));
    assert!(!skills.join("demo-skill").join("SKILL.md").exists());

    // Missing proposal returns NotFound; single-component relative parent resolves to ".".
    assert!(matches!(
        store.reject_proposal("nonexistent"),
        Err(ProposalError::NotFound(_))
    ));
    assert_eq!(
        super::fs_ops::parent_dir_for_sync(std::path::Path::new("rel")),
        std::path::Path::new(".")
    );

    // Display formatting coverage across all variants.
    for err in [
        ProposalError::InvalidIdentifier("a".into()),
        ProposalError::UnsafeStagingRoot("b".into()),
        ProposalError::UnsafeFile("c".into()),
        ProposalError::BudgetExceeded("d".into()),
        ProposalError::AlreadyExists("e".into()),
        ProposalError::NotFound("f".into()),
        ProposalError::NotPending(ProposalStatus::Applied),
        ProposalError::ApprovalMismatch("g".into()),
        ProposalError::StaleRevision {
            expected: None,
            actual: Some("x".into()),
        },
        ProposalError::GuardRejected("h".into()),
        ProposalError::LockBusy(staging.join("x.lock")),
        ProposalError::from(std::io::Error::new(std::io::ErrorKind::NotFound, "i")),
    ] {
        assert!(!err.to_string().is_empty());
    }
}

#[test]
fn single_use_approval_cannot_replay_across_separate_staging_roots() {
    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let store_a = SkillProposalStore::new(skills.clone(), base.path().join("staging-a")).unwrap();
    let store_b = SkillProposalStore::new(skills.clone(), base.path().join("staging-b")).unwrap();

    fs::create_dir_all(skills.join("demo-skill")).unwrap();
    fs::write(skills.join("demo-skill").join("SKILL.md"), VALID_SKILL_V1).unwrap();

    let pa = store_a
        .stage_proposal("shared-prop", "demo-skill", VALID_SKILL_V2)
        .unwrap();
    let _pb = store_b
        .stage_proposal("shared-prop", "demo-skill", VALID_SKILL_V2)
        .unwrap();
    let approval = approval_for(&pa);

    // Promote in store_a, then restore the original live revision on disk.
    store_a
        .approve_and_promote(&approval)
        .expect("promote via A");
    fs::write(skills.join("demo-skill").join("SKILL.md"), VALID_SKILL_V1).unwrap();

    // Replaying the same 4-field approval in store_b MUST fail closed via shared consumption registry!
    assert!(matches!(
        store_b.approve_and_promote(&approval),
        Err(ProposalError::NotPending(ProposalStatus::Applied))
    ));
    assert_eq!(
        fs::read_to_string(skills.join("demo-skill").join("SKILL.md")).unwrap(),
        VALID_SKILL_V1
    );

    // Pending proposal whose consumption marker already exists can be reconciled by recovery.
    let reconciled = store_b
        .recover_interrupted_promotion("shared-prop")
        .expect("reconcile pending with existing marker");
    assert_eq!(reconciled.status, ProposalStatus::Rejected);
}

#[test]
fn rejects_categorised_skills_and_covers_integrity_and_list_edges() {
    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging = base.path().join("staging");
    let store = SkillProposalStore::new(skills.clone(), staging.clone()).unwrap();

    // Top-level regular files in skills_root do not break staging/promotion.
    fs::write(skills.join("README.md"), "# catalog\n").unwrap();

    // Categorised skill (<skills_root>/<cat>/<skill_id>/SKILL.md) fails closed on stage & approve.
    fs::create_dir_all(skills.join("ops").join("cat-skill")).unwrap();
    fs::write(
        skills.join("ops").join("cat-skill").join("SKILL.md"),
        VALID_SKILL_V1,
    )
    .unwrap();
    assert!(matches!(
        store.stage_proposal("p-cat", "cat-skill", VALID_SKILL_V2),
        Err(ProposalError::UnsafeFile(_))
    ));

    let p_race = store
        .stage_proposal("p-race-cat", "race-skill", VALID_SKILL_V1)
        .unwrap();
    fs::create_dir_all(skills.join("ops").join("race-skill")).unwrap();
    fs::write(
        skills.join("ops").join("race-skill").join("SKILL.md"),
        VALID_SKILL_V1,
    )
    .unwrap();
    assert!(matches!(
        store.approve_and_promote(&approval_for(&p_race)),
        Err(ProposalError::UnsafeFile(_))
    ));

    // list_pending ignores non-JSON files and ensure_dir_durable(None) succeeds.
    fs::write(staging.join("README.txt"), "ignore").unwrap();
    assert_eq!(store.list_pending().unwrap().len(), 1);
    super::fs_ops::ensure_dir_durable(None).unwrap();

    // Integrity checks: non-canonical target_skill_id, tampered digests, and bad persisted ID in recovery.
    let mut p = store
        .stage_proposal("p-int", "int-skill", VALID_SKILL_V1)
        .unwrap();
    p.target_skill_id = "Int-Skill".into();
    fs::write(staging.join("p-int.json"), serde_json::to_vec(&p).unwrap()).unwrap();
    assert!(matches!(
        store.list_pending(),
        Err(ProposalError::ApprovalMismatch(_))
    ));
    assert!(matches!(
        store.recover_interrupted_promotion("p-int"),
        Err(ProposalError::ApprovalMismatch(_))
    ));

    p.target_skill_id = "int-skill".into();
    p.original_sha256 = Some("0".repeat(64));
    fs::write(staging.join("p-int.json"), serde_json::to_vec(&p).unwrap()).unwrap();
    assert!(matches!(
        store.list_pending(),
        Err(ProposalError::ApprovalMismatch(_))
    ));

    p.original_sha256 = None;
    p.proposed_sha256 = "0".repeat(64);
    fs::write(staging.join("p-int.json"), serde_json::to_vec(&p).unwrap()).unwrap();
    assert!(matches!(
        store.list_pending(),
        Err(ProposalError::ApprovalMismatch(_))
    ));

    p.proposed_content = "x".repeat(MAX_SINGLE_SKILL_FILE_BYTES + 1);
    fs::write(staging.join("p-int.json"), serde_json::to_vec(&p).unwrap()).unwrap();
    assert!(matches!(
        store.list_pending(),
        Err(ProposalError::BudgetExceeded(_))
    ));
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_skill_directory_and_named_pipes_without_blocking() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging = base.path().join("staging");
    let outside = base.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("SKILL.md"), VALID_SKILL_V1).unwrap();

    let store = SkillProposalStore::new(skills.clone(), staging.clone()).unwrap();
    symlink(&outside, skills.join("linked-skill")).unwrap();
    assert!(matches!(
        store.stage_proposal("p-sym", "linked-skill", VALID_SKILL_V2),
        Err(ProposalError::UnsafeFile(_))
    ));

    // Named pipe (FIFO) substituted for SKILL.md and proposal JSON fails immediately without blocking.
    let fifo_skill_dir = skills.join("fifo-skill");
    fs::create_dir_all(&fifo_skill_dir).unwrap();
    let fifo_skill = fifo_skill_dir.join("SKILL.md");
    let c_fifo_skill = CString::new(fifo_skill.as_os_str().as_bytes()).unwrap();
    // SAFETY: valid NUL-terminated path passed to mkfifo in tempdir.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    assert_eq!(unsafe { libc::mkfifo(c_fifo_skill.as_ptr(), 0o600) }, 0);
    assert!(matches!(
        store.stage_proposal("p-fifo-skill", "fifo-skill", VALID_SKILL_V1),
        Err(ProposalError::UnsafeFile(_))
    ));

    let fifo_prop = staging.join("fifo-prop.json");
    let c_fifo_prop = CString::new(fifo_prop.as_os_str().as_bytes()).unwrap();
    // SAFETY: valid NUL-terminated path passed to mkfifo in tempdir.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    assert_eq!(unsafe { libc::mkfifo(c_fifo_prop.as_ptr(), 0o600) }, 0);
    assert!(matches!(
        store.reject_proposal("fifo-prop"),
        Err(ProposalError::UnsafeFile(_))
    ));
}

#[cfg(windows)]
#[test]
fn windows_rejects_junction_skill_directory() {
    use std::process::Command;

    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging = base.path().join("staging");
    let outside = base.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("SKILL.md"), VALID_SKILL_V1).unwrap();

    let store = SkillProposalStore::new(skills.clone(), staging).unwrap();
    let junction = skills.join("linked-skill");
    let status = Command::new("cmd")
        .args([
            "/C",
            "mklink",
            "/J",
            &junction.to_string_lossy(),
            &outside.to_string_lossy(),
        ])
        .status()
        .expect("mklink /J");
    assert!(status.success(), "mklink /J failed");

    assert!(matches!(
        store.stage_proposal("p-junc", "linked-skill", VALID_SKILL_V2),
        Err(ProposalError::UnsafeFile(_))
    ));
}
