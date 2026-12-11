//! Integration tests for PR M2 `SkillProposalStore` revision_sha256, bounded pagination,
//! diff byte caps and revision-bound approve/reject fencing.

use hermes_skills::{
    compute_proposal_revision_sha256, ProposalError, ProposalStatus, SkillProposalStore,
    DEFAULT_PROPOSAL_DIFF_MAX_BYTES,
};

const SKILL_V1: &str = "---\nname: demo-skill\ndescription: Demo skill v1\n---\n\n# Demo\n\nInitial safe instructions.\n";
const SKILL_V2: &str = "---\nname: demo-skill\ndescription: Demo skill v2\n---\n\n# Demo\n\nUpdated safe instructions.\n";

#[test]
fn revision_sha256_pagination_diff_cap_and_checked_approve_reject() {
    let base = tempfile::tempdir().unwrap();
    let store =
        SkillProposalStore::new(base.path().join("skills"), base.path().join("staging")).unwrap();

    let p1 = store.stage_proposal("p-01", "skill-a", SKILL_V1).unwrap();
    let p2 = store.stage_proposal("p-02", "skill-b", SKILL_V1).unwrap();
    let p3 = store.stage_proposal("p-03", "skill-c", SKILL_V2).unwrap();

    let rev1 = compute_proposal_revision_sha256(&p1);
    let rev2 = compute_proposal_revision_sha256(&p2);
    assert_eq!(rev1.len(), 64);
    assert_ne!(rev1, rev2);

    // Bounded pagination returns metadata only in deterministic order with cursor.
    let page1 = store.list_pending_page(2, None).unwrap();
    assert_eq!(page1.items.len(), 2);
    assert_eq!(page1.items[0].proposal_id, "p-01");
    assert_eq!(page1.items[1].proposal_id, "p-02");
    assert_eq!(page1.next_cursor.as_deref(), Some("p-02"));

    let page2 = store
        .list_pending_page(2, page1.next_cursor.as_deref())
        .unwrap();
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].proposal_id, "p-03");
    assert!(page2.next_cursor.is_none());

    // get_pending checks expected_revision_sha256 and caps diff bytes cleanly.
    let detail_full = store
        .get_pending("p-01", Some(&rev1), DEFAULT_PROPOSAL_DIFF_MAX_BYTES)
        .unwrap();
    assert!(!detail_full.truncated);
    assert!(detail_full
        .unified_diff
        .contains("Initial safe instructions."));

    let detail_cap = store.get_pending("p-01", Some(&rev1), 16).unwrap();
    assert!(detail_cap.truncated);
    assert!(detail_cap.unified_diff.len() <= 16);

    assert!(matches!(
        store.get_pending("p-01", Some("wrong-rev"), 1024),
        Err(ProposalError::StaleRevision { .. })
    ));

    // reject_proposal_checked rejects stale/empty revisions and succeeds on exact revision.
    assert!(matches!(
        store.reject_proposal_checked("p-01", "   "),
        Err(ProposalError::InvalidIdentifier(_))
    ));
    assert!(matches!(
        store.reject_proposal_checked("p-01", "stale-rev"),
        Err(ProposalError::StaleRevision { .. })
    ));
    let rejected = store.reject_proposal_checked("p-01", &rev1).unwrap();
    assert_eq!(rejected.status, ProposalStatus::Rejected);
    assert!(matches!(
        store.get_pending("p-01", None, 1024),
        Err(ProposalError::NotPending(ProposalStatus::Rejected))
    ));
    assert!(matches!(
        store.reject_proposal_checked("p-01", &rev1),
        Err(ProposalError::NotPending(ProposalStatus::Rejected))
    ));

    // approve_proposal_by_revision rejects stale/empty revisions and promotes on exact revision.
    assert!(matches!(
        store.approve_proposal_by_revision("p-02", ""),
        Err(ProposalError::InvalidIdentifier(_))
    ));
    assert!(matches!(
        store.approve_proposal_by_revision("p-02", "stale-rev"),
        Err(ProposalError::StaleRevision { .. })
    ));
    let promoted = store.approve_proposal_by_revision("p-02", &rev2).unwrap();
    assert_eq!(promoted.proposal_id, "p-02");
    assert_eq!(promoted.target_skill_id, "skill-b");
    assert!(matches!(
        store.approve_proposal_by_revision("p-02", &rev2),
        Err(ProposalError::NotPending(ProposalStatus::Applied))
    ));
    let _ = p3;
}
