use std::io::{self, ErrorKind, Read};
use std::path::{Component, Path};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct RestoredFileId {
    pub(super) volume: u64,
    pub(super) file_id: u64,
}

#[derive(Debug)]
pub(super) enum ConfinedFsError {
    SymlinkRefused,
    CreateDir(io::Error),
    Extract(io::Error),
}

pub(super) fn confined_fs_error_to_agent(err: ConfinedFsError) -> hermes_core::AgentError {
    match err {
        ConfinedFsError::SymlinkRefused => hermes_core::AgentError::Io(
            "Extract error: refused symlink target during backup restore".to_string(),
        ),
        ConfinedFsError::CreateDir(io_err) => {
            hermes_core::AgentError::Io(format!("Create dir error: {io_err}"))
        }
        ConfinedFsError::Extract(io_err) => {
            hermes_core::AgentError::Io(format!("Extract error: {io_err}"))
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::{ConfinedFsError, RestoredFileId};
    use rustix::fs::{FileType, Mode, OFlags, RawMode, CWD};
    use rustix::io::Errno;
    use std::ffi::OsStr;
    use std::io::{self, Read};
    use std::os::fd::OwnedFd;
    use std::path::{Component, Path};

    fn map_dir_errno(err: Errno) -> ConfinedFsError {
        if err == Errno::LOOP {
            ConfinedFsError::SymlinkRefused
        } else {
            ConfinedFsError::CreateDir(err.into())
        }
    }

    fn extract_errno(err: Errno) -> ConfinedFsError {
        ConfinedFsError::Extract(err.into())
    }

    fn open_dir_nofollow(parent: &OwnedFd, name: &OsStr) -> Result<OwnedFd, Errno> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        rustix::fs::openat(parent, name, flags, Mode::empty())
    }

    fn open_root_dir(root: &Path) -> Result<OwnedFd, ConfinedFsError> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        rustix::fs::openat(CWD, root, flags, Mode::empty()).map_err(map_dir_errno)
    }

    fn step_or_create_dir(parent: &OwnedFd, name: &OsStr) -> Result<OwnedFd, ConfinedFsError> {
        match open_dir_nofollow(parent, name) {
            Ok(fd) => Ok(fd),
            Err(Errno::NOENT) => {
                let _ = rustix::fs::mkdirat(parent, name, Mode::RWXU);
                open_dir_nofollow(parent, name).map_err(map_dir_errno)
            }
            Err(err) => Err(map_dir_errno(err)),
        }
    }

    pub(super) fn ensure_regular_file_mode(st_mode: RawMode) -> Result<(), ConfinedFsError> {
        if FileType::from_raw_mode(st_mode) == FileType::RegularFile {
            Ok(())
        } else {
            Err(ConfinedFsError::Extract(io::Error::other(
                "backup target is not a regular file",
            )))
        }
    }

    pub(super) fn ensure_confined_dir(root: &Path, rel: &Path) -> Result<OwnedFd, ConfinedFsError> {
        let mut current = open_root_dir(root)?;
        for component in rel.components() {
            if let Component::Normal(part) = component {
                current = step_or_create_dir(&current, part)?;
            }
        }
        Ok(current)
    }

    pub(super) fn write_confined_file(
        root: &Path,
        rel: &Path,
        reader: &mut dyn Read,
        restrict_secret: bool,
    ) -> Result<RestoredFileId, ConfinedFsError> {
        let parent_rel = rel.parent().unwrap_or(Path::new(""));
        let leaf = rel
            .file_name()
            .ok_or_else(|| ConfinedFsError::Extract(io::Error::other("missing backup file name")))?;
        let parent_fd = ensure_confined_dir(root, parent_rel)?;
        let flags = OFlags::WRONLY
            | OFlags::CREAT
            | OFlags::NOFOLLOW
            | OFlags::NONBLOCK
            | OFlags::CLOEXEC;
        let mode = Mode::RUSR | Mode::WUSR;
        let fd = match rustix::fs::openat(&parent_fd, leaf, flags, mode) {
            Ok(fd) => fd,
            Err(Errno::LOOP) => return Err(ConfinedFsError::SymlinkRefused),
            Err(err) => return Err(extract_errno(err)),
        };
        let stat = rustix::fs::fstat(&fd).map_err(extract_errno)?;
        #[allow(clippy::unnecessary_cast)]
        ensure_regular_file_mode(stat.st_mode as RawMode)?;
        if restrict_secret {
            rustix::fs::fchmod(&fd, mode).map_err(extract_errno)?;
        }
        let mut file = std::fs::File::from(fd);
        file.set_len(0).map_err(ConfinedFsError::Extract)?;
        io::copy(reader, &mut file).map_err(ConfinedFsError::Extract)?;
        #[allow(clippy::unnecessary_cast)]
        Ok(RestoredFileId {
            volume: stat.st_dev as u64,
            file_id: stat.st_ino as u64,
        })
    }
}

#[cfg(not(unix))]
mod imp {
    use super::{ConfinedFsError, RestoredFileId};
    use std::fs::{Metadata, OpenOptions};
    use std::io::{self, ErrorKind, Read};
    use std::path::{Component, Path, PathBuf};

    #[cfg(windows)]
    fn is_reparse_or_symlink(meta: &Metadata) -> bool {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }

    #[cfg(not(windows))]
    fn is_reparse_or_symlink(meta: &Metadata) -> bool {
        meta.file_type().is_symlink()
    }

    #[cfg(windows)]
    fn open_leaf_no_follow(path: &Path) -> io::Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        OpenOptions::new()
            .write(true)
            .create(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    #[cfg(not(windows))]
    fn open_leaf_no_follow(path: &Path) -> io::Result<std::fs::File> {
        OpenOptions::new().write(true).create(true).open(path)
    }

    #[cfg(windows)]
    fn file_identity_from_handle(file: &std::fs::File) -> Result<RestoredFileId, ConfinedFsError> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        };
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
        // SAFETY: `file` is a valid open Windows file handle and `info` points to valid writable storage.
        let ok = unsafe {
            GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr())
        }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if ok == 0 {
            return Err(ConfinedFsError::Extract(io::Error::last_os_error()));
        }
        // SAFETY: `GetFileInformationByHandle` succeeded and fully initialized `info`.
        let info = unsafe { info.assume_init() }; // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        Ok(RestoredFileId {
            volume: u64::from(info.dwVolumeSerialNumber),
            file_id: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }

    #[cfg(not(windows))]
    fn file_identity_from_handle(_file: &std::fs::File) -> Result<RestoredFileId, ConfinedFsError> {
        Err(ConfinedFsError::Extract(io::Error::other(
            "unsupported platform file identity",
        )))
    }

    fn verify_real_dir(path: &Path) -> Result<(), ConfinedFsError> {
        let meta = std::fs::symlink_metadata(path).map_err(ConfinedFsError::CreateDir)?;
        if is_reparse_or_symlink(&meta) {
            return Err(ConfinedFsError::SymlinkRefused);
        }
        if !meta.is_dir() {
            return Err(ConfinedFsError::CreateDir(io::Error::new(
                ErrorKind::AlreadyExists,
                "path component is not a directory",
            )));
        }
        Ok(())
    }

    pub(super) fn ensure_confined_dir(root: &Path, rel: &Path) -> Result<PathBuf, ConfinedFsError> {
        verify_real_dir(root)?;
        let mut current = root.to_path_buf();
        for component in rel.components() {
            let Component::Normal(part) = component else {
                continue;
            };
            current.push(part);
            match std::fs::symlink_metadata(&current) {
                Ok(_) => verify_real_dir(&current)?,
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    std::fs::create_dir(&current).map_err(ConfinedFsError::CreateDir)?;
                    verify_real_dir(&current)?;
                }
                Err(err) => return Err(ConfinedFsError::CreateDir(err)),
            }
        }
        Ok(current)
    }

    pub(super) fn write_confined_file(
        root: &Path,
        rel: &Path,
        reader: &mut dyn Read,
        _restrict_secret: bool,
    ) -> Result<RestoredFileId, ConfinedFsError> {
        let parent_rel = rel.parent().unwrap_or(Path::new(""));
        let leaf = rel
            .file_name()
            .ok_or_else(|| ConfinedFsError::Extract(io::Error::other("missing backup file name")))?;
        let parent_dir = ensure_confined_dir(root, parent_rel)?;
        let leaf_path = parent_dir.join(leaf);
        let mut file = open_leaf_no_follow(&leaf_path).map_err(ConfinedFsError::Extract)?;
        let meta = file.metadata().map_err(ConfinedFsError::Extract)?;
        if is_reparse_or_symlink(&meta) {
            return Err(ConfinedFsError::SymlinkRefused);
        }
        if !meta.is_file() {
            return Err(ConfinedFsError::Extract(io::Error::other(
                "backup target is not a regular file",
            )));
        }
        file.set_len(0).map_err(ConfinedFsError::Extract)?;
        io::copy(reader, &mut file).map_err(ConfinedFsError::Extract)?;
        file_identity_from_handle(&file)
    }
}

fn validate_confined_rel(rel: &Path) -> Result<(), ConfinedFsError> {
    if rel
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(ConfinedFsError::CreateDir(io::Error::new(
            ErrorKind::InvalidInput,
            "confined relative path contains non-normal component",
        )));
    }
    Ok(())
}

pub(super) fn ensure_confined_dir(root: &Path, rel: &Path) -> Result<(), ConfinedFsError> {
    validate_confined_rel(rel)?;
    imp::ensure_confined_dir(root, rel).map(|_| ())
}

pub(super) fn write_confined_file(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    restrict_secret: bool,
) -> Result<RestoredFileId, ConfinedFsError> {
    validate_confined_rel(rel)?;
    imp::write_confined_file(root, rel, reader, restrict_secret)
}

#[cfg(all(test, unix))]
pub(super) fn ensure_regular_file_mode_for_test(
    st_mode: rustix::fs::RawMode,
) -> Result<(), ConfinedFsError> {
    imp::ensure_regular_file_mode(st_mode)
}
