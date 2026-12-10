//! Crash-durable, symlink-safe, directory-relative filesystem primitives and
//! OS-kernel per-skill mutation locks for skill proposals.
//!
//! Durability semantics:
//! - On Unix, temporary files are synced (`sync_all`) before atomic rename/hard-link,
//!   and containing directories plus every newly created ancestor directory level are
//!   synced (`File::open(parent)?.sync_all()`).
//! - On Windows, temporary files are synced (`sync_all`) before atomic replacement
//!   or hard-link publication; directory handle sync is a kernel no-op.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::guard::MAX_SINGLE_SKILL_FILE_BYTES;

use super::ProposalError;

static TEMP_NONCE: AtomicU64 = AtomicU64::new(1);

/// Upper bound on persisted proposal JSON records (proposed content + diff + metadata).
pub(crate) const MAX_PROPOSAL_RECORD_BYTES: usize = MAX_SINGLE_SKILL_FILE_BYTES * 4 + 65_536;

const LOCKS_SUBDIR: &str = ".skill-locks";

/// OS-kernel-backed exclusive per-skill mutation lock rooted under `<skills_root>/.skill-locks/`.
///
/// Automatically released by the OS kernel on process crash (`SIGKILL` / termination),
/// eliminating orphaned lock files whilst enforcing mutual exclusion across all stores
/// and mutation paths targeting the same canonical `skills_root`.
pub(crate) struct SkillMutationLock {
    _file: File,
}

/// Acquires the globally exclusive OS-kernel mutation lock for `skill_id` under `skills_root`.
pub(crate) fn acquire_skill_mutation_lock(
    skills_root: &Path,
    skill_id: &str,
) -> Result<SkillMutationLock, ProposalError> {
    let canon_root = verify_dir_no_symlink(skills_root)?;
    let locks_dir = canon_root.join(LOCKS_SUBDIR);
    ensure_dir_durable(Some(&locks_dir))?;
    reject_symlink_component(&locks_dir)?;
    let lock_path = locks_dir.join(format!("{skill_id}.lock"));
    reject_symlink_component(&lock_path)?;

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    apply_nofollow_flag(&mut opts);
    let file = opts.open(&lock_path).map_err(|err| {
        if is_symlink_open_error(&err) {
            ProposalError::UnsafeFile(format!("lock path is a symlink: {}", lock_path.display()))
        } else {
            ProposalError::Io(err.to_string())
        }
    })?;
    if !file.metadata()?.file_type().is_file() {
        return Err(ProposalError::UnsafeFile(format!(
            "lock path is not a regular file: {}",
            lock_path.display()
        )));
    }
    file.try_lock().map_err(|err| match err {
        std::fs::TryLockError::WouldBlock => ProposalError::LockBusy(lock_path),
        std::fs::TryLockError::Error(io) => ProposalError::Io(io.to_string()),
    })?;
    Ok(SkillMutationLock { _file: file })
}

pub(super) fn verify_dir_no_symlink(dir: &Path) -> Result<PathBuf, ProposalError> {
    let meta = fs::symlink_metadata(dir).map_err(|e| ProposalError::Io(e.to_string()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(ProposalError::UnsafeFile(format!(
            "root directory is a symlink or non-directory: {}",
            dir.display()
        )));
    }
    fs::canonicalize(dir).map_err(|e| ProposalError::Io(e.to_string()))
}

fn reject_symlink_component(path: &Path) -> Result<(), ProposalError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ProposalError::UnsafeFile(format!(
            "symlink rejected at {}",
            path.display()
        ))),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ProposalError::Io(err.to_string())),
    }
}

pub(super) fn read_optional_bounded_utf8(
    root: &Path,
    rel_components: &[&str],
    max_bytes: usize,
) -> Result<Option<String>, ProposalError> {
    let Some(file) = open_regular_nofollow_contained(root, rel_components)? else {
        return Ok(None);
    };
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1) as u64)
        .read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(ProposalError::BudgetExceeded(format!(
            "file exceeds maximum byte limit of {max_bytes}"
        )));
    }
    let text = String::from_utf8(buf)
        .map_err(|_| ProposalError::UnsafeFile("file is not valid UTF-8".into()))?;
    Ok(Some(text))
}

#[cfg(unix)]
fn open_regular_nofollow_contained(
    root: &Path,
    rel_components: &[&str],
) -> Result<Option<File>, ProposalError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;

    let canon_root = verify_dir_no_symlink(root)?;
    if rel_components.is_empty() {
        return Err(ProposalError::UnsafeFile("empty relative path".into()));
    }
    let root_c = CString::new(canon_root.as_os_str().as_bytes())
        .map_err(|_| ProposalError::UnsafeFile("invalid root path".into()))?;
    // SAFETY: valid NUL-terminated path passed to POSIX open(2) with O_DIRECTORY | O_NOFOLLOW.
    let mut dir_fd = unsafe {
        libc::open(
            root_c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dir_fd < 0 {
        return Err(ProposalError::Io(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    let mut dir_guard = unsafe { File::from_raw_fd(dir_fd) };

    for comp in &rel_components[..rel_components.len() - 1] {
        let comp_c = CString::new(*comp)
            .map_err(|_| ProposalError::UnsafeFile("invalid path component".into()))?;
        // SAFETY: dir_fd is an open directory fd; comp_c is NUL-terminated.
        let next_fd = unsafe {
            libc::openat(
                dir_fd,
                comp_c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if next_fd < 0 {
            let err = std::io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENOENT) => Ok(None),
                Some(libc::ELOOP) | Some(libc::ENOTDIR) => Err(ProposalError::UnsafeFile(format!(
                    "symlink or non-directory component '{comp}'"
                ))),
                _ => Err(ProposalError::Io(err.to_string())),
            };
        }
        dir_fd = next_fd;
        dir_guard = unsafe { File::from_raw_fd(next_fd) };
    }

    let leaf = rel_components[rel_components.len() - 1];
    let leaf_c = CString::new(leaf)
        .map_err(|_| ProposalError::UnsafeFile("invalid file component".into()))?;
    // SAFETY: dir_fd is an open directory fd; leaf_c is NUL-terminated.
    let file_fd = unsafe {
        libc::openat(
            dir_fd,
            leaf_c.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    drop(dir_guard);
    if file_fd < 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENOENT) => Ok(None),
            Some(libc::ELOOP) => Err(ProposalError::UnsafeFile(format!(
                "symlink rejected at '{leaf}'"
            ))),
            _ => Err(ProposalError::Io(err.to_string())),
        };
    }
    // SAFETY: file_fd is a freshly opened valid file descriptor.
    let file = unsafe { File::from_raw_fd(file_fd) };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(ProposalError::UnsafeFile(format!(
            "'{leaf}' is not a regular file"
        )));
    }
    Ok(Some(file))
}

#[cfg(windows)]
fn open_regular_nofollow_contained(
    root: &Path,
    rel_components: &[&str],
) -> Result<Option<File>, ProposalError> {
    let canon_root = verify_dir_no_symlink(root)?;
    if rel_components.is_empty() {
        return Err(ProposalError::UnsafeFile("empty relative path".into()));
    }
    let mut cur = canon_root.clone();
    for comp in &rel_components[..rel_components.len() - 1] {
        cur.push(comp);
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(ProposalError::UnsafeFile(format!(
                        "symlink or non-directory at {}",
                        cur.display()
                    )));
                }
                let canon_cur = fs::canonicalize(&cur)?;
                if !canon_cur.starts_with(&canon_root) {
                    return Err(ProposalError::UnsafeFile(format!(
                        "path escapes root: {}",
                        cur.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(ProposalError::Io(err.to_string())),
        }
    }
    cur.push(rel_components[rel_components.len() - 1]);
    reject_symlink_component(&cur)?;

    let mut opts = OpenOptions::new();
    opts.read(true);
    apply_nofollow_flag(&mut opts);
    let file = match opts.open(&cur) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(ProposalError::Io(err.to_string())),
    };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(ProposalError::UnsafeFile(format!(
            "{} is not a regular file",
            cur.display()
        )));
    }
    Ok(Some(file))
}

/// Atomically publishes a brand-new file without ever overwriting an existing destination.
pub(super) fn write_atomic_no_replace(
    root: &Path,
    file_name: &str,
    proposal_id: &str,
    bytes: &[u8],
) -> Result<(), ProposalError> {
    let canon_root = verify_dir_no_symlink(root)?;
    let dest = canon_root.join(file_name);
    reject_symlink_component(&dest)?;

    let nonce = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp = canon_root.join(format!(".prop-{}-{nonce}.tmp", std::process::id()));
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    if let Err(err) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(ProposalError::Io(err.to_string()));
    }
    drop(f);

    let link_res = fs::hard_link(&tmp, &dest);
    let _ = fs::remove_file(&tmp);
    match link_res {
        Ok(()) => {
            sync_parent_dir(&dest)?;
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(ProposalError::AlreadyExists(proposal_id.to_owned()))
        }
        Err(err) => Err(ProposalError::Io(err.to_string())),
    }
}

/// Atomically replaces a regular file contained inside `root` (optionally in `rel_dir`).
pub(super) fn write_atomic_replace_contained(
    root: &Path,
    rel_dir: Option<&str>,
    file_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, ProposalError> {
    let canon_root = verify_dir_no_symlink(root)?;
    let target_dir = match rel_dir {
        Some(sub) => {
            let sub_path = canon_root.join(sub);
            reject_symlink_component(&sub_path)?;
            ensure_dir_durable(Some(&sub_path))?;
            let canon_sub = verify_dir_no_symlink(&sub_path)?;
            if !canon_sub.starts_with(&canon_root) {
                return Err(ProposalError::UnsafeFile(format!(
                    "target directory escapes root: {}",
                    sub_path.display()
                )));
            }
            canon_sub
        }
        None => canon_root.clone(),
    };
    let dest = target_dir.join(file_name);
    reject_symlink_component(&dest)?;

    let nonce = TEMP_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp = target_dir.join(format!(".prop-{}-{nonce}.tmp", std::process::id()));
    let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    if let Err(err) = f.write_all(bytes).and_then(|()| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(&tmp);
        return Err(ProposalError::Io(err.to_string()));
    }
    drop(f);

    reject_symlink_component(&dest)?;
    fs::rename(&tmp, &dest)?;
    sync_parent_dir(&dest)?;
    Ok(dest)
}

pub(super) fn ensure_dir_durable(dir: Option<&Path>) -> Result<(), std::io::Error> {
    let Some(dir) = dir else {
        return Ok(());
    };
    if dir.as_os_str().is_empty() || dir.exists() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut cursor = Some(dir);
    while let Some(path) = cursor {
        if path.as_os_str().is_empty() || path.exists() {
            break;
        }
        missing.push(path.to_path_buf());
        cursor = path.parent();
    }
    missing.reverse();
    for level in missing {
        match fs::create_dir(&level) {
            Ok(()) => sync_parent_dir(&level)?,
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[cfg(any(unix, test))]
pub(super) fn parent_dir_for_sync(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

#[cfg(unix)]
fn apply_nofollow_flag(opts: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;
    opts.custom_flags(libc::O_NOFOLLOW);
}

#[cfg(windows)]
fn apply_nofollow_flag(opts: &mut OpenOptions) {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
}

#[cfg(unix)]
fn is_symlink_open_error(err: &std::io::Error) -> bool {
    err.raw_os_error() == Some(libc::ELOOP)
}

#[cfg(windows)]
fn is_symlink_open_error(_err: &std::io::Error) -> bool {
    false
}

#[cfg(unix)]
fn sync_parent_dir(path: &Path) -> Result<(), std::io::Error> {
    File::open(parent_dir_for_sync(path))?.sync_all()
}

#[cfg(windows)]
fn sync_parent_dir(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}
