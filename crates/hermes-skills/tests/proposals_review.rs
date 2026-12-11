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
    assert_eq!(detail_cap.next_offset, Some(detail_cap.unified_diff.len()));
    assert_eq!(detail_cap.total_diff_bytes, detail_full.unified_diff.len());

    // Chunked retrieval against the same revision reassembles the full diff losslessly.
    let mut assembled = detail_cap.unified_diff.clone();
    let mut next = detail_cap.next_offset;
    while let Some(offset) = next {
        let chunk = store
            .get_pending_chunk("p-01", Some(&rev1), offset, 32)
            .unwrap();
        assembled.push_str(&chunk.unified_diff);
        next = chunk.next_offset;
    }
    assert_eq!(assembled, detail_full.unified_diff);
    assert!(matches!(
        store.get_pending_chunk("p-01", Some(&rev1), detail_full.total_diff_bytes + 1, 32),
        Err(ProposalError::InvalidIdentifier(_))
    ));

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

#[test]
fn lazy_pagination_cross_root_consumption_and_separator_escaping() {
    let base = tempfile::tempdir().unwrap();
    let skills = base.path().join("skills");
    let staging_a = base.path().join("staging-a");
    let staging_b = base.path().join("staging-b");
    let store_a = SkillProposalStore::new(skills.clone(), staging_a.clone()).unwrap();
    let store_b = SkillProposalStore::new(skills, staging_b).unwrap();

    // U+2028 / U+2029 separators are escaped visibly in generated unified diffs.
    let sep_skill = "---\nname: sep-demo\ndescription: sep\n---\n\nline\u{2028}break\u{2029}end\n";
    let p_sep = store_a
        .stage_proposal("p-01", "skill-sep", sep_skill)
        .unwrap();
    assert!(p_sep.unified_diff.contains("\\u{2028}"));
    assert!(p_sep.unified_diff.contains("\\u{2029}"));

    // Stage p-02 so limit=1 lookahead (limit+1 = 2) stops before corrupt p-99.json.
    store_a
        .stage_proposal("p-02", "skill-sep-two", SKILL_V1)
        .unwrap();
    std::fs::write(staging_a.join("p-99.json"), "{not-valid-json").unwrap();
    let lazy_page = store_a.list_pending_page(1, None).unwrap();
    assert_eq!(lazy_page.items.len(), 1);
    assert_eq!(lazy_page.items[0].proposal_id, "p-01");
    assert_eq!(lazy_page.next_cursor.as_deref(), Some("p-01"));
    std::fs::remove_file(staging_a.join("p-99.json")).unwrap();

    // Second staging root with same proposal still marked Pending is hidden/refused once first
    // root consumes the approval marker.
    let p_a = store_a
        .stage_proposal("p-shared", "skill-shared", SKILL_V1)
        .unwrap();
    let p_b = store_b
        .stage_proposal("p-shared", "skill-shared", SKILL_V1)
        .unwrap();
    let rev = compute_proposal_revision_sha256(&p_a);
    assert_eq!(rev, compute_proposal_revision_sha256(&p_b));
    store_a
        .approve_proposal_by_revision("p-shared", &rev)
        .unwrap();

    let page_b = store_b.list_pending_page(10, None).unwrap();
    assert!(
        !page_b.items.iter().any(|i| i.proposal_id == "p-shared"),
        "consumed proposal leaked in second staging root listing"
    );
    assert!(matches!(
        store_b.get_pending("p-shared", Some(&rev), 1024),
        Err(ProposalError::NotPending(ProposalStatus::Applied))
    ));
    assert!(matches!(
        store_b.reject_proposal_checked("p-shared", &rev),
        Err(ProposalError::NotPending(ProposalStatus::Applied))
    ));
}
