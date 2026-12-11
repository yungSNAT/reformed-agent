//! Revision-bound review listing, bounded diff retrieval and optimistic reject/approve helpers
//! for [`SkillProposalStore`] (PR M2).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::fs_ops::{acquire_skill_mutation_lock_at, regular_file_exists_contained_at};
use super::types::{
    approval_consumption_key, validate_id, PromotionResult, ProposalApproval, ProposalError,
    ProposalStatus, SkillProposal,
};
use super::{verify_proposal_integrity, SkillProposalStore};

const PROPOSAL_REVISION_DOMAIN: &[u8] = b"hermes.skill_proposal.rev.v1\0";

/// Default and hard maximum page sizes for `list_pending_page`.
pub const DEFAULT_PROPOSAL_PAGE_LIMIT: usize = 25;
pub const MAX_PROPOSAL_PAGE_LIMIT: usize = 100;

/// Default and hard maximum byte caps for `get_pending` unified diff responses.
pub const DEFAULT_PROPOSAL_DIFF_MAX_BYTES: usize = 32 * 1024;
pub const MAX_PROPOSAL_DIFF_MAX_BYTES: usize = 128 * 1024;

/// Computes the canonical domain-separated SHA-256 revision digest of a staged proposal over
/// schema version, `proposal_id`, `target_skill_id`, `original_sha256` (or `"absent"`), and
/// `proposed_sha256`.
#[must_use]
pub fn compute_proposal_revision_sha256(proposal: &SkillProposal) -> String {
    let mut h = Sha256::new();
    h.update(PROPOSAL_REVISION_DOMAIN);
    h.update(proposal.proposal_id.as_bytes());
    h.update(b"\0");
    h.update(proposal.target_skill_id.as_bytes());
    h.update(b"\0");
    h.update(
        proposal
            .original_sha256
            .as_deref()
            .unwrap_or("absent")
            .as_bytes(),
    );
    h.update(b"\0");
    h.update(proposal.proposed_sha256.as_bytes());
    format!("{:x}", h.finalize())
}

/// Metadata-only summary for one staged proposal (omits raw content and unified diff).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalSummary {
    pub proposal_id: String,
    pub target_skill_id: String,
    pub status: ProposalStatus,
    pub revision_sha256: String,
    pub original_sha256: Option<String>,
    pub proposed_sha256: String,
}

impl ProposalSummary {
    #[must_use]
    pub fn from_proposal(proposal: &SkillProposal) -> Self {
        Self {
            proposal_id: proposal.proposal_id.clone(),
            target_skill_id: proposal.target_skill_id.clone(),
            status: proposal.status,
            revision_sha256: compute_proposal_revision_sha256(proposal),
            original_sha256: proposal.original_sha256.clone(),
            proposed_sha256: proposal.proposed_sha256.clone(),
        }
    }
}

/// Bounded page of pending proposal summaries ordered deterministically by `proposal_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalPage {
    pub items: Vec<ProposalSummary>,
    pub next_cursor: Option<String>,
}

/// Single pending proposal detail with byte-capped plain-text unified diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalDetail {
    pub summary: ProposalSummary,
    pub unified_diff: String,
    pub truncated: bool,
}

fn cap_utf8_bytes(raw: &str, max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (raw.to_owned(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    (raw[..end].to_owned(), true)
}

impl SkillProposalStore {
    /// Lists pending proposals in deterministic `proposal_id` order with cursor pagination,
    /// returning metadata summaries only (never raw diffs or skill contents).
    pub fn list_pending_page(
        &self,
        limit: usize,
        cursor: Option<&str>,
    ) -> Result<ProposalPage, ProposalError> {
        let page_limit = limit.clamp(1, MAX_PROPOSAL_PAGE_LIMIT);
        let cursor = match cursor.map(str::trim).filter(|s| !s.is_empty()) {
            Some(c) => Some(validate_id(c)?),
            None => None,
        };
        let mut pending = self.list_pending()?;
        if let Some(after) = cursor.as_deref() {
            pending.retain(|p| p.proposal_id.as_str() > after);
        }
        let has_more = pending.len() > page_limit;
        pending.truncate(page_limit);
        let items: Vec<ProposalSummary> =
            pending.iter().map(ProposalSummary::from_proposal).collect();
        let next_cursor = if has_more {
            items.last().map(|s| s.proposal_id.clone())
        } else {
            None
        };
        Ok(ProposalPage { items, next_cursor })
    }

    /// Loads one pending proposal's summary and byte-capped plain-text unified diff, optionally
    /// checking `expected_revision_sha256` before returning.
    pub fn get_pending(
        &self,
        proposal_id: &str,
        expected_revision_sha256: Option<&str>,
        max_diff_bytes: usize,
    ) -> Result<ProposalDetail, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let proposal = self.load_proposal(&proposal_id)?;
        verify_proposal_integrity(&proposal, &proposal_id)?;
        if proposal.status != ProposalStatus::Pending {
            return Err(ProposalError::NotPending(proposal.status));
        }
        let summary = ProposalSummary::from_proposal(&proposal);
        if let Some(expected) = expected_revision_sha256
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if summary.revision_sha256 != expected {
                return Err(ProposalError::StaleRevision {
                    expected: Some(expected.to_owned()),
                    actual: Some(summary.revision_sha256),
                });
            }
        }
        let cap = max_diff_bytes.clamp(1, MAX_PROPOSAL_DIFF_MAX_BYTES);
        let (unified_diff, truncated) = cap_utf8_bytes(&proposal.unified_diff, cap);
        Ok(ProposalDetail {
            summary,
            unified_diff,
            truncated,
        })
    }

    /// Rejects a pending proposal under the live skill mutation lock only if its canonical
    /// `revision_sha256` matches `expected_revision_sha256` (`StaleRevision` on mismatch).
    pub fn reject_proposal_checked(
        &self,
        proposal_id: &str,
        expected_revision_sha256: &str,
    ) -> Result<SkillProposal, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let expected = expected_revision_sha256.trim();
        if expected.is_empty() {
            return Err(ProposalError::InvalidIdentifier(
                "expected_revision_sha256 must be non-empty".into(),
            ));
        }
        let pre = self.load_proposal(&proposal_id)?;
        let target_skill_id = validate_id(&pre.target_skill_id)?;
        let lock = acquire_skill_mutation_lock_at(
            &self.skills_root_dir,
            &self.skills_root,
            &target_skill_id,
        )?;
        let mut proposal = self.load_proposal(&proposal_id)?;
        verify_proposal_integrity(&proposal, &proposal_id)?;
        if proposal.target_skill_id != target_skill_id {
            return Err(ProposalError::ApprovalMismatch(
                "persisted target_skill_id changed before rejection".into(),
            ));
        }
        if proposal.status != ProposalStatus::Pending {
            return Err(ProposalError::NotPending(proposal.status));
        }
        let actual_rev = compute_proposal_revision_sha256(&proposal);
        if actual_rev != expected {
            return Err(ProposalError::StaleRevision {
                expected: Some(expected.to_owned()),
                actual: Some(actual_rev),
            });
        }
        let key = approval_consumption_key(
            &proposal.proposal_id,
            &proposal.target_skill_id,
            proposal.original_sha256.as_deref(),
            &proposal.proposed_sha256,
        );
        if regular_file_exists_contained_at(lock.locks_dir(), &[&format!("consumed-{key}.used")])? {
            let status = if regular_file_exists_contained_at(
                lock.locks_dir(),
                &[&format!("applied-{key}.done")],
            )? {
                ProposalStatus::Applied
            } else {
                ProposalStatus::Indeterminate
            };
            return Err(ProposalError::NotPending(status));
        }
        proposal.status = ProposalStatus::Rejected;
        self.persist_proposal_update(&proposal_id, &proposal)?;
        Ok(proposal)
    }

    /// Approves and promotes a pending proposal after verifying its canonical `revision_sha256`,
    /// delegating to `approve_and_promote` with the exact 4-field `ProposalApproval`.
    pub fn approve_proposal_by_revision(
        &self,
        proposal_id: &str,
        expected_revision_sha256: &str,
    ) -> Result<PromotionResult, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let expected = expected_revision_sha256.trim();
        if expected.is_empty() {
            return Err(ProposalError::InvalidIdentifier(
                "expected_revision_sha256 must be non-empty".into(),
            ));
        }
        let proposal = self.load_proposal(&proposal_id)?;
        verify_proposal_integrity(&proposal, &proposal_id)?;
        if proposal.status != ProposalStatus::Pending {
            return Err(ProposalError::NotPending(proposal.status));
        }
        let actual_rev = compute_proposal_revision_sha256(&proposal);
        if actual_rev != expected {
            return Err(ProposalError::StaleRevision {
                expected: Some(expected.to_owned()),
                actual: Some(actual_rev),
            });
        }
        let approval = ProposalApproval {
            proposal_id: proposal.proposal_id,
            target_skill_id: proposal.target_skill_id,
            original_sha256: proposal.original_sha256,
            proposed_sha256: proposal.proposed_sha256,
        };
        self.approve_and_promote(&approval)
    }
}
