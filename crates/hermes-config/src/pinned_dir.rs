//! Read-only, handle-pinned, no-follow directory inspection.
//!
//! Opens existing directories without creating them or changing permissions,
//! and opens child directories, `.lock` files, and candidate regular files
//! relative to the pinned directory handle so pathname swaps cannot redirect
//! inspection.

use std::ffi::OsString;
use std::io::{self, ErrorKind};

/// Entry kind observed without following symlinks or reparse points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedEntryKind {
    RegularFile,
    Directory,
    Other,
}

/// One entry listed from a [`PinnedDir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedDirEntry {
    pub name: OsString,
    pub kind: PinnedEntryKind,
}

fn validate_single_name(name: &str) -> io::Result<()> {
    let invalid =
        name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']);
    if invalid {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "pinned child name must be a single path component",
        ));
    }
    Ok(())
}

#[cfg(unix)]
mod imp {
    use super::{validate_single_name, PinnedDirEntry, PinnedEntryKind};
    use std::ffi::{CStr, CString, OsString};
    use std::fs::{File, OpenOptions};
    use std::io::{self, ErrorKind, Read};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
    use std::path::Path;
    use std::ptr::NonNull;

    pub struct PinnedDir {
        dir: File,
    }

    pub(super) struct RawDirGuard(NonNull<libc::DIR>);

    impl RawDirGuard {
        pub(super) fn from_raw(dup_fd: RawFd, raw: *mut libc::DIR) -> io::Result<Self> {
            if let Some(ptr) = NonNull::new(raw) {
                return Ok(Self(ptr));
            }
            let err = io::Error::last_os_error();
            // SAFETY: `fdopendir` returned null, so `dup_fd` was not consumed.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                libc::close(dup_fd);
            }
            Err(err)
        }
    }

    impl Drop for RawDirGuard {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a valid owned `DIR*` returned by `fdopendir`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe {
                libc::closedir(self.0.as_ptr());
            }
        }
    }

    fn ensure_regular_file(file: &File) -> io::Result<()> {
        if !file.metadata()?.is_file() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "pinned target is not a regular file",
            ));
        }
        Ok(())
    }

    fn openat_file(parent: RawFd, name: &str, flags: libc::c_int) -> io::Result<Option<File>> {
        validate_single_name(name)?;
        let cname = CString::new(name.as_bytes()).expect("validated no interior NUL");
        // SAFETY: `parent` is a live directory fd and `cname` is NUL-terminated.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let fd = unsafe { libc::openat(parent, cname.as_ptr(), flags) };
        if fd < 0 {
            let err = io::Error::last_os_error();
            return if err.kind() == ErrorKind::NotFound {
                Ok(None)
            } else {
                Err(err)
            };
        }
        // SAFETY: `fd >= 0` is a freshly opened owned descriptor.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        Ok(Some(unsafe { File::from_raw_fd(fd) }))
    }

    fn stat_entry_kind(parent: RawFd, name: &CStr) -> io::Result<PinnedEntryKind> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: `parent` is a valid directory fd, `name` is NUL-terminated, `st` is writable.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe {
            libc::fstatat(
                parent,
                name.as_ptr(),
                st.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        let mode = (rc == 0)
            .then(|| {
                // SAFETY: `fstatat` succeeded and initialized `st`.
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                unsafe { st.assume_init().st_mode & libc::S_IFMT }
            })
            .ok_or_else(io::Error::last_os_error)?;
        Ok(match mode {
            libc::S_IFREG => PinnedEntryKind::RegularFile,
            libc::S_IFDIR => PinnedEntryKind::Directory,
            _ => PinnedEntryKind::Other,
        })
    }

    fn read_errno() -> i32 {
        io::Error::last_os_error().raw_os_error().unwrap_or(0)
    }

    fn clear_errno() {
        #[cfg(target_os = "linux")]
        // SAFETY: `__errno_location` returns the thread-local errno pointer on Linux.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            *libc::__errno_location() = 0;
        }
        #[cfg(target_os = "macos")]
        // SAFETY: `__error` returns the thread-local errno pointer on macOS.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            *libc::__error() = 0;
        }
    }

    pub(super) fn finish_readdir(
        entries: Vec<PinnedDirEntry>,
        err_code: i32,
    ) -> io::Result<Vec<PinnedDirEntry>> {
        if err_code == 0 {
            Ok(entries)
        } else {
            Err(io::Error::from_raw_os_error(err_code))
        }
    }

    fn open_raw_dir(parent: RawFd) -> io::Result<RawDirGuard> {
        // SAFETY: `parent` is a valid directory fd; `F_DUPFD_CLOEXEC` creates an owned copy.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let dup_fd = unsafe { libc::fcntl(parent, libc::F_DUPFD_CLOEXEC, 0) };
        let dup_fd = (dup_fd >= 0)
            .then_some(dup_fd)
            .ok_or_else(io::Error::last_os_error)?;
        // SAFETY: `dup_fd` is an owned descriptor passed to `fdopendir`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let raw = unsafe { libc::fdopendir(dup_fd) };
        let guard = RawDirGuard::from_raw(dup_fd, raw)?;
        // SAFETY: `guard.0` is a valid `DIR*`; rewind so repeated calls start at offset 0.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::rewinddir(guard.0.as_ptr());
        }
        Ok(guard)
    }

    impl PinnedDir {
        pub fn open_existing(path: &Path) -> io::Result<Option<Self>> {
            let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            match OpenOptions::new().read(true).custom_flags(flags).open(path) {
                Ok(dir) => Ok(Some(Self { dir })),
                Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
                Err(err) => Err(err),
            }
        }

        pub fn open_child_dir(&self, name: &str) -> io::Result<Option<Self>> {
            let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            let Some(dir) = openat_file(self.dir.as_raw_fd(), name, flags)? else {
                return Ok(None);
            };
            Ok(Some(Self { dir }))
        }

        pub fn lock_existing_regular_file(&self, name: &str) -> io::Result<Option<File>> {
            let flags = libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
            let Some(file) = openat_file(self.dir.as_raw_fd(), name, flags)? else {
                return Ok(None);
            };
            ensure_regular_file(&file)?;
            file.lock()?;
            Ok(Some(file))
        }

        pub fn list_entries(&self) -> io::Result<Vec<PinnedDirEntry>> {
            let guard = open_raw_dir(self.dir.as_raw_fd())?;
            let mut entries = Vec::new();
            loop {
                clear_errno();
                // SAFETY: `guard.0` is an exclusively owned `DIR*`.
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                let ent = unsafe { libc::readdir(guard.0.as_ptr()) };
                if ent.is_null() {
                    return finish_readdir(entries, read_errno());
                }
                // SAFETY: `d_name` is a NUL-terminated entry name inside the returned `dirent`.
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                let cname = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
                let bytes = cname.to_bytes();
                if bytes == b"." || bytes == b".." {
                    continue;
                }
                let kind = stat_entry_kind(self.dir.as_raw_fd(), cname)?;
                entries.push(PinnedDirEntry {
                    name: OsString::from_vec(bytes.to_vec()),
                    kind,
                });
            }
        }

        pub fn read_regular_file(&self, name: &str) -> io::Result<Vec<u8>> {
            let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
            let mut file = openat_file(self.dir.as_raw_fd(), name, flags)?
                .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "entry disappeared"))?;
            ensure_regular_file(&file)?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok(bytes)
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{validate_single_name, PinnedDirEntry, PinnedEntryKind};
    use crate::{file_identity_from_file, FileIdentity};
    use std::fs::{File, Metadata, OpenOptions};
    use std::io::{self, ErrorKind, Read};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};

    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    fn is_reparse(meta: &Metadata) -> bool {
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }

    pub struct PinnedDir {
        path: PathBuf,
        _handle: File,
        identity: Option<FileIdentity>,
    }

    impl PinnedDir {
        fn verify_pinned(&self) -> io::Result<()> {
            let current = Self::open_handle(&self.path)?;
            let current_id = file_identity_from_file(&current);
            if self.identity.is_some() && current_id != self.identity {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "pinned directory changed identity",
                ));
            }
            Ok(())
        }

        fn open_handle(path: &Path) -> io::Result<File> {
            let handle = OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)?;
            let meta = handle.metadata()?;
            if is_reparse(&meta) || !meta.is_dir() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "target is not a real directory",
                ));
            }
            Ok(handle)
        }

        pub fn open_existing(path: &Path) -> io::Result<Option<Self>> {
            let meta = match std::fs::symlink_metadata(path) {
                Ok(m) => m,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e),
            };
            if is_reparse(&meta) || !meta.is_dir() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "target is not a real directory",
                ));
            }
            let handle = Self::open_handle(path)?;
            let identity = file_identity_from_file(&handle);
            Ok(Some(Self {
                path: path.to_path_buf(),
                _handle: handle,
                identity,
            }))
        }

        pub fn open_child_dir(&self, name: &str) -> io::Result<Option<Self>> {
            validate_single_name(name)?;
            self.verify_pinned()?;
            Self::open_existing(&self.path.join(name))
        }

        pub fn lock_existing_regular_file(&self, name: &str) -> io::Result<Option<File>> {
            validate_single_name(name)?;
            self.verify_pinned()?;
            let child = self.path.join(name);
            let meta = match std::fs::symlink_metadata(&child) {
                Ok(m) => m,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e),
            };
            if is_reparse(&meta) || !meta.is_file() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "lock target is not a regular file",
                ));
            }
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&child)?;
            let fmeta = file.metadata()?;
            if is_reparse(&fmeta) || !fmeta.is_file() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "lock target is not a regular file",
                ));
            }
            file.lock()?;
            Ok(Some(file))
        }

        pub fn list_entries(&self) -> io::Result<Vec<PinnedDirEntry>> {
            self.verify_pinned()?;
            let mut entries = Vec::new();
            for entry in std::fs::read_dir(&self.path)? {
                let entry = entry?;
                let meta = std::fs::symlink_metadata(entry.path())?;
                let kind = if is_reparse(&meta) {
                    PinnedEntryKind::Other
                } else if meta.is_file() {
                    PinnedEntryKind::RegularFile
                } else if meta.is_dir() {
                    PinnedEntryKind::Directory
                } else {
                    PinnedEntryKind::Other
                };
                entries.push(PinnedDirEntry {
                    name: entry.file_name(),
                    kind,
                });
            }
            Ok(entries)
        }

        pub fn read_regular_file(&self, name: &str) -> io::Result<Vec<u8>> {
            validate_single_name(name)?;
            self.verify_pinned()?;
            let mut file = OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(self.path.join(name))?;
            let meta = file.metadata()?;
            if is_reparse(&meta) || !meta.is_file() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "entry is not a regular file",
                ));
            }
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok(bytes)
        }
    }
}

pub use imp::PinnedDir;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_dir_inspects_existing_entries_without_creating_or_following_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        assert!(PinnedDir::open_existing(&missing).unwrap().is_none());
        assert!(!missing.exists());

        let file_path = tmp.path().join("not-a-dir");
        std::fs::write(&file_path, b"hi").unwrap();
        assert!(PinnedDir::open_existing(&file_path).is_err());

        let root = PinnedDir::open_existing(tmp.path()).unwrap().unwrap();
        assert!(root.open_child_dir("missing").unwrap().is_none());
        assert!(root.open_child_dir("../escape").is_err());
        assert!(root.open_child_dir("not-a-dir").is_err());
        assert!(root.lock_existing_regular_file(".lock").unwrap().is_none());
        assert!(!tmp.path().join(".lock").exists());

        std::fs::write(tmp.path().join(".lock"), b"").unwrap();
        let lock = root.lock_existing_regular_file(".lock").unwrap().unwrap();
        drop(lock);

        let child_dir = tmp.path().join("sub");
        std::fs::create_dir(&child_dir).unwrap();
        assert!(root.lock_existing_regular_file("sub").is_err());
        assert!(root.read_regular_file("sub").is_err());
        assert!(root.read_regular_file("missing").is_err());
        assert_eq!(root.read_regular_file("not-a-dir").unwrap(), b"hi");
        assert!(root.open_child_dir("sub").unwrap().is_some());

        let entries = root.list_entries().unwrap();
        assert!(entries
            .iter()
            .any(|e| e.name == "not-a-dir" && e.kind == PinnedEntryKind::RegularFile));
        assert!(entries
            .iter()
            .any(|e| e.name == "sub" && e.kind == PinnedEntryKind::Directory));
    }

    #[cfg(unix)]
    #[test]
    fn pinned_dir_unix_rejects_symlinks_and_covers_fdopendir_and_readdir_errors() {
        use std::os::unix::io::IntoRawFd;

        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::write(&outside, b"secret").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let root = PinnedDir::open_existing(tmp.path()).unwrap().unwrap();
        assert!(root.read_regular_file("link").is_err());
        assert!(root.lock_existing_regular_file("link").is_err());
        let entries = root.list_entries().unwrap();
        assert!(entries
            .iter()
            .any(|e| e.name == "link" && e.kind == PinnedEntryKind::Other));

        assert!(imp::finish_readdir(Vec::new(), libc::EIO).is_err());
        let reg_fd = std::fs::File::open(&outside).unwrap().into_raw_fd();
        assert!(imp::RawDirGuard::from_raw(reg_fd, std::ptr::null_mut()).is_err());
    }
}
