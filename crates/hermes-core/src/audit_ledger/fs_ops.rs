//! Descriptor-anchored filesystem operations and bounded file-open helpers (C2C-3).
//!
//! On Unix, artifact reads and atomic writes traverse `export_root -> artifacts -> sha256 -> <digest>`
//! strictly via `openat`/`mkdirat`/`renameat` with `O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC` and fsync
//! newly created directory entries so neither symlink substitution nor power loss can break
//! containment or durability.

use std::fs::File;
use std::io;
use std::path::Path;

#[cfg(unix)]
use std::ffi::CString;
#[cfg(unix)]
use std::fs::OpenOptions;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;

/// Opens a regular file without blocking on FIFOs/devices (`O_NONBLOCK | O_CLOEXEC` on Unix)
/// and verifies via `fstat` that the opened descriptor refers to a regular file.
pub fn open_regular_file_nonblocking(path: &Path) -> Result<File, String> {
    #[cfg(unix)]
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| format!("open failed: {e}"))?;
    #[cfg(not(unix))]
    let file = File::open(path).map_err(|e| format!("open failed: {e}"))?;

    let meta = file.metadata().map_err(|e| format!("fstat failed: {e}"))?;
    if !meta.file_type().is_file() {
        return Err("input path is not a regular file".into());
    }
    Ok(file)
}

/// Fsyncs the parent directory of `path` on Unix to persist newly created directory entries.
pub(super) fn sync_parent_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(dir)?
            .sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(unix)]
fn c_name(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "interior NUL"))
}

#[cfg(unix)]
fn fsync_fd(fd: BorrowedFd<'_>) -> io::Result<()> {
    // SAFETY: `fd` is a valid borrowed directory descriptor for the duration of this call.
    if unsafe { libc::fsync(fd.as_raw_fd()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn open_root_dir(export_root: &Path) -> io::Result<OwnedFd> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(export_root)?;
    Ok(OwnedFd::from(dir))
}

#[cfg(unix)]
fn open_dir_at(parent: BorrowedFd<'_>, name: &str) -> io::Result<OwnedFd> {
    let cname = c_name(name)?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `parent` is a valid directory fd and `cname` is NUL-terminated.
    let raw = unsafe { libc::openat(parent.as_raw_fd(), cname.as_ptr(), flags) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a freshly opened valid file descriptor owned by this function.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

#[cfg(unix)]
fn ensure_dir_at(parent: BorrowedFd<'_>, name: &str) -> io::Result<OwnedFd> {
    let cname = c_name(name)?;
    // SAFETY: `parent` is a valid directory fd and `cname` is NUL-terminated.
    let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), cname.as_ptr(), 0o700) };
    if rc == 0 {
        fsync_fd(parent)?;
    } else {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            return Err(err);
        }
    }
    open_dir_at(parent, name)
}

#[cfg(unix)]
pub(super) fn map_artifact_io_err(e: io::Error, sha256: &str) -> (&'static str, String) {
    match e.raw_os_error() {
        Some(libc::ELOOP) => (
            "artifact_symlink_prohibited",
            format!("artifact path {sha256} must not traverse symlinks"),
        ),
        Some(libc::ENOENT) => (
            "artifact_missing",
            format!("artifact {sha256} unavailable: {e}"),
        ),
        Some(libc::ENOTDIR) => (
            "artifact_not_regular_file",
            format!("artifact path {sha256} has non-directory ancestor"),
        ),
        _ => ("artifact_read_error", format!("open artifact failed: {e}")),
    }
}

/// Opens `<export_root>/artifacts/sha256/<sha256>` without following any symlinks.
#[cfg(unix)]
pub(super) fn open_artifact_readonly(
    export_root: &Path,
    sha256: &str,
) -> Result<File, (&'static str, String)> {
    let root_fd = open_root_dir(export_root).map_err(|e| map_artifact_io_err(e, sha256))?;
    let art_fd =
        open_dir_at(root_fd.as_fd(), "artifacts").map_err(|e| map_artifact_io_err(e, sha256))?;
    let sha_fd =
        open_dir_at(art_fd.as_fd(), "sha256").map_err(|e| map_artifact_io_err(e, sha256))?;
    let cname = c_name(sha256).map_err(|e| map_artifact_io_err(e, sha256))?;
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // SAFETY: `sha_fd` is a valid directory fd and `cname` is NUL-terminated.
    let raw = unsafe { libc::openat(sha_fd.as_raw_fd(), cname.as_ptr(), flags) };
    if raw < 0 {
        return Err(map_artifact_io_err(io::Error::last_os_error(), sha256));
    }
    // SAFETY: `raw` is a freshly opened valid file descriptor.
    let file = unsafe { File::from_raw_fd(raw) };
    let meta = file
        .metadata()
        .map_err(|e| ("artifact_read_error", format!("artifact fstat failed: {e}")))?;
    if !meta.file_type().is_file() {
        return Err((
            "artifact_not_regular_file",
            format!("artifact {sha256} is not a regular file"),
        ));
    }
    Ok(file)
}

/// Atomically writes an artifact under `<export_root>/artifacts/sha256/<digest>` using
/// descriptor-relative `mkdirat`/`openat`/`renameat` and fsyncs every created directory entry.
#[cfg(unix)]
pub(super) fn write_artifact_anchored(
    export_root: &Path,
    digest: &str,
    bytes: &[u8],
) -> Result<(), String> {
    let root_fd =
        open_root_dir(export_root).map_err(|e| format!("open export root failed: {e}"))?;
    let art_fd = ensure_dir_at(root_fd.as_fd(), "artifacts")
        .map_err(|e| format!("prepare artifacts dir failed: {e}"))?;
    let sha_fd = ensure_dir_at(art_fd.as_fd(), "sha256")
        .map_err(|e| format!("prepare sha256 dir failed: {e}"))?;
    let tmp_name = format!(".tmp-{}-{}", digest, uuid::Uuid::new_v4());
    let c_tmp = c_name(&tmp_name).map_err(|e| format!("invalid temp name: {e}"))?;
    let c_dst = c_name(digest).map_err(|e| format!("invalid digest name: {e}"))?;
    let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `sha_fd` is a valid directory fd and `c_tmp` is NUL-terminated.
    let raw = unsafe {
        libc::openat(
            sha_fd.as_raw_fd(),
            c_tmp.as_ptr(),
            flags,
            0o600 as libc::c_uint,
        )
    };
    if raw < 0 {
        return Err(format!(
            "create temp artifact failed: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: `raw` is a freshly opened valid file descriptor.
    let mut file = unsafe { File::from_raw_fd(raw) };
    let res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // SAFETY: `sha_fd` is a valid directory fd; `c_tmp` and `c_dst` are NUL-terminated.
        if unsafe {
            libc::renameat(
                sha_fd.as_raw_fd(),
                c_tmp.as_ptr(),
                sha_fd.as_raw_fd(),
                c_dst.as_ptr(),
            )
        } == -1
        {
            return Err(io::Error::last_os_error());
        }
        fsync_fd(sha_fd.as_fd())
    })();
    if res.is_err() {
        // SAFETY: best-effort cleanup of temp file in `sha_fd`.
        unsafe {
            libc::unlinkat(sha_fd.as_raw_fd(), c_tmp.as_ptr(), 0);
        }
    }
    res.map_err(|e| format!("write artifact failed: {e}"))
}

#[cfg(not(unix))]
pub(super) fn open_artifact_readonly(
    export_root: &Path,
    sha256: &str,
) -> Result<File, (&'static str, String)> {
    let artifacts_dir = export_root.join("artifacts");
    let sha_dir = artifacts_dir.join("sha256");
    let art_path = sha_dir.join(sha256);
    for ancestor in [&artifacts_dir, &sha_dir, &art_path] {
        let meta = std::fs::symlink_metadata(ancestor).map_err(|e| {
            (
                "artifact_missing",
                format!("artifact {sha256} unavailable: {e}"),
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err((
                "artifact_symlink_prohibited",
                format!("artifact path {sha256} must not traverse symlinks"),
            ));
        }
    }
    let expected_meta = std::fs::symlink_metadata(&art_path).map_err(|e| {
        (
            "artifact_missing",
            format!("artifact {sha256} unavailable: {e}"),
        )
    })?;
    if !expected_meta.file_type().is_file() {
        return Err((
            "artifact_not_regular_file",
            format!("artifact {sha256} is not a regular file"),
        ));
    }
    File::open(&art_path).map_err(|e| ("artifact_read_error", format!("open artifact failed: {e}")))
}

#[cfg(not(unix))]
pub(super) fn write_artifact_anchored(
    export_root: &Path,
    digest: &str,
    bytes: &[u8],
) -> Result<(), String> {
    use std::fs;
    use std::io::Write;
    let artifacts_dir = export_root.join("artifacts");
    let sha_dir = artifacts_dir.join("sha256");
    for dir in [&artifacts_dir, &sha_dir] {
        if let Ok(meta) = fs::symlink_metadata(dir) {
            if meta.file_type().is_symlink() {
                return Err("artifact storage path must not traverse symlinks".into());
            }
        }
    }
    fs::create_dir_all(&sha_dir).map_err(|e| format!("create artifacts dir failed: {e}"))?;
    let target = sha_dir.join(digest);
    let tmp = sha_dir.join(format!(".tmp-{}-{}", digest, uuid::Uuid::new_v4()));
    let res = (|| -> io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &target)
    })();
    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res.map_err(|e| format!("write artifact failed: {e}"))
}

#[cfg(all(test, unix))]
mod unix_tests {
    use super::*;

    #[test]
    fn unix_error_mapping_and_rename_cleanup_cover_fail_closed_paths() {
        assert_eq!(
            map_artifact_io_err(io::Error::from_raw_os_error(libc::ELOOP), "d").0,
            "artifact_symlink_prohibited"
        );
        assert_eq!(
            map_artifact_io_err(io::Error::from_raw_os_error(libc::ENOENT), "d").0,
            "artifact_missing"
        );
        assert_eq!(
            map_artifact_io_err(io::Error::from_raw_os_error(libc::ENOTDIR), "d").0,
            "artifact_not_regular_file"
        );
        assert_eq!(
            map_artifact_io_err(io::Error::from_raw_os_error(libc::EACCES), "d").0,
            "artifact_read_error"
        );
        assert!(c_name("bad\0name").is_err());

        // Pre-existing directory at digest path causes renameat failure and unlinks temp file.
        let dir = tempfile::tempdir().unwrap();
        let digest = "a".repeat(64);
        let sha_dir = dir.path().join("artifacts").join("sha256");
        std::fs::create_dir_all(sha_dir.join(&digest)).unwrap();
        assert!(write_artifact_anchored(dir.path(), &digest, b"payload").is_err());
        let leftovers: Vec<_> = std::fs::read_dir(&sha_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp file must be unlinked on error");
    }
}
