//! Exact-revision reviewable skill proposals staged outside live discovery.
//!
//! Pending proposals live in a separate staging directory (never inside the live
//! skills root), carry a unified diff, and require a single-use [`ProposalApproval`]
//! bound to `(proposal_id, target_skill_id, original_sha256, proposed_sha256)`.
//! Promotion holds a per-skill exclusive mutation lock across revision verification,
//! `SkillGuard` scanning of the exact bytes being promoted, atomic file replacement
//! and crash-safe approval consumption.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hermes_core::types::Skill;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::guard::{SkillGuard, MAX_SINGLE_SKILL_FILE_BYTES};
use crate::store::MAX_SKILL_NAME_LENGTH;

#[cfg(test)]
#[path = "proposals_tests.rs"]
mod tests;

static TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Lifecycle state of a staged skill proposal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    Pending,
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

struct MutationLockGuard {
    path: PathBuf,
}

impl MutationLockGuard {
    fn acquire(path: PathBuf) -> Result<Self, ProposalError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|err| {
                if err.kind() == std::io::ErrorKind::AlreadyExists {
                    ProposalError::LockBusy(path.clone())
                } else {
                    ProposalError::Io(err.to_string())
                }
            })?;
        Ok(Self { path })
    }
}

impl Drop for MutationLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn validate_id(raw: &str) -> Result<String, ProposalError> {
    let norm = raw.trim().to_ascii_lowercase();
    if norm.is_empty()
        || norm == "."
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

/// Builds a deterministic unified diff between optional original text and proposed text.
#[must_use]
pub fn build_unified_diff(skill_id: &str, original: Option<&str>, proposed: &str) -> String {
    let mut out = vec![
        format!("--- a/{skill_id}/SKILL.md"),
        format!("+++ b/{skill_id}/SKILL.md"),
    ];
    let orig_lines: Vec<&str> = original.map(|s| s.lines().collect()).unwrap_or_default();
    let prop_lines: Vec<&str> = proposed.lines().collect();
    out.push(format!(
        "@@ -1,{} +1,{} @@",
        orig_lines.len(),
        prop_lines.len()
    ));
    for line in orig_lines {
        out.push(format!("-{line}"));
    }
    for line in prop_lines {
        out.push(format!("+{line}"));
    }
    out.join("\n")
}

/// Manages staged skill proposals outside live skill discovery and atomic exact-revision promotion.
pub struct SkillProposalStore {
    skills_root: PathBuf,
    staging_root: PathBuf,
}

impl SkillProposalStore {
    /// Creates a store after verifying `staging_root` is completely outside `skills_root`.
    pub fn new(skills_root: PathBuf, staging_root: PathBuf) -> Result<Self, ProposalError> {
        fs::create_dir_all(&skills_root)?;
        fs::create_dir_all(&staging_root)?;
        let skills_real = fs::canonicalize(&skills_root)?;
        let staging_real = fs::canonicalize(&staging_root)?;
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

    fn proposal_path(&self, proposal_id: &str) -> PathBuf {
        self.staging_root.join(format!("{proposal_id}.json"))
    }

    fn lock_path(&self, skill_id: &str) -> PathBuf {
        self.staging_root.join(format!("{skill_id}.lock"))
    }

    fn live_skill_path(&self, skill_id: &str) -> PathBuf {
        self.skills_root.join(skill_id).join("SKILL.md")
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
        let prop_path = self.proposal_path(&proposal_id);
        if prop_path.exists() {
            return Err(ProposalError::AlreadyExists(proposal_id));
        }

        let live_path = self.live_skill_path(&target_skill_id);
        let original = read_optional_regular_utf8(&live_path)?;
        let original_sha256 = original.as_deref().map(|s| sha256_hex(s.as_bytes()));
        let proposed_sha256 = sha256_hex(proposed_content.as_bytes());
        let unified_diff =
            build_unified_diff(&target_skill_id, original.as_deref(), proposed_content);

        let proposal = SkillProposal {
            proposal_id,
            target_skill_id,
            original_sha256,
            proposed_sha256,
            proposed_content: proposed_content.to_owned(),
            unified_diff,
            status: ProposalStatus::Pending,
        };
        let bytes = serde_json::to_vec_pretty(&proposal).expect("SkillProposal JSON is infallible");
        write_atomic_exclusive(&prop_path, &bytes)?;
        Ok(proposal)
    }

    /// Lists all currently pending proposals.
    pub fn list_pending(&self) -> Result<Vec<SkillProposal>, ProposalError> {
        let mut out = Vec::new();
        for entry in fs::read_dir(&self.staging_root)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Some(raw) = read_optional_regular_utf8(&path)? {
                let prop: SkillProposal =
                    serde_json::from_str(&raw).map_err(|e| ProposalError::Io(e.to_string()))?;
                if prop.status == ProposalStatus::Pending {
                    out.push(prop);
                }
            }
        }
        out.sort_by(|a, b| a.proposal_id.cmp(&b.proposal_id));
        Ok(out)
    }

    /// Rejects a pending proposal atomically under the skill mutation lock.
    pub fn reject_proposal(&self, proposal_id: &str) -> Result<SkillProposal, ProposalError> {
        let proposal_id = validate_id(proposal_id)?;
        let prop_path = self.proposal_path(&proposal_id);
        let mut proposal = self.load_proposal(&proposal_id, &prop_path)?;
        let _lock = MutationLockGuard::acquire(self.lock_path(&proposal.target_skill_id))?;
        proposal = self.load_proposal(&proposal_id, &prop_path)?;
        if proposal.status != ProposalStatus::Pending {
            return Err(ProposalError::NotPending(proposal.status));
        }
        proposal.status = ProposalStatus::Rejected;
        let bytes = serde_json::to_vec_pretty(&proposal).expect("SkillProposal JSON is infallible");
        write_atomic_exclusive(&prop_path, &bytes)?;
        Ok(proposal)
    }

    /// Verifies exact revision & approval binding, scans exact bytes with `SkillGuard`,
    /// atomically promotes to live `SKILL.md` and consumes the proposal under exclusive lock.
    pub fn approve_and_promote(
        &self,
        approval: &ProposalApproval,
    ) -> Result<PromotionResult, ProposalError> {
        let proposal_id = validate_id(&approval.proposal_id)?;
        let target_skill_id = validate_id(&approval.target_skill_id)?;
        let _lock = MutationLockGuard::acquire(self.lock_path(&target_skill_id))?;

        let prop_path = self.proposal_path(&proposal_id);
        let mut proposal = self.load_proposal(&proposal_id, &prop_path)?;
        if proposal.status != ProposalStatus::Pending {
            return Err(ProposalError::NotPending(proposal.status));
        }
        if proposal.target_skill_id != target_skill_id
            || proposal.original_sha256 != approval.original_sha256
            || proposal.proposed_sha256 != approval.proposed_sha256
        {
            return Err(ProposalError::ApprovalMismatch(
                "approval does not match staged proposal identity or revision digests".into(),
            ));
        }
        let actual_proposed_sha = sha256_hex(proposal.proposed_content.as_bytes());
        if actual_proposed_sha != proposal.proposed_sha256 {
            return Err(ProposalError::ApprovalMismatch(
                "staged proposal content digest does not match proposed_sha256".into(),
            ));
        }

        let live_path = self.live_skill_path(&target_skill_id);
        let current_live = read_optional_regular_utf8(&live_path)?;
        let current_sha = current_live.as_deref().map(|s| sha256_hex(s.as_bytes()));
        if current_sha != proposal.original_sha256 {
            return Err(ProposalError::StaleRevision {
                expected: proposal.original_sha256.clone(),
                actual: current_sha,
            });
        }

        // Guard-scan the exact bytes being promoted while holding the exclusive mutation lock.
        let candidate = Skill {
            name: target_skill_id.clone(),
            content: proposal.proposed_content.clone(),
            category: None,
            description: None,
        };
        SkillGuard::for_loaded_skills()
            .scan_security_only(&candidate)
            .map_err(|e| ProposalError::GuardRejected(e.to_string()))?;

        write_atomic_exclusive(&live_path, proposal.proposed_content.as_bytes())?;

        proposal.status = ProposalStatus::Applied;
        let consumed =
            serde_json::to_vec_pretty(&proposal).expect("SkillProposal JSON is infallible");
        write_atomic_exclusive(&prop_path, &consumed)?;

        Ok(PromotionResult {
            proposal_id,
            target_skill_id,
            promoted_path: live_path,
            promoted_sha256: actual_proposed_sha,
        })
    }

    fn load_proposal(&self, id: &str, path: &Path) -> Result<SkillProposal, ProposalError> {
        let Some(raw) = read_optional_regular_utf8(path)? else {
            return Err(ProposalError::NotFound(id.to_owned()));
        };
        serde_json::from_str(&raw).map_err(|e| ProposalError::Io(e.to_string()))
    }
}

fn read_optional_regular_utf8(path: &Path) -> Result<Option<String>, ProposalError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(ProposalError::Io(err.to_string())),
    };
    if !meta.file_type().is_file() {
        return Err(ProposalError::UnsafeFile(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    let bytes = fs::read(path)?;
    let text = String::from_utf8(bytes)
        .map_err(|_| ProposalError::UnsafeFile("file is not valid UTF-8".into()))?;
    Ok(Some(text))
}

fn write_atomic_exclusive(path: &Path, bytes: &[u8]) -> Result<(), ProposalError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let nonce = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".prop-{}-{nonce}.tmp", std::process::id()));
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp, path)?;
    sync_parent(path)?;
    Ok(())
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<(), ProposalError> {
    if let Some(parent) = path.parent() {
        fs::File::open(parent)?.sync_all()?;
    }
    Ok(())
}

#[cfg(windows)]
fn sync_parent(_path: &Path) -> Result<(), ProposalError> {
    Ok(())
}
