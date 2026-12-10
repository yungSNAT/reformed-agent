//! Pinned provenance and unconditional revocation admission for skills.
//!
//! Extends the OS-trusted managed-policy boundary (`hermes_config::managed_policy::PolicyFs`)
//! with an optional machine-level `skill-admission.json` policy. Absent policy returns
//! `Ok(None)`; malformed, unreadable or untrusted configured policy fails closed.
//! Revocations ALWAYS take unconditional precedence over pins, caches and user config.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use hermes_config::managed_policy::{
    default_managed_policy_path, ManagedPolicyError, PolicyFs, SystemPolicyFs, MAX_POLICY_BYTES,
};
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::guard::{MAX_SINGLE_SKILL_FILE_BYTES, MAX_SKILL_FILE_COUNT};
use crate::store::MAX_SKILL_NAME_LENGTH;

#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;

/// Only supported skill admission policy schema version in V1.
pub const SKILL_ADMISSION_SCHEMA_VERSION: u32 = 1;
const SKILL_ADMISSION_FILENAME: &str = "skill-admission.json";
const BUNDLE_HASH_DOMAIN: &[u8] = b"hermes-skill-v1\0";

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

/// Optional source provenance metadata claimed for a skill.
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

/// Validated, canonicalised machine-level skill admission policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillAdmissionPolicy {
    pub schema_version: u32,
    pub require_pinned: bool,
    pub pins: Vec<SkillProvenancePin>,
    pub revocations: Vec<SkillRevocation>,
    /// SHA-256 fingerprint of raw policy JSON bytes for deterministic cache invalidation.
    pub policy_sha256: String,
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

/// Verified skill content bundle: callers MUST load skill content from `files`
/// so verified bytes always equal loaded bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSkillBundle {
    pub content_sha256: String,
    pub files: BTreeMap<String, Vec<u8>>,
}

/// Positive admission outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmissionDecision {
    AllowedNoPolicy,
    AllowedPinned,
    AllowedUnpinned,
}

struct NoDupJson;

impl<'de> Deserialize<'de> for NoDupJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = NoDupJson;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("JSON without duplicate keys")
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(NoDupJson)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
                Ok(NoDupJson)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
                Ok(NoDupJson)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(NoDupJson)
            }
            fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
                Ok(NoDupJson)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(NoDupJson)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<NoDupJson>()?.is_some() {}
                Ok(NoDupJson)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut seen = HashSet::new();
                while let Some(k) = map.next_key::<String>()? {
                    if !seen.insert(k.clone()) {
                        return Err(de::Error::custom(format!("duplicate JSON key '{k}'")));
                    }
                    let _: NoDupJson = map.next_value()?;
                }
                Ok(NoDupJson)
            }
        }
        deserializer.deserialize_any(V)
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Canonicalises a skill identifier (`[a-z0-9._-]`, 1..=128 chars, no traversal).
pub fn canonicalize_skill_id(raw: &str) -> Result<String, AdmissionError> {
    let norm = raw.trim().to_ascii_lowercase();
    if norm.is_empty()
        || norm.len() > MAX_SKILL_NAME_LENGTH
        || norm.contains("..")
        || !norm.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
    {
        return Err(AdmissionError::InvalidInput(format!(
            "invalid skill_id '{raw}'"
        )));
    }
    Ok(norm)
}

/// Canonicalises a strict HTTPS repository URL (lowercase host, stripped trailing `.git` & `/`).
pub fn canonicalize_repo_url(raw: &str) -> Result<String, AdmissionError> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .ok_or_else(|| AdmissionError::InvalidInput("repo_url must use https://".into()))?;
    if rest.contains(['@', '?', '#', '\\', ':']) || rest.chars().any(char::is_whitespace) {
        return Err(AdmissionError::InvalidInput(
            "repo_url contains disallowed authority, port, query or fragment".into(),
        ));
    }
    let Some((host, raw_path)) = rest.split_once('/') else {
        return Err(AdmissionError::InvalidInput("repo_url missing path".into()));
    };
    let host = host.to_ascii_lowercase();
    if host.is_empty() || host.contains("..") {
        return Err(AdmissionError::InvalidInput(
            "repo_url has invalid host".into(),
        ));
    }
    let path = raw_path.trim_end_matches('/');
    let path = path
        .strip_suffix(".git")
        .unwrap_or(path)
        .trim_end_matches('/');
    if path.is_empty()
        || path
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(AdmissionError::InvalidInput(
            "repo_url has invalid path".into(),
        ));
    }
    Ok(format!("https://{host}/{path}"))
}

/// Canonicalises a full 40-character lowercase Git commit SHA.
pub fn canonicalize_commit_sha(raw: &str) -> Result<String, AdmissionError> {
    let norm = raw.trim().to_ascii_lowercase();
    if norm.len() != 40 || !norm.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AdmissionError::InvalidInput(
            "commit_sha must be a 40-character hex SHA-1".into(),
        ));
    }
    Ok(norm)
}

/// Canonicalises a 64-character lowercase SHA-256 hex digest.
pub fn canonicalize_sha256(raw: &str) -> Result<String, AdmissionError> {
    let norm = raw.trim().to_ascii_lowercase();
    if norm.len() != 64 || !norm.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AdmissionError::InvalidInput(
            "content_sha256 must be a 64-character hex SHA-256".into(),
        ));
    }
    Ok(norm)
}

/// Canonicalises a relative POSIX subdirectory path without traversal or leading slashes.
pub fn canonicalize_subdir(raw: &str) -> Result<String, AdmissionError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains(['\\', ':']) {
        return Err(AdmissionError::InvalidInput("invalid subdir path".into()));
    }
    let parts: Vec<&str> = trimmed.trim_end_matches('/').split('/').collect();
    if parts.is_empty()
        || parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return Err(AdmissionError::InvalidInput(
            "invalid subdir segment".into(),
        ));
    }
    Ok(parts.join("/"))
}

/// Returns the default OS-trusted path for `skill-admission.json` alongside managed `policy.json`.
pub fn default_skill_admission_policy_path() -> Result<PathBuf, AdmissionError> {
    let policy_path = default_managed_policy_path()?;
    Ok(policy_path.with_file_name(SKILL_ADMISSION_FILENAME))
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
                "duplicate pin for skill '{skill_id}'"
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
                "revocation requires non-empty reason".into(),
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
                "revocation must specify at least one match field".into(),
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

/// Reads all regular files in `dir` safely (rejecting symlinks/reparse points and enforcing
/// file-count and per-file byte limits) and computes a deterministic full-content SHA-256.
pub fn read_and_fingerprint_skill_dir(dir: &Path) -> Result<VerifiedSkillBundle, AdmissionError> {
    let root_meta = fs::symlink_metadata(dir)?;
    if !root_meta.file_type().is_dir() {
        return Err(AdmissionError::UnsafeFile(
            "skill root is not a real directory".into(),
        ));
    }
    let mut files = BTreeMap::new();
    collect_skill_files(dir, "", &mut files)?;
    if files.is_empty() {
        return Err(AdmissionError::InvalidInput(
            "skill directory contains no files".into(),
        ));
    }
    let mut hasher = Sha256::new();
    hasher.update(BUNDLE_HASH_DOMAIN);
    for (rel_path, bytes) in &files {
        hasher.update((rel_path.len() as u64).to_le_bytes());
        hasher.update(rel_path.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    let content_sha256 = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(VerifiedSkillBundle {
        content_sha256,
        files,
    })
}

fn collect_skill_files(
    dir: &Path,
    prefix: &str,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), AdmissionError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name
            .to_str()
            .ok_or_else(|| AdmissionError::UnsafeFile("non-UTF-8 filename in skill dir".into()))?;
        if name_str == ".git" {
            return Err(AdmissionError::UnsafeFile(
                "skill dir must not contain .git".into(),
            ));
        }
        let path = entry.path();
        let lmeta = fs::symlink_metadata(&path)?;
        let ft = lmeta.file_type();
        if ft.is_symlink() {
            return Err(AdmissionError::UnsafeFile(format!(
                "symlink rejected: {name_str}"
            )));
        }
        let rel = if prefix.is_empty() {
            name_str.to_owned()
        } else {
            format!("{prefix}/{name_str}")
        };
        if ft.is_dir() {
            collect_skill_files(&path, &rel, out)?;
        } else if ft.is_file() {
            if out.len() >= MAX_SKILL_FILE_COUNT {
                return Err(AdmissionError::BudgetExceeded(
                    "too many files in skill dir".into(),
                ));
            }
            let bytes = read_regular_file_checked(&path, &lmeta)?;
            out.insert(rel, bytes);
        } else {
            return Err(AdmissionError::UnsafeFile(format!(
                "non-regular file rejected: {name_str}"
            )));
        }
    }
    Ok(())
}

fn read_regular_file_checked(path: &Path, lmeta: &fs::Metadata) -> Result<Vec<u8>, AdmissionError> {
    let file = File::open(path)?;
    let fmeta = file.metadata()?;
    if !same_regular_file(lmeta, &fmeta) {
        return Err(AdmissionError::UnsafeFile(
            "file changed during verification".into(),
        ));
    }
    let mut buf = Vec::new();
    let cap = (MAX_SINGLE_SKILL_FILE_BYTES as u64).saturating_add(1);
    file.take(cap).read_to_end(&mut buf)?;
    if buf.len() > MAX_SINGLE_SKILL_FILE_BYTES {
        return Err(AdmissionError::BudgetExceeded(
            "skill file exceeds byte limit".into(),
        ));
    }
    Ok(buf)
}

#[cfg(unix)]
fn same_regular_file(lmeta: &fs::Metadata, fmeta: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    fmeta.file_type().is_file() && lmeta.dev() == fmeta.dev() && lmeta.ino() == fmeta.ino()
}

#[cfg(windows)]
fn same_regular_file(_lmeta: &fs::Metadata, fmeta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    fmeta.file_type().is_file() && (fmeta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) == 0
}

/// Evaluates skill admission fail-closed. Revocations ALWAYS override pins and caches.
pub fn evaluate_admission(
    policy: Option<&SkillAdmissionPolicy>,
    skill_id: &str,
    provenance: Option<&SkillSourceProvenance>,
    bundle: &VerifiedSkillBundle,
) -> Result<AdmissionDecision, AdmissionError> {
    let skill_id = canonicalize_skill_id(skill_id)?;
    let content_sha = canonicalize_sha256(&bundle.content_sha256)?;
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

    for rev in &policy.revocations {
        let matched = rev.skill_id.as_deref() == Some(skill_id.as_str())
            || rev.content_sha256.as_deref() == Some(content_sha.as_str())
            || (repo_url.is_some() && rev.repo_url == repo_url)
            || (commit_sha.is_some() && rev.commit_sha == commit_sha);
        if matched {
            return Err(AdmissionError::Revoked {
                reason: rev.reason.clone(),
            });
        }
    }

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

/// Policy-fingerprint-keyed admission cache that automatically invalidates on any policy or content change.
#[derive(Debug, Default)]
pub struct AdmissionCache {
    policy_sha256: Option<String>,
    entries: HashMap<(String, String), AdmissionDecision>,
}

impl AdmissionCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Evaluates admission, reusing cached results ONLY when both `policy_sha256` and `content_sha256` match.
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
        let key = (canon_id, bundle.content_sha256.clone());
        if let Some(&decision) = self.entries.get(&key) {
            return Ok(decision);
        }
        let decision = evaluate_admission(policy, skill_id, provenance, bundle)?;
        self.entries.insert(key, decision);
        Ok(decision)
    }
}
