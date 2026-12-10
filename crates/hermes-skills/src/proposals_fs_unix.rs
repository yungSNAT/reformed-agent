//! Unix directory-fd-relative (`openat`/`mkdirat`/`linkat`/`renameat`/`unlinkat`) primitives.

use std::ffi::CString;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};

use super::{next_temp_name, parent_dir_for_sync, SkillMutationLock, LOCKS_SUBDIR};
use crate::proposals::ProposalError;

fn to_cstring(s: &str) -> Result<CString, ProposalError> {
    CString::new(s.as_bytes())
        .map_err(|_| ProposalError::UnsafeFile("NUL byte in path component".into()))
}

fn open_dir_nofollow(path: &Path) -> Result<File, ProposalError> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| ProposalError::UnsafeFile("NUL byte in root path".into()))?;
    // SAFETY: c_path is NUL-terminated; O_DIRECTORY | O_NOFOLLOW rejects symlinks and non-dirs.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return if matches!(err.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
            Err(ProposalError::UnsafeFile(format!(
                "root directory is a symlink or non-directory: {}",
                path.display()
            )))
        } else {
            Err(ProposalError::Io(err.to_string()))
        };
    }
    // SAFETY: fd is a freshly opened valid directory descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn openat_dir_nofollow(
    parent: &File,
    comp: &str,
    create: bool,
) -> Result<Option<File>, ProposalError> {
    let c_comp = to_cstring(comp)?;
    if create {
        // SAFETY: parent is an open directory fd; c_comp is NUL-terminated.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let mk = unsafe { libc::mkdirat(parent.as_raw_fd(), c_comp.as_ptr(), 0o700) };
        if mk == 0 {
            parent.sync_all()?;
        } else {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EEXIST) {
                return Err(ProposalError::Io(err.to_string()));
            }
        }
    }
    // SAFETY: parent is an open directory fd; O_DIRECTORY | O_NOFOLLOW rejects symlinks.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            c_comp.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENOENT) if !create => Ok(None),
            Some(libc::ELOOP | libc::ENOTDIR) => Err(ProposalError::UnsafeFile(format!(
                "symlink or non-directory component '{comp}'"
            ))),
            _ => Err(ProposalError::Io(err.to_string())),
        };
    }
    // SAFETY: fd is a freshly opened valid directory descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}

pub(super) fn verify_dir_no_symlink(dir: &Path) -> Result<PathBuf, ProposalError> {
    let _handle = open_dir_nofollow(dir)?;
    fs::canonicalize(dir).map_err(|e| ProposalError::Io(e.to_string()))
}

pub(super) fn acquire_skill_mutation_lock(
    skills_root: &Path,
    skill_id: &str,
) -> Result<SkillMutationLock, ProposalError> {
    let root_dir = open_dir_nofollow(skills_root)?;
    let locks_dir = openat_dir_nofollow(&root_dir, LOCKS_SUBDIR, true)?
        .ok_or_else(|| ProposalError::Io("failed to open locks directory".into()))?;
    let lock_name = format!("{skill_id}.lock");
    let c_lock = to_cstring(&lock_name)?;
    // SAFETY: locks_dir is an open directory fd; O_NOFOLLOW | O_NONBLOCK rejects symlinks/FIFOs.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe {
        libc::openat(
            locks_dir.as_raw_fd(),
            c_lock.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return if err.raw_os_error() == Some(libc::ELOOP) {
            Err(ProposalError::UnsafeFile(format!(
                "lock symlink rejected: {lock_name}"
            )))
        } else {
            Err(ProposalError::Io(err.to_string()))
        };
    }
    // SAFETY: fd is a freshly opened valid file descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.file_type().is_file() {
        return Err(ProposalError::UnsafeFile(format!(
            "lock path is not a regular file: {lock_name}"
        )));
    }
    let lock_path = skills_root.join(LOCKS_SUBDIR).join(lock_name);
    file.try_lock().map_err(|err| match err {
        std::fs::TryLockError::WouldBlock => ProposalError::LockBusy(lock_path),
        std::fs::TryLockError::Error(io) => ProposalError::Io(io.to_string()),
    })?;
    Ok(SkillMutationLock::from_locked_file(file))
}

pub(super) fn open_regular_nofollow_contained(
    root: &Path,
    rel_components: &[&str],
) -> Result<Option<File>, ProposalError> {
    if rel_components.is_empty() {
        return Err(ProposalError::UnsafeFile("empty relative path".into()));
    }
    let mut cur_dir = open_dir_nofollow(root)?;
    for comp in &rel_components[..rel_components.len() - 1] {
        let Some(next) = openat_dir_nofollow(&cur_dir, comp, false)? else {
            return Ok(None);
        };
        cur_dir = next;
    }
    let leaf = rel_components[rel_components.len() - 1];
    let c_leaf = to_cstring(leaf)?;
    // SAFETY: cur_dir is an open directory fd; O_NOFOLLOW | O_NONBLOCK prevents symlink/FIFO blocks.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe {
        libc::openat(
            cur_dir.as_raw_fd(),
            c_leaf.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENOENT) => Ok(None),
            Some(libc::ELOOP) => Err(ProposalError::UnsafeFile(format!(
                "symlink rejected: {leaf}"
            ))),
            _ => Err(ProposalError::Io(err.to_string())),
        };
    }
    // SAFETY: fd is a freshly opened valid file descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.file_type().is_file() {
        return Err(ProposalError::UnsafeFile(format!(
            "'{leaf}' is not a regular file"
        )));
    }
    Ok(Some(file))
}

fn write_temp_in_dir(dir: &File, bytes: &[u8]) -> Result<CString, ProposalError> {
    let tmp_name = next_temp_name();
    let c_tmp = to_cstring(&tmp_name)?;
    // SAFETY: dir is an open directory fd; O_CREAT | O_EXCL | O_NOFOLLOW creates a fresh file.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c_tmp.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600,
        )
    };
    if fd < 0 {
        return Err(ProposalError::Io(
            std::io::Error::last_os_error().to_string(),
        ));
    }
    // SAFETY: fd is a freshly opened valid descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut file = unsafe { File::from_raw_fd(fd) };
    if let Err(err) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        // SAFETY: dir and c_tmp are valid.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { libc::unlinkat(dir.as_raw_fd(), c_tmp.as_ptr(), 0) };
        return Err(ProposalError::Io(err.to_string()));
    }
    Ok(c_tmp)
}

pub(super) fn write_atomic_no_replace(
    root: &Path,
    rel_dir: Option<&str>,
    file_name: &str,
    already_exists_id: &str,
    bytes: &[u8],
) -> Result<(), ProposalError> {
    let root_dir = open_dir_nofollow(root)?;
    let target_dir = match rel_dir {
        Some(sub) => openat_dir_nofollow(&root_dir, sub, true)?
            .ok_or_else(|| ProposalError::Io("failed to open target subdir".into()))?,
        None => root_dir,
    };
    let c_dest = to_cstring(file_name)?;
    let c_tmp = write_temp_in_dir(&target_dir, bytes)?;
    // SAFETY: target_dir is an open directory fd; linkat atomically fails with EEXIST if dest exists.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = unsafe {
        libc::linkat(
            target_dir.as_raw_fd(),
            c_tmp.as_ptr(),
            target_dir.as_raw_fd(),
            c_dest.as_ptr(),
            0,
        )
    };
    let link_err = if rc != 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    // SAFETY: target_dir and c_tmp are valid.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { libc::unlinkat(target_dir.as_raw_fd(), c_tmp.as_ptr(), 0) };
    match link_err {
        None => {
            target_dir.sync_all()?;
            Ok(())
        }
        Some(err) if err.raw_os_error() == Some(libc::EEXIST) => {
            Err(ProposalError::AlreadyExists(already_exists_id.to_owned()))
        }
        Some(err) => Err(ProposalError::Io(err.to_string())),
    }
}

pub(super) fn write_atomic_replace_contained(
    root: &Path,
    rel_dir: Option<&str>,
    file_name: &str,
    bytes: &[u8],
) -> Result<PathBuf, ProposalError> {
    let root_dir = open_dir_nofollow(root)?;
    let target_dir = match rel_dir {
        Some(sub) => openat_dir_nofollow(&root_dir, sub, true)?
            .ok_or_else(|| ProposalError::Io("failed to open target subdir".into()))?,
        None => root_dir,
    };
    let c_dest = to_cstring(file_name)?;
    // SAFETY: zeroed stat populated by fstatat before inspection.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: target_dir is an open directory fd; AT_SYMLINK_NOFOLLOW rejects symlinks.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe {
        libc::fstatat(
            target_dir.as_raw_fd(),
            c_dest.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } == 0
        && (st.st_mode & libc::S_IFMT) != libc::S_IFREG
    {
        return Err(ProposalError::UnsafeFile(format!(
            "destination is not a regular file: {file_name}"
        )));
    }
    let c_tmp = write_temp_in_dir(&target_dir, bytes)?;
    // SAFETY: target_dir is an open directory fd; renameat atomically replaces dest within dir.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = unsafe {
        libc::renameat(
            target_dir.as_raw_fd(),
            c_tmp.as_ptr(),
            target_dir.as_raw_fd(),
            c_dest.as_ptr(),
        )
    };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        // SAFETY: target_dir and c_tmp are valid.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { libc::unlinkat(target_dir.as_raw_fd(), c_tmp.as_ptr(), 0) };
        return Err(ProposalError::Io(err.to_string()));
    }
    target_dir.sync_all()?;
    let dest = match rel_dir {
        Some(sub) => root.join(sub).join(file_name),
        None => root.join(file_name),
    };
    Ok(dest)
}

pub(super) fn sync_parent_dir(path: &Path) -> Result<(), std::io::Error> {
    File::open(parent_dir_for_sync(path))?.sync_all()
}

#[cfg(test)]
mod unix_error_path_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn covers_unix_proposal_fs_error_paths() {
        let base = tempfile::tempdir().unwrap();
        let missing = base.path().join("nope");
        assert!(matches!(
            open_dir_nofollow(&missing),
            Err(ProposalError::Io(_))
        ));

        let reg = base.path().join("reg.txt");
        fs::write(&reg, "x").unwrap();
        assert!(matches!(
            open_dir_nofollow(&reg),
            Err(ProposalError::UnsafeFile(_))
        ));

        let root = base.path().join("root");
        fs::create_dir(&root).unwrap();
        assert!(matches!(
            open_regular_nofollow_contained(&root, &[]),
            Err(ProposalError::UnsafeFile(_))
        ));

        // Symlinked leaf file rejected by open_regular_nofollow_contained.
        symlink(&reg, root.join("sym.md")).unwrap();
        assert!(matches!(
            open_regular_nofollow_contained(&root, &["sym.md"]),
            Err(ProposalError::UnsafeFile(_))
        ));

        // Symlinked lock file rejected by acquire_skill_mutation_lock.
        let locks = root.join(LOCKS_SUBDIR);
        fs::create_dir(&locks).unwrap();
        symlink(&reg, locks.join("symlock.lock")).unwrap();
        assert!(matches!(
            acquire_skill_mutation_lock(&root, "symlock"),
            Err(ProposalError::UnsafeFile(_))
        ));

        // Directory at lock path rejected as non-regular.
        fs::create_dir(locks.join("dirlock.lock")).unwrap();
        assert!(matches!(
            acquire_skill_mutation_lock(&root, "dirlock"),
            Err(ProposalError::Io(_))
        ));

        // Non-regular destination (directory) rejected by write_atomic_replace_contained.
        fs::create_dir(root.join("dest-dir")).unwrap();
        assert!(matches!(
            write_atomic_replace_contained(&root, None, "dest-dir", b"hi"),
            Err(ProposalError::UnsafeFile(_))
        ));

        // FIFO at lock path rejected as non-regular file.
        let fifo_lock = locks.join("fifolock.lock");
        let c_fifo = CString::new(fifo_lock.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path in tempdir.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            acquire_skill_mutation_lock(&root, "fifolock"),
            Err(ProposalError::UnsafeFile(_))
        ));

        // Read-only directory exercises mkdirat / write_temp_in_dir I/O errors.
        use std::os::unix::fs::PermissionsExt;
        let ro_dir = base.path().join("ro");
        fs::create_dir(&ro_dir).unwrap();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o500)).unwrap();
        let ro_fd = open_dir_nofollow(&ro_dir).unwrap();
        assert!(matches!(
            openat_dir_nofollow(&ro_fd, "child", true),
            Err(ProposalError::Io(_))
        ));
        assert!(matches!(
            write_temp_in_dir(&ro_fd, b"x"),
            Err(ProposalError::Io(_))
        ));
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
}
