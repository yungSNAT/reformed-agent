//! Unix (Linux/macOS) handle-bound `openat` managed policy trust verification.

use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

use super::schema::ManagedPolicyError;

/// macOS `ACL_EXTENDED_ALLOW` tag constant (`<sys/acl.h>`).
#[cfg(any(target_os = "macos", test))]
pub(super) const MACOS_ACL_EXTENDED_ALLOW: u32 = 1;
/// macOS `ACL_EXTENDED_DENY` tag constant (`<sys/acl.h>`).
#[cfg(any(target_os = "macos", test))]
pub(super) const MACOS_ACL_EXTENDED_DENY: u32 = 2;

/// Classifies a Darwin `acl_get_entry` return code and `errno` on a validated `acl_t`:
/// `Ok(true)` means an entry is available, `Ok(false)` means Darwin's documented normal
/// exhaustion (`rc == -1` with `errno == 0` or `EINVAL`), and any other outcome fails closed.
#[cfg(any(target_os = "macos", test))]
pub(super) fn classify_macos_acl_step(
    rc: i32,
    errno: i32,
    label: &str,
) -> Result<bool, ManagedPolicyError> {
    if rc == 0 {
        return Ok(true);
    }
    if rc == -1 && (errno == 0 || errno == libc::EINVAL) {
        return Ok(false);
    }
    Err(ManagedPolicyError::UntrustedLocation(format!(
        "failed to iterate macOS extended ACL entries on {label} (rc={rc}, errno={errno})"
    )))
}

/// Classifies a macOS extended ACL entry tag fail-closed: only explicit deny
/// entries are tolerated; allow or unknown tags are rejected.
#[cfg(any(target_os = "macos", test))]
pub(super) fn check_macos_acl_tag(tag: u32, label: &str) -> Result<(), ManagedPolicyError> {
    if tag == MACOS_ACL_EXTENDED_DENY {
        return Ok(());
    }
    if tag == MACOS_ACL_EXTENDED_ALLOW {
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "{label} has an extended allow ACL entry"
        )));
    }
    Err(ManagedPolicyError::UntrustedLocation(format!(
        "{label} has an unsupported extended ACL tag ({tag})"
    )))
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
    const ACL_FIRST_ENTRY: libc::c_int = 0;
    const ACL_NEXT_ENTRY: libc::c_int = -1;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, acl_type: libc::c_int) -> *mut libc::c_void;
        fn acl_valid_fd_np(
            fd: libc::c_int,
            acl_type: libc::c_int,
            acl: *mut libc::c_void,
        ) -> libc::c_int;
        fn acl_get_entry(
            acl: *mut libc::c_void,
            entry_id: libc::c_int,
            entry_p: *mut *mut libc::c_void,
        ) -> libc::c_int;
        fn acl_get_tag_type(entry: *mut libc::c_void, tag_type_p: *mut u32) -> libc::c_int;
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

    // SAFETY: `acl` is a valid non-null ACL returned by `acl_get_fd_np`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let valid = unsafe { acl_valid_fd_np(fd, ACL_TYPE_EXTENDED, acl) };
    if valid != 0 {
        // SAFETY: `acl` was allocated by `acl_get_fd_np`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { acl_free(acl) };
        return Err(ManagedPolicyError::UntrustedLocation(format!(
            "macOS extended ACL on {label} failed structural validation"
        )));
    }

    let mut entry: *mut libc::c_void = std::ptr::null_mut();
    let mut next_id = ACL_FIRST_ENTRY;
    let mut verdict = Ok(());
    loop {
        // SAFETY: `acl` passed `acl_valid_fd_np` and `next_id` is `ACL_FIRST_ENTRY`/`ACL_NEXT_ENTRY`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe {
            *libc::__error() = 0;
            acl_get_entry(acl, next_id, &mut entry)
        };
        let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        match classify_macos_acl_step(rc, code, label) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => {
                verdict = Err(e);
                break;
            }
        }
        next_id = ACL_NEXT_ENTRY;
        let mut tag: u32 = 0;
        // SAFETY: `entry` was populated by `acl_get_entry` returning 0.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { acl_get_tag_type(entry, &mut tag) } != 0 {
            verdict = Err(ManagedPolicyError::UntrustedLocation(format!(
                "unable to inspect macOS extended ACL entry on {label}"
            )));
            break;
        }
        if let Err(e) = check_macos_acl_tag(tag, label) {
            verdict = Err(e);
            break;
        }
    }
    // SAFETY: `acl` was allocated by `acl_get_fd_np`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { acl_free(acl) };
    verdict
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
