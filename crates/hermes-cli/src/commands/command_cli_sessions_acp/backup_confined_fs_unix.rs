use super::{checked_mtime, ConfinedFsError, RestoredFileId, RestoredFileMeta, WrittenFileOutcome};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawMode, CWD};
use rustix::io::Errno;
use std::ffi::OsStr;
use std::io::{self, Read};
use std::os::fd::OwnedFd;
use std::path::{Component, Path};

const STAGE_ENTRY_NAME: &str = "payload";

fn create_dir_errno(err: Errno) -> ConfinedFsError {
    ConfinedFsError::CreateDir(err.into())
}

fn extract_errno(err: Errno) -> ConfinedFsError {
    ConfinedFsError::Extract(err.into())
}

fn dir_open_flags() -> OFlags {
    #[cfg(target_os = "linux")]
    {
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
    }
    #[cfg(not(target_os = "linux"))]
    {
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
    }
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
    rustix::fs::openat(parent, name, dir_open_flags(), Mode::empty())
}

fn open_root_dir(root: &Path) -> Result<OwnedFd, ConfinedFsError> {
    let mut current =
        rustix::fs::openat(CWD, "/", dir_open_flags(), Mode::empty()).map_err(create_dir_errno)?;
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
    meta.mode.map_or(Mode::RUSR | Mode::WUSR, |bits| {
        Mode::from_raw_mode((bits as RawMode) & allowed)
    })
}

struct PrivateStageDir<'a> {
    parent_fd: &'a OwnedFd,
    dir_name: String,
    stage_fd: Option<OwnedFd>,
}

impl<'a> PrivateStageDir<'a> {
    fn create(parent_fd: &'a OwnedFd) -> Result<Self, ConfinedFsError> {
        let dir_name = format!(".hermes-stage-{}", uuid::Uuid::new_v4().simple());
        rustix::fs::mkdirat(parent_fd, &dir_name, Mode::RWXU).map_err(extract_errno)?;
        let mut guard = Self {
            parent_fd,
            dir_name,
            stage_fd: None,
        };
        let fd = open_dir_nofollow(parent_fd, OsStr::new(&guard.dir_name)).map_err(extract_errno)?;
        guard.stage_fd = Some(fd);
        Ok(guard)
    }

    fn stage_fd(&self) -> &OwnedFd {
        self.stage_fd.as_ref().expect("stage dir opened")
    }

    fn create_payload(&self) -> Result<OwnedFd, ConfinedFsError> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        rustix::fs::openat(
            self.stage_fd(),
            STAGE_ENTRY_NAME,
            flags,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(extract_errno)
    }
}

impl Drop for PrivateStageDir<'_> {
    fn drop(&mut self) {
        if let Some(ref stage_fd) = self.stage_fd {
            let _ = rustix::fs::unlinkat(stage_fd, STAGE_ENTRY_NAME, AtFlags::empty());
        }
        let _ = rustix::fs::unlinkat(self.parent_fd, &self.dir_name, AtFlags::REMOVEDIR);
    }
}

pub(super) fn verify_entry_identity(
    dir_fd: &OwnedFd,
    name: &OsStr,
    expected: &RestoredFileId,
) -> Result<(), ConfinedFsError> {
    let st = rustix::fs::statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW).map_err(extract_errno)?;
    #[allow(clippy::unnecessary_cast)]
    let actual = RestoredFileId {
        volume: st.st_dev as u64,
        file_id: st.st_ino as u128,
    };
    if actual != *expected {
        return Err(ConfinedFsError::Extract(io::Error::other(
            "staged backup file identity changed during publish",
        )));
    }
    Ok(())
}

fn populate_staged_file(
    fd: OwnedFd,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<(std::fs::File, RestoredFileId), ConfinedFsError> {
    let stat = rustix::fs::fstat(&fd).map_err(extract_errno)?;
    let mut file = std::fs::File::from(fd);
    io::copy(reader, &mut file).map_err(ConfinedFsError::Extract)?;
    if let Some(secs) = meta.mtime {
        file.set_modified(checked_mtime(secs)?)
            .map_err(ConfinedFsError::Extract)?;
    }
    rustix::fs::fchmod(&file, target_unix_mode(meta)).map_err(extract_errno)?;
    #[allow(clippy::unnecessary_cast)]
    let id = RestoredFileId {
        volume: stat.st_dev as u64,
        file_id: stat.st_ino as u128,
    };
    Ok((file, id))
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
    let stage = PrivateStageDir::create(&parent_fd)?;
    let fd = stage.create_payload()?;
    let (_open_file, current_id) = populate_staged_file(fd, reader, meta)?;
    verify_entry_identity(stage.stage_fd(), OsStr::new(STAGE_ENTRY_NAME), &current_id)?;
    rustix::fs::renameat(stage.stage_fd(), STAGE_ENTRY_NAME, &parent_fd, leaf)
        .map_err(extract_errno)?;
    verify_entry_identity(&parent_fd, leaf, &current_id)?;
    Ok(WrittenFileOutcome {
        previous_id,
        current_id,
    })
}
