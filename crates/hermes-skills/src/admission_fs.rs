//! Handle-relative TOCTOU-safe skill directory reading, resource budgets and deterministic fingerprinting.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::AdmissionError;
use crate::guard::{MAX_SINGLE_SKILL_FILE_BYTES, MAX_SKILL_FILE_COUNT};

const BUNDLE_HASH_DOMAIN: &[u8] = b"hermes-skill-v1\0";
/// Maximum nested directory depth permitted in a skill bundle.
pub const MAX_SKILL_DIR_DEPTH: usize = 16;
/// Maximum number of subdirectories permitted in a skill bundle.
pub const MAX_SKILL_DIR_COUNT: usize = 64;
/// Maximum total filesystem entries (files + directories) visited per bundle.
pub const MAX_SKILL_TOTAL_ENTRIES: usize = 256;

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

#[derive(Default)]
struct WalkBudget {
    dirs: usize,
    entries: usize,
}

impl WalkBudget {
    fn record_entry(&mut self) -> Result<(), AdmissionError> {
        self.entries += 1;
        if self.entries > MAX_SKILL_TOTAL_ENTRIES {
            return Err(AdmissionError::BudgetExceeded(
                "skill bundle exceeds total entry limit".into(),
            ));
        }
        Ok(())
    }

    fn record_dir(&mut self, depth: usize) -> Result<(), AdmissionError> {
        if depth > MAX_SKILL_DIR_DEPTH {
            return Err(AdmissionError::BudgetExceeded(
                "skill bundle exceeds maximum directory depth".into(),
            ));
        }
        self.dirs += 1;
        if self.dirs > MAX_SKILL_DIR_COUNT {
            return Err(AdmissionError::BudgetExceeded(
                "skill bundle exceeds maximum directory count".into(),
            ));
        }
        Ok(())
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

/// Reads all regular files in `dir` via handle-relative traversal (Unix `openat`/`fdopendir`)
/// or reparse-point-free canonical containment (Windows) and computes a deterministic SHA-256.
pub fn read_and_fingerprint_skill_dir(dir: &Path) -> Result<VerifiedSkillBundle, AdmissionError> {
    let mut files = BTreeMap::new();
    let mut budget = WalkBudget::default();
    walk_root(dir, &mut budget, &mut files)?;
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

fn read_bounded(file: std::fs::File) -> Result<Vec<u8>, AdmissionError> {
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
fn walk_root(
    dir: &Path,
    budget: &mut WalkBudget,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), AdmissionError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| AdmissionError::UnsafeFile("NUL byte in skill root path".into()))?;
    // SAFETY: c_path is NUL-terminated; O_NOFOLLOW | O_DIRECTORY rejects symlinks and non-dirs.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
            Err(AdmissionError::UnsafeFile(
                "skill root is not a real directory".into(),
            ))
        } else {
            Err(AdmissionError::Io(err.to_string()))
        };
    }
    walk_dir_fd(fd, "", 0, budget, out)
}

#[cfg(unix)]
fn walk_dir_fd(
    fd: libc::c_int,
    prefix: &str,
    depth: usize,
    budget: &mut WalkBudget,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), AdmissionError> {
    use std::ffi::{CStr, CString};
    use std::os::unix::io::FromRawFd;

    // SAFETY: fd is a valid open directory descriptor; fdopendir takes ownership of fd on success.
    let dirp = unsafe { libc::fdopendir(fd) };
    if dirp.is_null() {
        let err = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(AdmissionError::Io(err.to_string()));
    }
    struct DirGuard(*mut libc::DIR);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            unsafe { libc::closedir(self.0) };
        }
    }
    let _guard = DirGuard(dirp);
    let dir_fd = unsafe { libc::dirfd(dirp) };

    let mut names = Vec::new();
    loop {
        let entry = unsafe { libc::readdir(dirp) };
        if entry.is_null() {
            break;
        }
        let cname = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        let Ok(name) = cname.to_str() else {
            return Err(AdmissionError::UnsafeFile(
                "non-UTF-8 entry in skill dir".into(),
            ));
        };
        if name == "." || name == ".." {
            continue;
        }
        if name == ".git" {
            return Err(AdmissionError::UnsafeFile(
                "skill dir must not contain .git".into(),
            ));
        }
        names.push(name.to_owned());
    }
    names.sort();

    for name in names {
        budget.record_entry()?;
        let c_name = CString::new(name.as_bytes())
            .map_err(|_| AdmissionError::UnsafeFile("invalid entry name".into()))?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(dir_fd, c_name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) }
            != 0
        {
            return Err(AdmissionError::Io(
                std::io::Error::last_os_error().to_string(),
            ));
        }
        let mode = st.st_mode & libc::S_IFMT;
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        if mode == libc::S_IFDIR {
            budget.record_dir(depth + 1)?;
            let child_fd = unsafe {
                libc::openat(
                    dir_fd,
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if child_fd < 0 {
                return Err(AdmissionError::UnsafeFile(format!(
                    "unsafe subdir '{name}'"
                )));
            }
            walk_dir_fd(child_fd, &rel, depth + 1, budget, out)?;
        } else if mode == libc::S_IFREG {
            if out.len() >= MAX_SKILL_FILE_COUNT {
                return Err(AdmissionError::BudgetExceeded(
                    "too many files in skill dir".into(),
                ));
            }
            let file_fd = unsafe {
                libc::openat(
                    dir_fd,
                    c_name.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if file_fd < 0 {
                return Err(AdmissionError::UnsafeFile(format!("unsafe file '{name}'")));
            }
            let file = unsafe { std::fs::File::from_raw_fd(file_fd) };
            if !file.metadata()?.file_type().is_file() {
                return Err(AdmissionError::UnsafeFile(format!(
                    "non-regular file '{name}'"
                )));
            }
            out.insert(rel, read_bounded(file)?);
        } else {
            return Err(AdmissionError::UnsafeFile(format!(
                "non-regular entry rejected: {name}"
            )));
        }
    }
    Ok(())
}

#[cfg(windows)]
fn walk_root(
    dir: &Path,
    budget: &mut WalkBudget,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), AdmissionError> {
    verify_windows_real_dir(dir)?;
    let canon_root = std::fs::canonicalize(dir)?;
    walk_windows_dir(dir, &canon_root, "", 0, budget, out)
}

#[cfg(windows)]
fn verify_windows_real_dir(path: &Path) -> Result<(), AdmissionError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    let file = std::fs::OpenOptions::new()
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

#[cfg(windows)]
fn walk_windows_dir(
    dir: &Path,
    canon_root: &Path,
    prefix: &str,
    depth: usize,
    budget: &mut WalkBudget,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), AdmissionError> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        budget.record_entry()?;
        let name = entry.file_name();
        let name_str = name
            .to_str()
            .ok_or_else(|| AdmissionError::UnsafeFile("non-UTF-8 entry in skill dir".into()))?;
        if name_str == ".git" {
            return Err(AdmissionError::UnsafeFile(
                "skill dir must not contain .git".into(),
            ));
        }
        let path = entry.path();
        let lmeta = std::fs::symlink_metadata(&path)?;
        if lmeta.file_type().is_symlink()
            || (lmeta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        {
            return Err(AdmissionError::UnsafeFile(format!(
                "symlink rejected: {name_str}"
            )));
        }
        let rel = if prefix.is_empty() {
            name_str.to_owned()
        } else {
            format!("{prefix}/{name_str}")
        };
        if lmeta.file_type().is_dir() {
            budget.record_dir(depth + 1)?;
            verify_windows_real_dir(&path)?;
            if !std::fs::canonicalize(&path)?.starts_with(canon_root) {
                return Err(AdmissionError::UnsafeFile(
                    "directory escaped skill root".into(),
                ));
            }
            walk_windows_dir(&path, canon_root, &rel, depth + 1, budget, out)?;
        } else if lmeta.file_type().is_file() {
            if out.len() >= MAX_SKILL_FILE_COUNT {
                return Err(AdmissionError::BudgetExceeded(
                    "too many files in skill dir".into(),
                ));
            }
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
                .open(&path)?;
            let meta = file.metadata()?;
            if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                || !meta.file_type().is_file()
            {
                return Err(AdmissionError::UnsafeFile(format!(
                    "not a regular file: {name_str}"
                )));
            }
            out.insert(rel, read_bounded(file)?);
        } else {
            return Err(AdmissionError::UnsafeFile(format!(
                "non-regular entry rejected: {name_str}"
            )));
        }
    }
    Ok(())
}
