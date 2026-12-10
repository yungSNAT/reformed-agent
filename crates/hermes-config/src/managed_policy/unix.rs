//! Unix (Linux/macOS) handle-bound `openat` managed policy trust verification.

use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

use super::schema::ManagedPolicyError;

/// Parses the canonical text output of macOS `acl_to_text(acl, &len)` fail-closed:
/// skips the optional `#!acl` header and empty lines, tolerates explicit `:deny:`
/// entries, and rejects any `:allow:` or unrecognised entry.
#[cfg(any(target_os = "macos", test))]
pub(super) fn check_macos_acl_text(text: &str, label: &str) -> Result<(), ManagedPolicyError> {
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("#!acl") {
            continue;
        }
        let mut fields = line.split(':');
        // Darwin `acl_to_text` format: `type:uuid:name:id:allow|deny:perms`
        let action = fields.nth(4);
        match action {
            Some("deny") => {}
            Some("allow") => {
                return Err(ManagedPolicyError::UntrustedLocation(format!(
                    "{label} has an extended allow ACL entry"
                )));
            }
            _ => {
                return Err(ManagedPolicyError::UntrustedLocation(format!(
                    "{label} has an unrecognised macOS extended ACL entry"
                )));
            }
        }
    }
    Ok(())
}

/// Traverses every ancestor directory of `path` using descriptor-relative
/// `openat(O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` calls, verifying
/// each opened directory descriptor via `fstat` (root-owned, `mode & 0o022 == 0`,
/// and no macOS extended allow ACLs) before stepping to the next component.
/// Opens the final file relative to its verified parent descriptor and reads
/// bounded to `max_bytes`.
pub(super) fn verify_and_read_unix(
    path: &Path,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, ManagedPolicyError> {
    if !path.is_absolute() {
        return Err(ManagedPolicyError::UntrustedLocation(
            "managed policy path must be absolute".into(),
        ));
    }
    let mut segments: Vec<&OsStr> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => {}
            Component::Normal(seg) => segments.push(seg),
            _ => {
                return Err(ManagedPolicyError::UntrustedLocation(
                    "managed policy path contains traversal components".into(),
                ));
            }
        }
    }
    let Some((leaf, parents)) = segments.split_last() else {
        return Err(ManagedPolicyError::UntrustedLocation(
            "managed policy path has no filename".into(),
        ));
    };

    let mut dir_fd = open_root_dir()?;
    verify_dir_fd(&dir_fd, "/")?;

    for seg in parents {
        let label = seg.to_string_lossy();
        let Some(next_fd) = open_child_dir(&dir_fd, seg, &label)? else {
            return Ok(None);
        };
        verify_dir_fd(&next_fd, &label)?;
        dir_fd = next_fd;
    }

    let Some(file) = open_leaf_file(&dir_fd, leaf)? else {
        return Ok(None);
    };
    verify_opened_handle_and_read(file, max_bytes).map(Some)
}

fn cstring_segment(seg: &OsStr) -> Result<CString, ManagedPolicyError> {
    CString::new(seg.as_bytes())
        .map_err(|_| ManagedPolicyError::Unreadable("path segment contains NUL byte".into()))
}

fn open_root_dir() -> Result<OwnedFd, ManagedPolicyError> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    // SAFETY: literal NUL-terminated path passed to POSIX `open`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe { libc::open(c"/".as_ptr(), flags) };
    if fd < 0 {
        return Err(ManagedPolicyError::Unreadable(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    // SAFETY: `fd >= 0` is a freshly opened owned file descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn open_child_dir(
    parent: &OwnedFd,
    seg: &OsStr,
    label: &str,
) -> Result<Option<OwnedFd>, ManagedPolicyError> {
    let c_seg = cstring_segment(seg)?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `parent` is a valid open directory fd and `c_seg` is a NUL-terminated path segment.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe { libc::openat(parent.as_raw_fd(), c_seg.as_ptr(), flags) };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENOENT) => Ok(None),
            Some(libc::ELOOP | libc::ENOTDIR) => Err(ManagedPolicyError::UnsafeFileType(format!(
                "ancestor {label} is not a trusted directory"
            ))),
            _ => Err(ManagedPolicyError::Unreadable(err.to_string())),
        };
    }
    // SAFETY: `fd >= 0` is a freshly opened owned file descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    Ok(Some(unsafe { OwnedFd::from_raw_fd(fd) }))
}

fn open_leaf_file(parent: &OwnedFd, leaf: &OsStr) -> Result<Option<File>, ManagedPolicyError> {
    let c_leaf = cstring_segment(leaf)?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: `parent` is a valid open directory fd and `c_leaf` is a NUL-terminated filename.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe { libc::openat(parent.as_raw_fd(), c_leaf.as_ptr(), flags) };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENOENT) => Ok(None),
            Some(libc::ELOOP) => Err(ManagedPolicyError::UnsafeFileType(
                "managed policy file must not be a symlink".into(),
            )),
            _ => Err(ManagedPolicyError::Unreadable(err.to_string())),
        };
    }
    // SAFETY: `fd >= 0` is a freshly opened owned file descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}

fn verify_dir_fd(fd: &OwnedFd, label: &str) -> Result<(), ManagedPolicyError> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fd` is an open descriptor and `stat` is valid writable storage.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = unsafe { libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) };
    if rc != 0 {
        return Err(ManagedPolicyError::Unreadable(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    // SAFETY: `fstat` succeeded and initialized `stat`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let st = unsafe { stat.assume_init() };
    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(ManagedPolicyError::UnsafeFileType(format!(
            "ancestor {label} is not a trusted directory"
        )));
    }
    #[allow(clippy::unnecessary_cast)]
    check_unix_owner_and_mode(st.st_uid, st.st_mode as u32, label)?;
    check_platform_acl_fd(fd.as_raw_fd(), label)
}

fn check_unix_owner_and_mode(uid: u32, mode: u32, label: &str) -> Result<(), ManagedPolicyError> {
    if uid != 0 || (mode & 0o022 != 0) {
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "{label} must be root-owned and not group/world writable (uid={uid}, mode={:o})",
            mode & 0o777
        )));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn check_platform_acl_fd(fd: libc::c_int, label: &str) -> Result<(), ManagedPolicyError> {
    const ACL_TYPE_EXTENDED: libc::c_int = 0x0000_0100;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_int) -> *mut libc::c_void;
        fn acl_to_text(acl: *mut libc::c_void, len_p: *mut libc::ssize_t) -> *mut libc::c_char;
        fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
    }

    // SAFETY: reset thread-local errno before calling `acl_get_fd_np` on open `fd`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let acl = unsafe {
        *libc::__error() = 0;
        acl_get_fd_np(fd, ACL_TYPE_EXTENDED)
    };
    if acl.is_null() {
        let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if code == 0 || code == libc::ENOENT {
            return Ok(());
        }
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "failed to inspect macOS extended ACL on {label} (errno={code})"
        )));
    }

    let mut text_len: libc::ssize_t = 0;
    // SAFETY: `acl` is a valid non-null ACL returned by `acl_get_fd_np`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let text_ptr = unsafe { acl_to_text(acl, &mut text_len) };
    // SAFETY: `acl` was allocated by `acl_get_fd_np`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { acl_free(acl) };
    if text_ptr.is_null() || text_len < 0 {
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "unable to serialize macOS extended ACL on {label}"
        )));
    }
    // SAFETY: `acl_to_text` returned a valid buffer of `text_len` bytes; freed immediately below.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let bytes = unsafe { std::slice::from_raw_parts(text_ptr.cast::<u8>(), text_len as usize) };
    let text = std::str::from_utf8(bytes).map(str::to_owned);
    // SAFETY: `text_ptr` was allocated by `acl_to_text`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { acl_free(text_ptr.cast()) };
    let text = text.map_err(|_| {
        ManagedPolicyError::UntrustedLocation(format!(
            "macOS extended ACL text on {label} is not valid UTF-8"
        ))
    })?;
    check_macos_acl_text(&text, label)
}

#[cfg(not(target_os = "macos"))]
fn check_platform_acl_fd(_fd: libc::c_int, _label: &str) -> Result<(), ManagedPolicyError> {
    Ok(())
}

fn verify_opened_handle_and_read(
    file: File,
    max_bytes: u64,
) -> Result<Vec<u8>, ManagedPolicyError> {
    let meta = file
        .metadata()
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    if !meta.file_type().is_file() {
        return Err(ManagedPolicyError::UnsafeFileType(
            "managed policy must be a regular file".into(),
        ));
    }
    check_unix_owner_and_mode(meta.uid(), meta.mode(), "managed policy")?;
    check_platform_acl_fd(file.as_raw_fd(), "managed policy")?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| ManagedPolicyError::Unreadable(e.to_string()))?;
    if buf.len() as u64 > max_bytes {
        return Err(ManagedPolicyError::TooLarge {
            bytes: buf.len() as u64,
            limit: max_bytes,
        });
    }
    Ok(buf)
}
