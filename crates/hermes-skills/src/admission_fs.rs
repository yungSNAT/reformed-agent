//! TOCTOU-safe skill directory reading and deterministic full-content fingerprinting.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::AdmissionError;
use crate::guard::{MAX_SINGLE_SKILL_FILE_BYTES, MAX_SKILL_FILE_COUNT};

const BUNDLE_HASH_DOMAIN: &[u8] = b"hermes-skill-v1\0";

/// Verified skill content bundle with immutable fields so verified bytes always equal loaded bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedSkillBundle {
    content_sha256: String,
    files: BTreeMap<String, Vec<u8>>,
}

impl VerifiedSkillBundle {
    #[must_use]
    pub fn content_sha256(&self) -> &str {
        &self.content_sha256
    }

    #[must_use]
    pub fn files(&self) -> &BTreeMap<String, Vec<u8>> {
        &self.files
    }

    #[must_use]
    pub fn file_bytes(&self, rel_path: &str) -> Option<&[u8]> {
        self.files.get(rel_path).map(Vec::as_slice)
    }

    #[cfg(test)]
    pub(crate) fn from_files_for_test(files: BTreeMap<String, Vec<u8>>) -> Self {
        let content_sha256 = compute_bundle_digest(&files);
        Self {
            content_sha256,
            files,
        }
    }
}

fn compute_bundle_digest(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut hasher = Sha256::new();
    hasher.update(BUNDLE_HASH_DOMAIN);
    for (rel_path, bytes) in files {
        hasher.update((rel_path.len() as u64).to_le_bytes());
        hasher.update(rel_path.as_bytes());
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Reads all regular files in `dir` safely (rejecting symlinks/reparse points and enforcing
/// file-count and per-file byte limits) and computes a deterministic full-content SHA-256.
pub fn read_and_fingerprint_skill_dir(dir: &Path) -> Result<VerifiedSkillBundle, AdmissionError> {
    verify_real_directory(dir)?;
    let mut files = BTreeMap::new();
    collect_skill_files(dir, "", &mut files)?;
    if files.is_empty() {
        return Err(AdmissionError::InvalidInput(
            "skill directory contains no files".into(),
        ));
    }
    let content_sha256 = compute_bundle_digest(&files);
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
            verify_real_directory(&path)?;
            collect_skill_files(&path, &rel, out)?;
        } else if ft.is_file() {
            if out.len() >= MAX_SKILL_FILE_COUNT {
                return Err(AdmissionError::BudgetExceeded(
                    "too many files in skill dir".into(),
                ));
            }
            let bytes = read_regular_file_nofollow(&path)?;
            out.insert(rel, bytes);
        } else {
            return Err(AdmissionError::UnsafeFile(format!(
                "non-regular file rejected: {name_str}"
            )));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn verify_real_directory(path: &Path) -> Result<(), AdmissionError> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_NONBLOCK)
        .open(path)
        .map_err(|err| {
            if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
                AdmissionError::UnsafeFile("skill path is not a real directory".into())
            } else {
                AdmissionError::Io(err.to_string())
            }
        })?;
    if !file.metadata()?.file_type().is_dir() {
        return Err(AdmissionError::UnsafeFile(
            "skill path is not a real directory".into(),
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn verify_real_directory(path: &Path) -> Result<(), AdmissionError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = file.metadata()?;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.file_type().is_dir() {
        return Err(AdmissionError::UnsafeFile(
            "skill path is not a real directory".into(),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn read_regular_file_nofollow(path: &Path) -> Result<Vec<u8>, AdmissionError> {
    use std::os::unix::fs::OpenOptionsExt;

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|err| {
            if err.raw_os_error() == Some(libc::ELOOP) {
                AdmissionError::UnsafeFile("symlink rejected on open".into())
            } else {
                AdmissionError::Io(err.to_string())
            }
        })?;
    if !file.metadata()?.file_type().is_file() {
        return Err(AdmissionError::UnsafeFile("not a regular file".into()));
    }
    read_bounded(file)
}

#[cfg(windows)]
fn read_regular_file_nofollow(path: &Path) -> Result<Vec<u8>, AdmissionError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)?;
    let meta = file.metadata()?;
    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.file_type().is_file() {
        return Err(AdmissionError::UnsafeFile("not a regular file".into()));
    }
    read_bounded(file)
}

fn read_bounded(file: fs::File) -> Result<Vec<u8>, AdmissionError> {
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
