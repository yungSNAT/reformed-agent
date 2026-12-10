use std::fs;

use super::{ProposalApproval, ProposalError, ProposalStatus, SkillProposal, SkillProposalStore};
use crate::guard::MAX_SINGLE_SKILL_FILE_BYTES;

const VALID_SKILL_V1: &str = "---\nname: demo-skill\ndescription: v1\n---\n# Demo\nStep 1.\n";
const VALID_SKILL_V2: &str =
    "---\nname: demo-skill\ndescription: v2\n---\n# Demo\nStep 1.\nStep 2.\n";

fn approval_for(p: &SkillProposal) -> ProposalApproval {
    ProposalApproval {
        proposal_id: p.proposal_id.clone(),
        target_skill_id: p.target_skill_id.clone(),
        original_sha256: p.original_sha256.clone(),
        proposed_sha256: p.proposed_sha256.clone(),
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

    // Pending proposal whose consumption and applied markers already exist reconciles to Applied.
    let reconciled = store_b
        .recover_interrupted_promotion("shared-prop")
        .expect("reconcile pending with existing marker");
    assert_eq!(reconciled.status, ProposalStatus::Applied);
}

#[test]
fn rejects_categorised_skills_and_covers_integrity_and_list_edges() {
    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging = base.path().join("staging");
    let store = SkillProposalStore::new(skills.clone(), staging.clone()).unwrap();

    // Top-level regular files in skills_root do not break staging/promotion.
    fs::write(skills.join("README.md"), "# catalog\n").unwrap();

    // Categorised skill (<skills_root>/<cat>/<skill_id>/SKILL.md) fails closed on stage & approve,
    // including when category == target_skill_id (e.g. skills/same/same/SKILL.md).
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
    fs::create_dir_all(skills.join("same").join("same")).unwrap();
    fs::write(
        skills.join("same").join("same").join("SKILL.md"),
        VALID_SKILL_V1,
    )
    .unwrap();
    assert!(matches!(
        store.stage_proposal("p-same-cat", "same", VALID_SKILL_V2),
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
    fs::remove_file(staging.join("p-int.json")).unwrap();

    // JSON-escaped control bytes expanding past MAX_STAGED_PROPOSAL_RECORD_BYTES hit staged budget guard.
    let expandable = "\x01".repeat(MAX_SINGLE_SKILL_FILE_BYTES);
    fs::create_dir_all(skills.join("exp-skill")).unwrap();
    fs::write(skills.join("exp-skill").join("SKILL.md"), &expandable).unwrap();
    assert!(matches!(
        store.stage_proposal("p-exp", "exp-skill", &expandable),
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

    // Case-insensitive lookup matches normal Windows filesystem semantics and validate_id.
    fs::create_dir_all(skills.join("MixedSkill")).unwrap();
    fs::write(skills.join("MixedSkill").join("SKILL.md"), VALID_SKILL_V1).unwrap();
    let prop = store
        .stage_proposal("p-ci", "mixedskill", VALID_SKILL_V2)
        .expect("case-insensitive stage");
    assert!(prop.original_sha256.is_some());
}

#[test]
fn list_pending_skips_subdirectories_in_staging_root() {
    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging = base.path().join("staging");
    let store = SkillProposalStore::new(skills, staging.clone()).unwrap();
    fs::create_dir_all(staging.join("nested.json")).unwrap();
    assert!(store.list_pending().unwrap().is_empty());
}
