//! Exact-revision reviewable skill proposals staged outside live discovery.
//!
//! Pending proposals live in a separate staging directory (never inside the live
//! skills root), carry a byte-faithful unified diff, and require a single-use
//! [`ProposalApproval`] bound to `(proposal_id, target_skill_id, original_sha256, proposed_sha256)`.
//! Promotion holds a globally exclusive OS-kernel mutation lock under
//! `<skills_root>/.skill-locks/<target_skill_id>.lock` (shared with `FileSkillStore`
//! `save`/`delete`), transitions the proposal durably to `Applying` before touching
//! the live skill, scans the exact promoted bytes with `SkillGuard`, atomically
//! replaces the live `SKILL.md` with symlink/containment enforcement, and marks the
//! proposal `Applied`.

use std::fmt;
use std::fs;
use std::path::PathBuf;

use hermes_core::types::Skill;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::guard::{SkillGuard, MAX_SINGLE_SKILL_FILE_BYTES};
use crate::store::MAX_SKILL_NAME_LENGTH;

#[path = "proposals_fs.rs"]
mod fs_ops;
#[cfg(test)]
#[path = "proposals_tests.rs"]
mod tests;

pub(crate) use fs_ops::acquire_skill_mutation_lock;
use fs_ops::{
    ensure_dir_durable, read_optional_bounded_utf8, verify_dir_no_symlink, write_atomic_no_replace,
    write_atomic_replace_contained, MAX_PROPOSAL_RECORD_BYTES,
};

/// Lifecycle state of a staged skill proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    Pending,
    Applying,
    Applied,
    Rejected,
}

/// Staged, reviewable proposal targeting a single skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillProposal {
    pub proposal_id: String,
    pub target_skill_id: String,
    pub original_sha256: Option<String>,
    pub proposed_sha256: String,
    pub proposed_content: String,
    pub unified_diff: String,
    pub status: ProposalStatus,
}

/// Single-use operator approval bound to exact target identity and revisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposalApproval {
    pub proposal_id: String,
    pub target_skill_id: String,
    pub original_sha256: Option<String>,
    pub proposed_sha256: String,
}

/// Outcome of a verified atomic skill promotion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromotionResult {
    pub proposal_id: String,
    pub target_skill_id: String,
    pub promoted_path: PathBuf,
    pub promoted_sha256: String,
}

/// Typed fail-closed errors for skill proposal staging and promotion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalError {
    InvalidIdentifier(String),
    UnsafeStagingRoot(String),
    UnsafeFile(String),
    BudgetExceeded(String),
    AlreadyExists(String),
    NotFound(String),
    NotPending(ProposalStatus),
    ApprovalMismatch(String),
    StaleRevision {
        expected: Option<String>,
        actual: Option<String>,
    },
    GuardRejected(String),
    LockBusy(PathBuf),
    Io(String),
}

impl fmt::Display for ProposalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentifier(m) => write!(f, "invalid proposal identifier: {m}"),
            Self::UnsafeStagingRoot(m) => write!(f, "unsafe proposal staging root: {m}"),
            Self::UnsafeFile(m) => write!(f, "unsafe skill proposal file: {m}"),
            Self::BudgetExceeded(m) => write!(f, "proposal exceeds size budget: {m}"),
            Self::AlreadyExists(id) => write!(f, "proposal '{id}' already exists"),
            Self::NotFound(id) => write!(f, "proposal '{id}' not found"),
            Self::NotPending(s) => write!(f, "proposal is no longer pending (status: {s:?})"),
            Self::ApprovalMismatch(m) => write!(f, "approval binding mismatch: {m}"),
            Self::StaleRevision { expected, actual } => write!(
                f,
                "stale skill revision: expected {expected:?}, found {actual:?}"
            ),
            Self::GuardRejected(m) => write!(f, "skill guard rejected proposed content: {m}"),
            Self::LockBusy(p) => write!(f, "mutation lock busy at {}", p.display()),
            Self::Io(m) => write!(f, "proposal I/O error: {m}"),
        }
    }
}

impl std::error::Error for ProposalError {}

impl From<std::io::Error> for ProposalError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn validate_id(raw: &str) -> Result<String, ProposalError> {
    let norm = raw.trim().to_ascii_lowercase();
    if norm.is_empty()
        || norm == "."
        || norm.starts_with('.')
        || norm.starts_with('-')
        || norm.ends_with('.')
        || norm.contains("..")
        || norm.len() > MAX_SKILL_NAME_LENGTH
        || !norm.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
    {
        return Err(ProposalError::InvalidIdentifier(format!(
            "invalid id '{raw}'"
        )));
    }
    Ok(norm)
}

fn format_diff_lines(prefix: char, text: &str) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for segment in text.split_inclusive('\n') {
        if let Some(body) = segment.strip_suffix("\r\n") {
            lines.push(format!("{prefix}{body}<CRLF>"));
        } else if let Some(body) = segment.strip_suffix('\n') {
            lines.push(format!("{prefix}{body}<LF>"));
        } else {
            lines.push(format!("{prefix}{segment}"));
            lines.push("\\ No newline at end of file".to_owned());
        }
    }
    lines
}

/// Builds a deterministic, byte-faithful unified diff preserving CRLF vs LF and
/// missing final newlines alongside revision SHA-256 digests.
#[must_use]
pub fn build_unified_diff(skill_id: &str, original: Option<&str>, proposed: &str) -> String {
    let orig_sha = original
        .map(|s| sha256_hex(s.as_bytes()))
        .unwrap_or_else(|| "none".to_owned());
    let prop_sha = sha256_hex(proposed.as_bytes());
    let orig_lines = original
        .map(|s| format_diff_lines('-', s))
        .unwrap_or_default();
    let prop_lines = format_diff_lines('+', proposed);

    let mut out = Vec::with_capacity(orig_lines.len() + prop_lines.len() + 3);
    out.push(format!("--- a/{skill_id}/SKILL.md (sha256: {orig_sha})"));
    out.push(format!("+++ b/{skill_id}/SKILL.md (sha256: {prop_sha})"));
    out.push(format!(
        "@@ -1,{} +1,{} @@",
        orig_lines.len(),
        prop_lines.len()
    ));
    out.extend(orig_lines);
    out.extend(prop_lines);
    out.join("\n")
}

fn verify_proposal_integrity(
    proposal: &SkillProposal,
    expected_id: &str,
) -> Result<(), ProposalError> {
    if validate_id(&proposal.proposal_id)? != expected_id {
        return Err(ProposalError::ApprovalMismatch(format!(
            "persisted proposal_id '{}' does not match filename '{expected_id}'",
            proposal.proposal_id
        )));
    }
    let target = validate_id(&proposal.target_skill_id)?;
    if proposal.proposed_content.len() > MAX_SINGLE_SKILL_FILE_BYTES {
        return Err(ProposalError::BudgetExceeded(
            "persisted proposed SKILL.md exceeds maximum byte size".into(),
        ));
    }
    let actual_sha = sha256_hex(proposal.proposed_content.as_bytes());
    if actual_sha != proposal.proposed_sha256 {
        return Err(ProposalError::ApprovalMismatch(
            "staged proposal content digest does not match proposed_sha256".into(),
        ));
    }
    let orig_sha = proposal.original_sha256.as_deref().unwrap_or("none");
    let expected_orig_hdr = format!("--- a/{target}/SKILL.md (sha256: {orig_sha})");
    let expected_prop_hdr = format!("+++ b/{target}/SKILL.md (sha256: {actual_sha})");
    let diff_lines: Vec<&str> = proposal.unified_diff.lines().collect();
    let expected_plus = format_diff_lines('+', &proposal.proposed_content);
    if diff_lines.first().copied() != Some(expected_orig_hdr.as_str())
        || diff_lines.get(1).copied() != Some(expected_prop_hdr.as_str())
        || diff_lines.len() < expected_plus.len() + 3
        || diff_lines[diff_lines.len() - expected_plus.len()..]
            .iter()
            .zip(expected_plus.iter())
            .any(|(a, b)| *a != b.as_str())
    {
        return Err(ProposalError::ApprovalMismatch(
            "persisted unified_diff does not match proposal identity or proposed content".into(),
        ));
    }
    Ok(())
}

/// Manages staged skill proposals outside live skill discovery and atomic exact-revision promotion.
pub struct SkillProposalStore {
    skills_root: PathBuf,
    staging_root: PathBuf,
}

impl SkillProposalStore {
    /// Creates a store after verifying `staging_root` is completely outside `skills_root`.
    pub fn new(skills_root: PathBuf, staging_root: PathBuf) -> Result<Self, ProposalError> {
        ensure_dir_durable(Some(&skills_root))?;
        ensure_dir_durable(Some(&staging_root))?;
        let skills_real = verify_dir_no_symlink(&skills_root)?;
        let staging_real = verify_dir_no_symlink(&staging_root)?;
        if staging_real.starts_with(&skills_real) || skills_real.starts_with(&staging_real) {
            return Err(ProposalError::UnsafeStagingRoot(
                "staging_root must not overlap skills_root".into(),
            ));
        }
        Ok(Self {
            skills_root: skills_real,
            staging_root: staging_real,
        })
    }

    fn proposal_file_name(proposal_id: &str) -> String {
        format!("{proposal_id}.json")
    }

    fn load_proposal(&self, proposal_id: &str) -> Result<SkillProposal, ProposalError> {
        let file_name = Self::proposal_file_name(proposal_id);
        let Some(raw) = read_optional_bounded_utf8(
            &self.staging_root,
            &[&file_name],
            MAX_PROPOSAL_RECORD_BYTES,
        )?
        else {
            return Err(ProposalError::NotFound(proposal_id.to_owned()));
        };
        serde_json::from_str(&raw).map_err(|e| ProposalError::Io(e.to_string()))
    }

    fn persist_proposal_update(&self, proposal: &SkillProposal) -> Result<(), ProposalError> {
        let bytes = serde_json::to_vec_pretty(proposal).expect("SkillProposal JSON is infallible");
        let file_name = Self::proposal_file_name(&proposal.proposal_id);
        write_atomic_replace_contained(&self.staging_root, None, &file_name, &bytes)?;
        Ok(())
    }

    /// Stages a new reviewable proposal targeting `target_skill_id` outside live discovery.
    pub fn stage_proposal(
        &self,
        proposal_id: &str,
        target_skill_id: &str,
        proposed_content: &str,
    ) -> Result<SkillProposal, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let target_skill_id = validate_id(target_skill_id)?;
        if proposed_content.len() > MAX_SINGLE_SKILL_FILE_BYTES {
            return Err(ProposalError::BudgetExceeded(
                "proposed SKILL.md exceeds maximum byte size".into(),
            ));
        }

        let original = read_optional_bounded_utf8(
            &self.skills_root,
            &[&target_skill_id, "SKILL.md"],
            MAX_SINGLE_SKILL_FILE_BYTES,
        )?;
        let original_sha256 = original.as_deref().map(|s| sha256_hex(s.as_bytes()));
        let proposed_sha256 = sha256_hex(proposed_content.as_bytes());
        let unified_diff =
            build_unified_diff(&target_skill_id, original.as_deref(), proposed_content);

        let proposal = SkillProposal {
            proposal_id: proposal_id.clone(),
            target_skill_id,
            original_sha256,
            proposed_sha256,
            proposed_content: proposed_content.to_owned(),
            unified_diff,
            status: ProposalStatus::Pending,
        };
        let bytes = serde_json::to_vec_pretty(&proposal).expect("SkillProposal JSON is infallible");
        let file_name = Self::proposal_file_name(&proposal_id);
        write_atomic_no_replace(&self.staging_root, &file_name, &proposal_id, &bytes)?;
        Ok(proposal)
    }

    /// Lists all currently pending proposals after verifying integrity and review diff fidelity.
    pub fn list_pending(&self) -> Result<Vec<SkillProposal>, ProposalError> {
        let staging = verify_dir_no_symlink(&self.staging_root)?;
        let mut out = Vec::new();
        for entry in fs::read_dir(&staging)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let expected_id = validate_id(stem)?;
            let prop = self.load_proposal(&expected_id)?;
            verify_proposal_integrity(&prop, &expected_id)?;
            if prop.status == ProposalStatus::Pending {
                out.push(prop);
            }
        }
        out.sort_by(|a, b| a.proposal_id.cmp(&b.proposal_id));
        Ok(out)
    }

    /// Rejects a pending proposal atomically under the live skill mutation lock.
    pub fn reject_proposal(&self, proposal_id: &str) -> Result<SkillProposal, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let pre = self.load_proposal(&proposal_id)?;
        let target_skill_id = validate_id(&pre.target_skill_id)?;
        let _lock = acquire_skill_mutation_lock(&self.skills_root, &target_skill_id)?;

        let mut proposal = self.load_proposal(&proposal_id)?;
        if validate_id(&proposal.proposal_id)? != proposal_id
            || validate_id(&proposal.target_skill_id)? != target_skill_id
        {
            return Err(ProposalError::ApprovalMismatch(
                "persisted proposal identity changed or mismatches lock target".into(),
            ));
        }
        if proposal.status != ProposalStatus::Pending {
            return Err(ProposalError::NotPending(proposal.status));
        }
        proposal.status = ProposalStatus::Rejected;
        self.persist_proposal_update(&proposal)?;
        Ok(proposal)
    }

    /// Verifies exact 4-field approval binding & live revision, scans exact bytes with
    /// `SkillGuard`, durably consumes the approval (`Applying`), atomically promotes live
    /// `SKILL.md`, and finalises (`Applied`) under the globally exclusive per-skill lock.
    pub fn approve_and_promote(
        &self,
        approval: &ProposalApproval,
    ) -> Result<PromotionResult, ProposalError> {
        let proposal_id = validate_id(&approval.proposal_id)?;
        let target_skill_id = validate_id(&approval.target_skill_id)?;
        let _lock = acquire_skill_mutation_lock(&self.skills_root, &target_skill_id)?;

        let mut proposal = self.load_proposal(&proposal_id)?;
        if proposal.status != ProposalStatus::Pending {
            return Err(ProposalError::NotPending(proposal.status));
        }
        if proposal.proposal_id != proposal_id
            || proposal.target_skill_id != target_skill_id
            || proposal.original_sha256 != approval.original_sha256
            || proposal.proposed_sha256 != approval.proposed_sha256
        {
            return Err(ProposalError::ApprovalMismatch(
                "approval does not match staged proposal identity or revision digests".into(),
            ));
        }
        verify_proposal_integrity(&proposal, &proposal_id)?;

        let current_live = read_optional_bounded_utf8(
            &self.skills_root,
            &[&target_skill_id, "SKILL.md"],
            MAX_SINGLE_SKILL_FILE_BYTES,
        )?;
        let current_sha = current_live.as_deref().map(|s| sha256_hex(s.as_bytes()));
        if current_sha != proposal.original_sha256 {
            return Err(ProposalError::StaleRevision {
                expected: proposal.original_sha256.clone(),
                actual: current_sha,
            });
        }

        let candidate = Skill {
            name: target_skill_id.clone(),
            content: proposal.proposed_content.clone(),
            category: None,
            description: None,
        };
        SkillGuard::for_loaded_skills()
            .scan_security_only(&candidate)
            .map_err(|e| ProposalError::GuardRejected(e.to_string()))?;

        // Durably consume the single-use approval BEFORE mutating the live skill file.
        proposal.status = ProposalStatus::Applying;
        self.persist_proposal_update(&proposal)?;

        let promoted_path = write_atomic_replace_contained(
            &self.skills_root,
            Some(&target_skill_id),
            "SKILL.md",
            proposal.proposed_content.as_bytes(),
        )?;

        proposal.status = ProposalStatus::Applied;
        self.persist_proposal_update(&proposal)?;

        Ok(PromotionResult {
            proposal_id,
            target_skill_id,
            promoted_path,
            promoted_sha256: proposal.proposed_sha256,
        })
    }

    /// Reconciles a proposal left in [`ProposalStatus::Applying`] after a crash.
    ///
    /// If the live `SKILL.md` already matches `proposed_sha256`, the proposal is
    /// finalised as `Applied`. Otherwise it is finalised as `Rejected` so the
    /// single-use approval can never be replayed.
    pub fn recover_interrupted_promotion(
        &self,
        proposal_id: &str,
    ) -> Result<SkillProposal, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let pre = self.load_proposal(&proposal_id)?;
        let target_skill_id = validate_id(&pre.target_skill_id)?;
        let _lock = acquire_skill_mutation_lock(&self.skills_root, &target_skill_id)?;

        let mut proposal = self.load_proposal(&proposal_id)?;
        verify_proposal_integrity(&proposal, &proposal_id)?;
        if proposal.target_skill_id != target_skill_id {
            return Err(ProposalError::ApprovalMismatch(
                "persisted target_skill_id changed during recovery".into(),
            ));
        }
        if proposal.status != ProposalStatus::Applying {
            return Err(ProposalError::NotPending(proposal.status));
        }
        let current_live = read_optional_bounded_utf8(
            &self.skills_root,
            &[&target_skill_id, "SKILL.md"],
            MAX_SINGLE_SKILL_FILE_BYTES,
        )?;
        let current_sha = current_live.as_deref().map(|s| sha256_hex(s.as_bytes()));
        proposal.status = if current_sha.as_deref() == Some(proposal.proposed_sha256.as_str()) {
            ProposalStatus::Applied
        } else {
            ProposalStatus::Rejected
        };
        self.persist_proposal_update(&proposal)?;
        Ok(proposal)
    }

    #[cfg(test)]
    pub(crate) fn skills_root(&self) -> &std::path::Path {
        &self.skills_root
    }
}
