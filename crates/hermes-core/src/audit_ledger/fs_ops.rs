//! Descriptor-anchored filesystem operations and bounded file-open helpers (C2C-3).
//!
//! On Unix, `export_root` itself and every subcomponent (`artifacts`, `sha256`, `<digest>`)
//! are opened with `O_NOFOLLOW | O_CLOEXEC` via `openat`/`mkdirat`/`renameat`, and newly
//! created or reused directory entries are `fsync`ed. OS-managed ancestor paths above
//! `export_root` (e.g., `/var -> /private/var` on macOS) are treated as caller-supplied roots.

use std::fs::{self, File};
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

/// Normalises empty or missing parent paths (e.g., bare `ledger.ndjson`) to `"."`.
pub(super) fn effective_parent(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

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

/// Fsyncs the directory at `dir` on Unix to persist directory entries.
pub(super) fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let target = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(target)?
            .sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// Fsyncs the effective parent directory of `path` on Unix to persist directory entries.
pub(super) fn sync_parent_dir(path: &Path) -> io::Result<()> {
    sync_dir(effective_parent(path))
}

/// Creates `dir` and any missing ancestors, fsyncing newly created parents as well as
/// existing ancestor directories on Unix (stopping cleanly at OS-managed read-only mounts).
pub(super) fn create_dir_all_durable(dir: &Path) -> io::Result<()> {
    let target = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let mut missing = Vec::new();
    let mut cur = target;
    while !cur.exists() {
        missing.push(cur.to_path_buf());
        match cur.parent() {
            Some(p) if !p.as_os_str().is_empty() && p != cur => cur = p,
            _ => break,
        }
    }
    for d in missing.into_iter().rev() {
        match fs::create_dir(&d) {
            Ok(()) => sync_parent_dir(&d)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => sync_parent_dir(&d)?,
            Err(e) => return Err(e),
        }
    }
    sync_dir(target)?;
    sync_parent_dir(target)?;
    #[cfg(unix)]
    for anc in target.ancestors().skip(2) {
        if anc.as_os_str().is_empty() {
            break;
        }
        if let Err(e) = sync_dir(anc) {
            if matches!(
                e.raw_os_error(),
                Some(libc::EACCES | libc::EPERM | libc::EROFS | libc::EINVAL)
            ) {
                break;
            }
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(unix)]
fn c_name(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "interior NUL"))
}

#[cfg(unix)]
fn fsync_fd(fd: BorrowedFd<'_>) -> io::Result<()> {
    // SAFETY: `fd` is a valid borrowed directory descriptor for the duration of this call.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { libc::fsync(fd.as_raw_fd()) } == -1 {
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn is_symlink_at(parent: BorrowedFd<'_>, cname: &CString) -> bool {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `parent` is valid, `cname` is NUL-terminated, `st` is valid out-pointer.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            cname.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if rc != 0 {
        return false;
    }
    // SAFETY: `fstatat` succeeded and initialized `st`.
    let st = unsafe { st.assume_init() }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    (st.st_mode & libc::S_IFMT) == libc::S_IFLNK
}

#[cfg(unix)]
fn open_root_dir(export_root: &Path) -> io::Result<OwnedFd> {
    let target = if export_root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        export_root
    };
    let res = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(target);
    match res {
        Ok(dir) => Ok(OwnedFd::from(dir)),
        Err(e) => {
            if matches!(e.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR))
                && fs::symlink_metadata(target).is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err(io::Error::from_raw_os_error(libc::ELOOP));
            }
            Err(e)
        }
    }
}

#[cfg(unix)]
fn open_dir_at(parent: BorrowedFd<'_>, name: &str) -> io::Result<OwnedFd> {
    let cname = c_name(name)?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `parent` is a valid directory fd and `cname` is NUL-terminated.
    let raw = unsafe { libc::openat(parent.as_raw_fd(), cname.as_ptr(), flags) }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if raw < 0 {
        let err = io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::ENOTDIR))
            && is_symlink_at(parent, &cname)
        {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
        return Err(err);
    }
    // SAFETY: `raw` is a freshly opened valid file descriptor owned by this function.
    Ok(unsafe { OwnedFd::from_raw_fd(raw) }) // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
}

#[cfg(unix)]
fn ensure_dir_at(parent: BorrowedFd<'_>, name: &str) -> io::Result<OwnedFd> {
    let cname = c_name(name)?;
    // SAFETY: `parent` is a valid directory fd and `cname` is NUL-terminated.
    let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), cname.as_ptr(), 0o700) }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if rc != 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EEXIST) {
            return Err(err);
        }
    }
    fsync_fd(parent)?;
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
    let raw = unsafe { libc::openat(sha_fd.as_raw_fd(), cname.as_ptr(), flags) }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if raw < 0 {
        return Err(map_artifact_io_err(io::Error::last_os_error(), sha256));
    }
    // SAFETY: `raw` is a freshly opened valid file descriptor.
    let file = unsafe { File::from_raw_fd(raw) }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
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

/// Synchronises a validated reused artifact file's contents and the
/// `export_root -> artifacts -> sha256` directory chain on Unix so reused artifacts
/// carry the same durability guarantee as fresh writes.
pub(super) fn sync_artifact_and_chain(export_root: &Path, sha256: &str) -> Result<(), String> {
    #[cfg(unix)]
    {
        let file = open_artifact_readonly(export_root, sha256)
            .map_err(|(code, msg)| format!("sync artifact failed ({code}): {msg}"))?;
        file.sync_all()
            .map_err(|e| format!("sync artifact contents failed: {e}"))?;
        let root_fd =
            open_root_dir(export_root).map_err(|e| format!("open export root failed: {e}"))?;
        let art_fd = open_dir_at(root_fd.as_fd(), "artifacts")
            .map_err(|e| format!("open artifacts dir failed: {e}"))?;
        let sha_fd = open_dir_at(art_fd.as_fd(), "sha256")
            .map_err(|e| format!("open sha256 dir failed: {e}"))?;
        fsync_fd(root_fd.as_fd()).map_err(|e| format!("sync export root failed: {e}"))?;
        fsync_fd(art_fd.as_fd()).map_err(|e| format!("sync artifacts dir failed: {e}"))?;
        fsync_fd(sha_fd.as_fd()).map_err(|e| format!("sync sha256 dir failed: {e}"))?;
    }
    #[cfg(not(unix))]
    let _ = (export_root, sha256);
    Ok(())
}

/// Atomically writes an artifact under `<export_root>/artifacts/sha256/<digest>` using
/// descriptor-relative `mkdirat`/`openat`/`renameat` and fsyncs every directory entry.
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
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let raw = unsafe {
        libc::openat(
            sha_fd.as_raw_fd(),
            c_tmp.as_ptr(),
            flags,
            0o600 as libc::c_uint,
        )
    }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if raw < 0 {
        return Err(format!(
            "create temp artifact failed: {}",
            io::Error::last_os_error()
        ));
    }
    // SAFETY: `raw` is a freshly opened valid file descriptor.
    let mut file = unsafe { File::from_raw_fd(raw) }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let res = (|| -> io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // SAFETY: `sha_fd` is a valid directory fd; `c_tmp` and `c_dst` are NUL-terminated.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe {
            libc::renameat(
                sha_fd.as_raw_fd(),
                c_tmp.as_ptr(),
                sha_fd.as_raw_fd(),
                c_dst.as_ptr(),
            )
        }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if rc == -1 {
            return Err(io::Error::last_os_error());
        }
        fsync_fd(sha_fd.as_fd())
    })();
    if res.is_err() {
        // SAFETY: best-effort cleanup of temp file in `sha_fd`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::unlinkat(sha_fd.as_raw_fd(), c_tmp.as_ptr(), 0);
        } // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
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
        let meta = fs::symlink_metadata(ancestor).map_err(|e| {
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
    let expected_meta = fs::symlink_metadata(&art_path).map_err(|e| {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_parent_and_durable_dir_creation_handle_relative_paths() {
        assert_eq!(effective_parent(Path::new("ledger.ndjson")), Path::new("."));
        assert_eq!(
            effective_parent(Path::new("sub/ledger.ndjson")),
            Path::new("sub")
        );
        assert!(sync_parent_dir(Path::new("ledger.ndjson")).is_ok());

        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("a").join("b").join("c");
        // Simulate interrupted prior creation (parent dirs exist already) and retry.
        fs::create_dir_all(dir.path().join("a").join("b")).unwrap();
        create_dir_all_durable(&nested).unwrap();
        assert!(nested.is_dir());
        // Retry on fully existing nested directory must also sync ancestors cleanly.
        create_dir_all_durable(&nested).unwrap();
    }

    #[cfg(unix)]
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

        let dir = tempfile::tempdir().unwrap();
        let digest = "a".repeat(64);
        let sha_dir = dir.path().join("artifacts").join("sha256");
        fs::create_dir_all(sha_dir.join(&digest)).unwrap();
        assert!(write_artifact_anchored(dir.path(), &digest, b"payload").is_err());
        let leftovers: Vec<_> = fs::read_dir(&sha_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp file must be unlinked on error");
    }
}
