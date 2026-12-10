//! Exact-revision reviewable skill proposals staged outside live discovery.
//!
//! V1 targets root-level skills (`<skills_root>/<skill_id>/SKILL.md`) and fails closed
//! if a categorised skill with the same ID (`<skills_root>/<category>/<skill_id>/SKILL.md`)
//! already exists. Pending proposals live in a separate staging directory (never inside the
//! live skills root), carry a byte-faithful unified diff regenerated and verified against
//! exact original and proposed bytes, and require a single-use [`ProposalApproval`]
//! bound to `(proposal_id, target_skill_id, original_sha256, proposed_sha256)`.
//! Promotion holds a globally exclusive OS-kernel mutation lock under
//! `<skills_root>/.skill-locks/<target_skill_id>.lock` (shared with `FileSkillStore`
//! `save`/`delete`), transitions the proposal durably to `Applying`, claims a globally
//! shared single-use consumption marker under `<skills_root>/.skill-locks/` before touching
//! the live skill, scans exact bytes with `SkillGuard`, atomically replaces the live
//! `SKILL.md` with handle-relative containment, and marks `Applied`.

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
    ensure_dir_durable, read_optional_bounded_utf8, regular_file_exists_contained,
    verify_dir_no_symlink, write_atomic_no_replace, write_atomic_replace_contained, LOCKS_SUBDIR,
    MAX_PROPOSAL_RECORD_BYTES, MAX_STAGED_PROPOSAL_RECORD_BYTES,
};

const APPROVAL_CONSUMPTION_DOMAIN: &[u8] = b"hermes-proposal-approval-v1\0";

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
    #[serde(default)]
    pub original_content: Option<String>,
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

fn approval_consumption_key(
    proposal_id: &str,
    target_skill_id: &str,
    original_sha256: Option<&str>,
    proposed_sha256: &str,
) -> String {
    let mut h = Sha256::new();
    h.update(APPROVAL_CONSUMPTION_DOMAIN);
    for field in [
        proposal_id,
        target_skill_id,
        original_sha256.unwrap_or("none"),
        proposed_sha256,
    ] {
        h.update((field.len() as u64).to_le_bytes());
        h.update(field.as_bytes());
    }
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

fn format_diff_lines(prefix: char, text: &str) -> (usize, Vec<String>) {
    if text.is_empty() {
        return (0, Vec::new());
    }
    let mut lines = Vec::new();
    let mut content_count = 0usize;
    for segment in text.split_inclusive('\n') {
        content_count += 1;
        if let Some(body) = segment.strip_suffix("\r\n") {
            let escaped = body.replace('\r', "<CR>");
            lines.push(format!("{prefix}{escaped}<CRLF>"));
        } else if let Some(body) = segment.strip_suffix('\n') {
            let escaped = body.replace('\r', "<CR>");
            lines.push(format!("{prefix}{escaped}<LF>"));
        } else {
            let escaped = segment.replace('\r', "<CR>");
            lines.push(format!("{prefix}{escaped}"));
            lines.push("\\ No newline at end of file".to_owned());
        }
    }
    (content_count, lines)
}

/// Builds a deterministic, byte-faithful unified diff preserving CRLF, bare CR, LF,
/// missing final newlines, accurate content line counts, and revision SHA-256 digests.
#[must_use]
pub fn build_unified_diff(skill_id: &str, original: Option<&str>, proposed: &str) -> String {
    let orig_sha = original
        .map(|s| sha256_hex(s.as_bytes()))
        .unwrap_or_else(|| "none".to_owned());
    let prop_sha = sha256_hex(proposed.as_bytes());
    let (orig_count, orig_lines) = original
        .map(|s| format_diff_lines('-', s))
        .unwrap_or((0, Vec::new()));
    let (prop_count, prop_lines) = format_diff_lines('+', proposed);

    let mut out = Vec::with_capacity(orig_lines.len() + prop_lines.len() + 3);
    out.push(format!("--- a/{skill_id}/SKILL.md (sha256: {orig_sha})"));
    out.push(format!("+++ b/{skill_id}/SKILL.md (sha256: {prop_sha})"));
    out.push(format!("@@ -1,{orig_count} +1,{prop_count} @@"));
    out.extend(orig_lines);
    out.extend(prop_lines);
    out.join("\n")
}

fn verify_proposal_integrity(
    proposal: &SkillProposal,
    expected_id: &str,
) -> Result<(), ProposalError> {
    if proposal.proposal_id != expected_id || validate_id(&proposal.proposal_id)? != expected_id {
        return Err(ProposalError::ApprovalMismatch(format!(
            "persisted proposal_id '{}' does not exactly match canonical '{expected_id}'",
            proposal.proposal_id
        )));
    }
    let canon_target = validate_id(&proposal.target_skill_id)?;
    if proposal.target_skill_id != canon_target {
        return Err(ProposalError::ApprovalMismatch(format!(
            "persisted target_skill_id '{}' is not canonical",
            proposal.target_skill_id
        )));
    }
    if proposal.proposed_content.len() > MAX_SINGLE_SKILL_FILE_BYTES
        || proposal
            .original_content
            .as_ref()
            .is_some_and(|s| s.len() > MAX_SINGLE_SKILL_FILE_BYTES)
    {
        return Err(ProposalError::BudgetExceeded(
            "persisted SKILL.md content exceeds maximum byte size".into(),
        ));
    }
    let orig_sha = proposal
        .original_content
        .as_deref()
        .map(|s| sha256_hex(s.as_bytes()));
    if orig_sha != proposal.original_sha256 {
        return Err(ProposalError::ApprovalMismatch(
            "persisted original_content digest does not match original_sha256".into(),
        ));
    }
    let actual_sha = sha256_hex(proposal.proposed_content.as_bytes());
    if actual_sha != proposal.proposed_sha256 {
        return Err(ProposalError::ApprovalMismatch(
            "staged proposal content digest does not match proposed_sha256".into(),
        ));
    }
    let expected_diff = build_unified_diff(
        &canon_target,
        proposal.original_content.as_deref(),
        &proposal.proposed_content,
    );
    if proposal.unified_diff != expected_diff {
        return Err(ProposalError::ApprovalMismatch(
            "persisted unified_diff does not exactly match regenerated byte-faithful diff".into(),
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

    fn persist_proposal_update(
        &self,
        expected_proposal_id: &str,
        proposal: &SkillProposal,
    ) -> Result<(), ProposalError> {
        let bytes = serde_json::to_vec_pretty(proposal).expect("SkillProposal JSON is infallible");
        if bytes.len() > MAX_PROPOSAL_RECORD_BYTES {
            return Err(ProposalError::BudgetExceeded(
                "serialised proposal record exceeds maximum byte budget".into(),
            ));
        }
        let file_name = Self::proposal_file_name(expected_proposal_id);
        write_atomic_replace_contained(&self.staging_root, None, &file_name, &bytes)?;
        Ok(())
    }

    fn reject_if_categorised_skill_exists(
        &self,
        target_skill_id: &str,
    ) -> Result<(), ProposalError> {
        let root = verify_dir_no_symlink(&self.skills_root)?;
        for entry in fs::read_dir(&root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let Some(cat) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if cat == LOCKS_SUBDIR || cat == target_skill_id || cat.starts_with('.') {
                continue;
            }
            if regular_file_exists_contained(
                &self.skills_root,
                &[&cat, target_skill_id, "SKILL.md"],
            )? {
                return Err(ProposalError::UnsafeFile(format!(
                    "categorised skill '{cat}/{target_skill_id}' is unsupported in V1 proposals"
                )));
            }
        }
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
        self.reject_if_categorised_skill_exists(&target_skill_id)?;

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
            original_content: original,
            original_sha256,
            proposed_sha256,
            proposed_content: proposed_content.to_owned(),
            unified_diff,
            status: ProposalStatus::Pending,
        };
        let bytes = serde_json::to_vec_pretty(&proposal).expect("SkillProposal JSON is infallible");
        if bytes.len() > MAX_STAGED_PROPOSAL_RECORD_BYTES {
            return Err(ProposalError::BudgetExceeded(
                "serialised staged proposal record exceeds maximum byte budget".into(),
            ));
        }
        let file_name = Self::proposal_file_name(&proposal_id);
        write_atomic_no_replace(&self.staging_root, None, &file_name, &proposal_id, &bytes)?;
        Ok(proposal)
    }

    /// Lists all currently pending proposals after verifying complete byte-faithful diff integrity.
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
        if pre.target_skill_id != target_skill_id || pre.proposal_id != proposal_id {
            return Err(ProposalError::ApprovalMismatch(
                "persisted proposal identity is not canonical or mismatches filename".into(),
            ));
        }
        let _lock = acquire_skill_mutation_lock(&self.skills_root, &target_skill_id)?;

        let mut proposal = self.load_proposal(&proposal_id)?;
        if proposal.proposal_id != proposal_id || proposal.target_skill_id != target_skill_id {
            return Err(ProposalError::ApprovalMismatch(
                "persisted proposal identity changed or mismatches lock target".into(),
            ));
        }
        if proposal.status != ProposalStatus::Pending {
            return Err(ProposalError::NotPending(proposal.status));
        }
        proposal.status = ProposalStatus::Rejected;
        self.persist_proposal_update(&proposal_id, &proposal)?;
        Ok(proposal)
    }

    /// Verifies exact 4-field approval binding & live revision, scans exact bytes with
    /// `SkillGuard`, claims a globally shared single-use consumption marker under
    /// `<skills_root>/.skill-locks/`, transitions durably to `Applying`, atomically
    /// promotes live `SKILL.md`, and finalises (`Applied`) under exclusive lock.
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
        self.reject_if_categorised_skill_exists(&target_skill_id)?;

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

        // Fail closed immediately if this 4-field approval was already consumed in another staging root.
        let key = approval_consumption_key(
            &proposal_id,
            &target_skill_id,
            proposal.original_sha256.as_deref(),
            &proposal.proposed_sha256,
        );
        let marker_name = format!("consumed-{key}.used");
        if regular_file_exists_contained(&self.skills_root, &[LOCKS_SUBDIR, &marker_name])? {
            return Err(ProposalError::NotPending(ProposalStatus::Applied));
        }

        // Persist Applying BEFORE publishing the global consumption marker so a crash never leaves
        // a Pending proposal with an orphaned consumption marker.
        proposal.status = ProposalStatus::Applying;
        self.persist_proposal_update(&proposal_id, &proposal)?;

        match write_atomic_no_replace(
            &self.skills_root,
            Some(LOCKS_SUBDIR),
            &marker_name,
            &proposal_id,
            proposal.proposed_sha256.as_bytes(),
        ) {
            Ok(()) => {}
            Err(ProposalError::AlreadyExists(_)) => {
                proposal.status = ProposalStatus::Rejected;
                let _ = self.persist_proposal_update(&proposal_id, &proposal);
                return Err(ProposalError::NotPending(ProposalStatus::Applied));
            }
            Err(err) => return Err(err),
        }

        let promoted_path = write_atomic_replace_contained(
            &self.skills_root,
            Some(&target_skill_id),
            "SKILL.md",
            proposal.proposed_content.as_bytes(),
        )?;

        proposal.status = ProposalStatus::Applied;
        self.persist_proposal_update(&proposal_id, &proposal)?;

        Ok(PromotionResult {
            proposal_id,
            target_skill_id,
            promoted_path,
            promoted_sha256: proposal.proposed_sha256,
        })
    }

    /// Reconciles a proposal left in [`ProposalStatus::Applying`] after a crash.
    pub fn recover_interrupted_promotion(
        &self,
        proposal_id: &str,
    ) -> Result<SkillProposal, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let pre = self.load_proposal(&proposal_id)?;
        let target_skill_id = validate_id(&pre.target_skill_id)?;
        if pre.proposal_id != proposal_id || pre.target_skill_id != target_skill_id {
            return Err(ProposalError::ApprovalMismatch(
                "persisted proposal identity is not canonical or mismatches filename".into(),
            ));
        }
        let _lock = acquire_skill_mutation_lock(&self.skills_root, &target_skill_id)?;

        let mut proposal = self.load_proposal(&proposal_id)?;
        verify_proposal_integrity(&proposal, &proposal_id)?;
        if proposal.target_skill_id != target_skill_id {
            return Err(ProposalError::ApprovalMismatch(
                "persisted target_skill_id changed during recovery".into(),
            ));
        }
        if proposal.status != ProposalStatus::Applying {
            let key = approval_consumption_key(
                &proposal_id,
                &target_skill_id,
                proposal.original_sha256.as_deref(),
                &proposal.proposed_sha256,
            );
            let marker_name = format!("consumed-{key}.used");
            let marker_exists = proposal.status == ProposalStatus::Pending
                && regular_file_exists_contained(&self.skills_root, &[LOCKS_SUBDIR, &marker_name])?;
            if !marker_exists {
                return Err(ProposalError::NotPending(proposal.status));
            }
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
        self.persist_proposal_update(&proposal_id, &proposal)?;
        Ok(proposal)
    }

    #[cfg(test)]
    pub(crate) fn skills_root(&self) -> &std::path::Path {
        &self.skills_root
    }
}
