//! Pinned provenance and unconditional revocation admission for skills.
//!
//! Extends the OS-trusted managed-policy boundary (`hermes_config::managed_policy::PolicyFs`)
//! with an optional machine-level `skill-admission.json` policy. Absent policy returns
//! `Ok(None)`; malformed, unreadable or untrusted configured policy fails closed.
//! Revocations ALWAYS take unconditional precedence over pins, caches and user config.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};

use hermes_config::managed_policy::{
    default_managed_policy_path, ManagedPolicyError, PolicyFs, SystemPolicyFs, MAX_POLICY_BYTES,
};
use serde::{Deserialize, Serialize};

#[path = "admission_canon.rs"]
mod canon;
#[path = "admission_fs.rs"]
mod fs_verify;
#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;

pub use canon::{
    canonicalize_commit_sha, canonicalize_repo_url, canonicalize_sha256, canonicalize_skill_id,
    canonicalize_subdir,
};
pub use fs_verify::{read_and_fingerprint_skill_dir, VerifiedSkillBundle};

use canon::{sha256_hex, NoDupJson};

/// Only supported skill admission policy schema version in V1.
pub const SKILL_ADMISSION_SCHEMA_VERSION: u32 = 1;
const SKILL_ADMISSION_FILENAME: &str = "skill-admission.json";

/// Fail-closed admission error variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdmissionError {
    PolicyLoad(String),
    InvalidPolicy(String),
    InvalidInput(String),
    UnsafeFile(String),
    BudgetExceeded(String),
    Io(String),
    Revoked { reason: String },
    UnverifiableProvenance(String),
    PinMismatch(String),
    UnpinnedSkill(String),
}

impl fmt::Display for AdmissionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PolicyLoad(m) => write!(f, "skill admission policy load failed: {m}"),
            Self::InvalidPolicy(m) => write!(f, "invalid skill admission policy: {m}"),
            Self::InvalidInput(m) => write!(f, "invalid skill admission input: {m}"),
            Self::UnsafeFile(m) => write!(f, "unsafe skill file: {m}"),
            Self::BudgetExceeded(m) => write!(f, "skill bundle budget exceeded: {m}"),
            Self::Io(m) => write!(f, "skill admission I/O error: {m}"),
            Self::Revoked { reason } => write!(f, "skill revoked by admission policy: {reason}"),
            Self::UnverifiableProvenance(m) => {
                write!(
                    f,
                    "skill provenance missing under active revocation policy: {m}"
                )
            }
            Self::PinMismatch(m) => write!(f, "skill provenance pin mismatch: {m}"),
            Self::UnpinnedSkill(id) => write!(f, "unpinned skill '{id}' denied by policy"),
        }
    }
}

impl std::error::Error for AdmissionError {}

impl From<ManagedPolicyError> for AdmissionError {
    fn from(err: ManagedPolicyError) -> Self {
        Self::PolicyLoad(err.to_string())
    }
}

impl From<std::io::Error> for AdmissionError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Optional source provenance metadata for a skill.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillSourceProvenance {
    #[serde(default)]
    pub repo_url: Option<String>,
    #[serde(default)]
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub subdir: Option<String>,
}

/// Pinned provenance and exact full-content SHA-256 requirement for a skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillProvenancePin {
    pub skill_id: String,
    #[serde(default)]
    pub repo_url: Option<String>,
    #[serde(default)]
    pub commit_sha: Option<String>,
    #[serde(default)]
    pub subdir: Option<String>,
    pub content_sha256: String,
}

/// Unconditional revocation rule matching any populated criterion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillRevocation {
    #[serde(default)]
    pub skill_id: Option<String>,
    #[serde(default)]
    pub content_sha256: Option<String>,
    #[serde(default)]
    pub repo_url: Option<String>,
    #[serde(default)]
    pub commit_sha: Option<String>,
    pub reason: String,
}

/// Validated, immutable machine-level skill admission policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillAdmissionPolicy {
    schema_version: u32,
    require_pinned: bool,
    pins: Vec<SkillProvenancePin>,
    revocations: Vec<SkillRevocation>,
    policy_sha256: String,
}

impl SkillAdmissionPolicy {
    #[must_use]
    pub fn schema_version(&self) -> u32 {
        self.schema_version
    }

    #[must_use]
    pub fn require_pinned(&self) -> bool {
        self.require_pinned
    }

    #[must_use]
    pub fn pins(&self) -> &[SkillProvenancePin] {
        &self.pins
    }

    #[must_use]
    pub fn revocations(&self) -> &[SkillRevocation] {
        &self.revocations
    }

    #[must_use]
    pub fn policy_sha256(&self) -> &str {
        &self.policy_sha256
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAdmissionPolicy {
    schema_version: u32,
    #[serde(default)]
    require_pinned: bool,
    #[serde(default)]
    pins: Vec<SkillProvenancePin>,
    #[serde(default)]
    revocations: Vec<SkillRevocation>,
}

/// Positive admission outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionDecision {
    AllowedNoPolicy,
    AllowedPinned,
    AllowedUnpinned,
}

/// Returns the default OS-trusted path for `skill-admission.json` alongside managed `policy.json`.
pub fn default_skill_admission_policy_path() -> Result<PathBuf, AdmissionError> {
    Ok(default_managed_policy_path()?.with_file_name(SKILL_ADMISSION_FILENAME))
}

/// Loads the optional OS-trusted `skill-admission.json` policy (absent -> `Ok(None)`).
pub fn load_skill_admission_policy() -> Result<Option<SkillAdmissionPolicy>, AdmissionError> {
    let path = default_skill_admission_policy_path()?;
    load_skill_admission_policy_with(&path, &SystemPolicyFs)
}

/// Loads and validates `skill-admission.json` through an injectable [`PolicyFs`].
pub fn load_skill_admission_policy_with(
    path: &Path,
    fs: &dyn PolicyFs,
) -> Result<Option<SkillAdmissionPolicy>, AdmissionError> {
    let Some(bytes) = fs.verify_and_read(path, MAX_POLICY_BYTES)? else {
        return Ok(None);
    };
    let raw = String::from_utf8(bytes)
        .map_err(|_| AdmissionError::InvalidPolicy("policy file is not valid UTF-8".into()))?;
    parse_skill_admission_policy(&raw).map(Some)
}

/// Parses and canonicalises a `skill-admission.json` document fail-closed.
pub fn parse_skill_admission_policy(raw: &str) -> Result<SkillAdmissionPolicy, AdmissionError> {
    serde_json::from_str::<NoDupJson>(raw)
        .map_err(|e| AdmissionError::InvalidPolicy(e.to_string()))?;
    let parsed: RawAdmissionPolicy =
        serde_json::from_str(raw).map_err(|e| AdmissionError::InvalidPolicy(e.to_string()))?;
    if parsed.schema_version != SKILL_ADMISSION_SCHEMA_VERSION {
        return Err(AdmissionError::InvalidPolicy(format!(
            "unsupported schema_version {}",
            parsed.schema_version
        )));
    }
    let mut pins = Vec::with_capacity(parsed.pins.len());
    let mut seen_pins = HashSet::new();
    for pin in parsed.pins {
        let skill_id = canonicalize_skill_id(&pin.skill_id)?;
        if !seen_pins.insert(skill_id.clone()) {
            return Err(AdmissionError::InvalidPolicy(format!(
                "duplicate pin for '{skill_id}'"
            )));
        }
        pins.push(SkillProvenancePin {
            skill_id,
            repo_url: pin
                .repo_url
                .as_deref()
                .map(canonicalize_repo_url)
                .transpose()?,
            commit_sha: pin
                .commit_sha
                .as_deref()
                .map(canonicalize_commit_sha)
                .transpose()?,
            subdir: pin.subdir.as_deref().map(canonicalize_subdir).transpose()?,
            content_sha256: canonicalize_sha256(&pin.content_sha256)?,
        });
    }
    let mut revocations = Vec::with_capacity(parsed.revocations.len());
    for rev in parsed.revocations {
        let reason = rev.reason.trim().to_owned();
        if reason.is_empty() {
            return Err(AdmissionError::InvalidPolicy(
                "revocation requires reason".into(),
            ));
        }
        let skill_id = rev
            .skill_id
            .as_deref()
            .map(canonicalize_skill_id)
            .transpose()?;
        let content_sha256 = rev
            .content_sha256
            .as_deref()
            .map(canonicalize_sha256)
            .transpose()?;
        let repo_url = rev
            .repo_url
            .as_deref()
            .map(canonicalize_repo_url)
            .transpose()?;
        let commit_sha = rev
            .commit_sha
            .as_deref()
            .map(canonicalize_commit_sha)
            .transpose()?;
        if skill_id.is_none()
            && content_sha256.is_none()
            && repo_url.is_none()
            && commit_sha.is_none()
        {
            return Err(AdmissionError::InvalidPolicy(
                "revocation requires a match field".into(),
            ));
        }
        revocations.push(SkillRevocation {
            skill_id,
            content_sha256,
            repo_url,
            commit_sha,
            reason,
        });
    }
    Ok(SkillAdmissionPolicy {
        schema_version: parsed.schema_version,
        require_pinned: parsed.require_pinned,
        pins,
        revocations,
        policy_sha256: sha256_hex(raw.as_bytes()),
    })
}

fn check_revocations(
    policy: &SkillAdmissionPolicy,
    skill_id: &str,
    content_sha: &str,
    repo_url: Option<&str>,
    commit_sha: Option<&str>,
) -> Result<(), AdmissionError> {
    for rev in &policy.revocations {
        if rev.skill_id.as_deref() == Some(skill_id)
            || rev.content_sha256.as_deref() == Some(content_sha)
            || (repo_url.is_some() && rev.repo_url.as_deref() == repo_url)
            || (commit_sha.is_some() && rev.commit_sha.as_deref() == commit_sha)
        {
            return Err(AdmissionError::Revoked {
                reason: rev.reason.clone(),
            });
        }
        if rev.repo_url.is_some() && repo_url.is_none() {
            return Err(AdmissionError::UnverifiableProvenance(
                "repo_url provenance required to evaluate repository revocations".into(),
            ));
        }
        if rev.commit_sha.is_some() && commit_sha.is_none() {
            return Err(AdmissionError::UnverifiableProvenance(
                "commit_sha provenance required to evaluate commit revocations".into(),
            ));
        }
    }
    Ok(())
}

/// Evaluates skill admission fail-closed. Revocations ALWAYS override pins and caches.
pub fn evaluate_admission(
    policy: Option<&SkillAdmissionPolicy>,
    skill_id: &str,
    provenance: Option<&SkillSourceProvenance>,
    bundle: &VerifiedSkillBundle,
) -> Result<AdmissionDecision, AdmissionError> {
    let skill_id = canonicalize_skill_id(skill_id)?;
    let content_sha = bundle.content_sha256();
    let repo_url = provenance
        .and_then(|p| p.repo_url.as_deref())
        .map(canonicalize_repo_url)
        .transpose()?;
    let commit_sha = provenance
        .and_then(|p| p.commit_sha.as_deref())
        .map(canonicalize_commit_sha)
        .transpose()?;
    let subdir = provenance
        .and_then(|p| p.subdir.as_deref())
        .map(canonicalize_subdir)
        .transpose()?;

    let Some(policy) = policy else {
        return Ok(AdmissionDecision::AllowedNoPolicy);
    };
    check_revocations(
        policy,
        &skill_id,
        content_sha,
        repo_url.as_deref(),
        commit_sha.as_deref(),
    )?;

    if let Some(pin) = policy.pins.iter().find(|p| p.skill_id == skill_id) {
        if pin.content_sha256 != content_sha {
            return Err(AdmissionError::PinMismatch(format!(
                "content_sha256 mismatch for '{skill_id}'"
            )));
        }
        if pin.repo_url.is_some() && pin.repo_url != repo_url {
            return Err(AdmissionError::PinMismatch(format!(
                "repo_url mismatch for '{skill_id}'"
            )));
        }
        if pin.commit_sha.is_some() && pin.commit_sha != commit_sha {
            return Err(AdmissionError::PinMismatch(format!(
                "commit_sha mismatch for '{skill_id}'"
            )));
        }
        if pin.subdir.is_some() && pin.subdir != subdir {
            return Err(AdmissionError::PinMismatch(format!(
                "subdir mismatch for '{skill_id}'"
            )));
        }
        return Ok(AdmissionDecision::AllowedPinned);
    }

    if policy.require_pinned {
        return Err(AdmissionError::UnpinnedSkill(skill_id));
    }
    Ok(AdmissionDecision::AllowedUnpinned)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    skill_id: String,
    content_sha256: String,
    repo_url: Option<String>,
    commit_sha: Option<String>,
    subdir: Option<String>,
}

/// Policy- and provenance-keyed admission cache that always re-checks revocations before returning hits.
#[derive(Debug, Default)]
pub struct AdmissionCache {
    policy_sha256: Option<String>,
    entries: HashMap<CacheKey, AdmissionDecision>,
}

impl AdmissionCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluates admission, keying by full canonical provenance and unconditionally checking revocations.
    pub fn evaluate_cached(
        &mut self,
        policy: Option<&SkillAdmissionPolicy>,
        skill_id: &str,
        provenance: Option<&SkillSourceProvenance>,
        bundle: &VerifiedSkillBundle,
    ) -> Result<AdmissionDecision, AdmissionError> {
        let current_fp = policy.map(|p| p.policy_sha256.clone());
        if self.policy_sha256 != current_fp {
            self.entries.clear();
            self.policy_sha256 = current_fp;
        }
        let canon_id = canonicalize_skill_id(skill_id)?;
        let repo_url = provenance
            .and_then(|p| p.repo_url.as_deref())
            .map(canonicalize_repo_url)
            .transpose()?;
        let commit_sha = provenance
            .and_then(|p| p.commit_sha.as_deref())
            .map(canonicalize_commit_sha)
            .transpose()?;
        let subdir = provenance
            .and_then(|p| p.subdir.as_deref())
            .map(canonicalize_subdir)
            .transpose()?;
        if let Some(pol) = policy {
            check_revocations(
                pol,
                &canon_id,
                bundle.content_sha256(),
                repo_url.as_deref(),
                commit_sha.as_deref(),
            )?;
        }
        let key = CacheKey {
            skill_id: canon_id,
            content_sha256: bundle.content_sha256().to_owned(),
            repo_url,
            commit_sha,
            subdir,
        };
        if let Some(&decision) = self.entries.get(&key) {
            return Ok(decision);
        }
        let decision = evaluate_admission(policy, skill_id, provenance, bundle)?;
        self.entries.insert(key, decision);
        Ok(decision)
    }
}
