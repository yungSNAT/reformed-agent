use super::{ConfinedFsError, RestoredFileId, RestoredFileMeta, WrittenFileOutcome};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawMode, CWD};
use rustix::io::Errno;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::path::{Component, Path};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

fn create_dir_errno(err: Errno) -> ConfinedFsError {
    ConfinedFsError::CreateDir(err.into())
}

fn extract_errno(err: Errno) -> ConfinedFsError {
    ConfinedFsError::Extract(err.into())
}

fn is_symlink_dir_error(parent: &OwnedFd, name: &OsStr, err: Errno) -> bool {
    err == Errno::LOOP
        || (err == Errno::NOTDIR
            && rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|st| {
                #[allow(clippy::unnecessary_cast)]
                let ft = FileType::from_raw_mode(st.st_mode as RawMode);
                ft == FileType::Symlink
            }))
}

fn classify_dir_errno(parent: &OwnedFd, name: &OsStr, err: Errno) -> ConfinedFsError {
    if is_symlink_dir_error(parent, name, err) {
        ConfinedFsError::SymlinkRefused
    } else {
        create_dir_errno(err)
    }
}

fn open_dir_nofollow(parent: &OwnedFd, name: &OsStr) -> Result<OwnedFd, Errno> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    rustix::fs::openat(parent, name, flags, Mode::empty())
}

fn open_root_dir(root: &Path) -> Result<OwnedFd, ConfinedFsError> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut current =
        rustix::fs::openat(CWD, "/", flags, Mode::empty()).map_err(create_dir_errno)?;
    for component in root.components() {
        if let Component::Normal(part) = component {
            current = open_dir_nofollow(&current, part)
                .map_err(|err| classify_dir_errno(&current, part, err))?;
        }
    }
    Ok(current)
}

fn step_or_create_dir(parent: &OwnedFd, name: &OsStr) -> Result<OwnedFd, ConfinedFsError> {
    let mut res = open_dir_nofollow(parent, name);
    if res.as_ref().is_err_and(|err| *err == Errno::NOENT) {
        let _ = rustix::fs::mkdirat(parent, name, Mode::RWXU);
        res = open_dir_nofollow(parent, name);
    }
    res.map_err(|err| classify_dir_errno(parent, name, err))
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

fn inspect_existing_leaf(
    parent: &OwnedFd,
    leaf: &OsStr,
) -> Result<Option<RestoredFileId>, ConfinedFsError> {
    match rustix::fs::statat(parent, leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => {
            #[allow(clippy::unnecessary_cast)]
            let ft = FileType::from_raw_mode(st.st_mode as RawMode);
            match ft {
                FileType::Symlink => Err(ConfinedFsError::SymlinkRefused),
                FileType::RegularFile => {
                    #[allow(clippy::unnecessary_cast)]
                    Ok(Some(RestoredFileId {
                        volume: st.st_dev as u64,
                        file_id: st.st_ino as u128,
                    }))
                }
                _ => Err(ConfinedFsError::Extract(io::Error::other(
                    "backup target is not a regular file",
                ))),
            }
        }
        Err(Errno::NOENT) => Ok(None),
        Err(err) => Err(extract_errno(err)),
    }
}

fn target_unix_mode(meta: RestoredFileMeta) -> Mode {
    if meta.restrict_secret {
        return Mode::RUSR | Mode::WUSR;
    }
    let allowed = (Mode::RWXU | Mode::RGRP | Mode::XGRP | Mode::ROTH | Mode::XOTH).bits();
    #[allow(clippy::unnecessary_cast)]
    let raw = meta
        .mode
        .map(|bits| (bits as RawMode) & allowed)
        .filter(|bits| *bits != 0);
    raw.map_or(Mode::RUSR | Mode::WUSR, Mode::from_raw_mode)
}

fn create_sibling_temp_file(parent: &OwnedFd) -> Result<(String, OwnedFd), ConfinedFsError> {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!(".hermes-restore-{}-{seq}.tmp", std::process::id());
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd =
        rustix::fs::openat(parent, &name, flags, Mode::RUSR | Mode::WUSR).map_err(extract_errno)?;
    Ok((name, fd))
}

fn populate_temp_file(
    fd: OwnedFd,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<RestoredFileId, ConfinedFsError> {
    let stat = rustix::fs::fstat(&fd).map_err(extract_errno)?;
    let mut file = std::fs::File::from(fd);
    io::copy(reader, &mut file).map_err(ConfinedFsError::Extract)?;
    if let Some(secs) = meta.mtime {
        file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
            .map_err(ConfinedFsError::Extract)?;
    }
    rustix::fs::fchmod(&file, target_unix_mode(meta)).map_err(extract_errno)?;
    #[allow(clippy::unnecessary_cast)]
    Ok(RestoredFileId {
        volume: stat.st_dev as u64,
        file_id: stat.st_ino as u128,
    })
}

pub(super) fn write_confined_file(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<WrittenFileOutcome, ConfinedFsError> {
    let parent_rel = rel.parent().unwrap_or(Path::new(""));
    let leaf = rel
        .file_name()
        .ok_or_else(|| ConfinedFsError::Extract(io::Error::other("missing backup file name")))?;
    let parent_fd = ensure_confined_dir(root, parent_rel)?;
    let previous_id = inspect_existing_leaf(&parent_fd, leaf)?;
    let (tmp_name, fd) = create_sibling_temp_file(&parent_fd)?;
    let result = populate_temp_file(fd, reader, meta).and_then(|current_id| {
        rustix::fs::renameat(&parent_fd, &tmp_name, &parent_fd, leaf).map_err(extract_errno)?;
        Ok(current_id)
    });
    match result {
        Ok(current_id) => Ok(WrittenFileOutcome {
            previous_id,
            current_id,
        }),
        Err(err) => {
            let _ = rustix::fs::unlinkat(&parent_fd, &tmp_name, AtFlags::empty());
            Err(err)
        }
    }
}
