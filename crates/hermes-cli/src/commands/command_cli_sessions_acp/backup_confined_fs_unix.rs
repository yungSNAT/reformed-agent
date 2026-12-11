use super::{checked_mtime, ConfinedFsError, RestoredFileId, RestoredFileMeta, WrittenFileOutcome};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawMode, CWD};
use rustix::io::Errno;
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::io::Seek;
use std::io::{self, Read};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::path::{Component, Path};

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

/// Owner-only (`0o700`) staging directory inside `parent_fd` holding one
/// random-named entry for confined publication.
///
/// Threat model:
/// - Component-wise `O_NOFOLLOW` traversal confines restores to declared roots
///   and refuses symlinks/hardlink-target overwrites.
/// - Mode `0o700` isolates staged payloads from other unprivileged UIDs; on
///   Linux filesystems supporting `O_TMPFILE`, payloads stay unlinked during
///   writes and new files publish directly via `linkat(/proc/self/fd/<fd>)`.
/// - POSIX/Linux has no handle-pinned atomic `renamefd` syscall for replacing
///   an existing file, and discretionary permissions cannot isolate a process
///   from a hostile same-UID peer (which already has write/chmod authority over
///   the user's destination directory). Pre-rename `(st_dev, st_ino)` identity
///   verification is defense-in-depth, not a same-UID security boundary.
struct PrivateStageDir<'a> {
    parent_fd: &'a OwnedFd,
    dir_name: String,
    stage_fd: Option<OwnedFd>,
    entry_name: String,
}

impl<'a> PrivateStageDir<'a> {
    fn create(parent_fd: &'a OwnedFd) -> Result<Self, ConfinedFsError> {
        let dir_name = format!(".hermes-stage-{}", uuid::Uuid::new_v4().simple());
        let entry_name = format!("p-{}", uuid::Uuid::new_v4().simple());
        rustix::fs::mkdirat(parent_fd, &dir_name, Mode::RWXU).map_err(extract_errno)?;
        let mut guard = Self {
            parent_fd,
            dir_name,
            stage_fd: None,
            entry_name,
        };
        let stage_fd =
            open_dir_nofollow(parent_fd, OsStr::new(&guard.dir_name)).map_err(extract_errno)?;
        guard.stage_fd = Some(stage_fd);
        Ok(guard)
    }

    fn stage_fd(&self) -> &OwnedFd {
        self.stage_fd.as_ref().expect("stage dir opened")
    }

    fn entry_name(&self) -> &OsStr {
        OsStr::new(&self.entry_name)
    }

    fn create_payload(&self) -> Result<OwnedFd, ConfinedFsError> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        rustix::fs::openat(
            self.stage_fd(),
            self.entry_name(),
            flags,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(extract_errno)
    }
}

impl Drop for PrivateStageDir<'_> {
    fn drop(&mut self) {
        if let Some(ref stage_fd) = self.stage_fd {
            let _ = rustix::fs::unlinkat(stage_fd, &self.entry_name, AtFlags::empty());
        }
        let _ = rustix::fs::unlinkat(self.parent_fd, &self.dir_name, AtFlags::REMOVEDIR);
    }
}

fn verify_entry_identity(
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
            "staged backup file identity changed before publish",
        )));
    }
    Ok(())
}

/// Verifies the staged entry still matches `expected` strictly BEFORE invoking
/// `renameat`, so a detected mismatch never mutates the destination leaf.
pub(super) fn publish_verified_stage_entry(
    stage_fd: &OwnedFd,
    entry_name: &OsStr,
    parent_fd: &OwnedFd,
    leaf: &OsStr,
    expected: &RestoredFileId,
) -> Result<(), ConfinedFsError> {
    verify_entry_identity(stage_fd, entry_name, expected)?;
    rustix::fs::renameat(stage_fd, entry_name, parent_fd, leaf).map_err(extract_errno)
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

fn stage_and_publish_in_private_dir(
    parent_fd: &OwnedFd,
    leaf: &OsStr,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<RestoredFileId, ConfinedFsError> {
    let stage = PrivateStageDir::create(parent_fd)?;
    let fd = stage.create_payload()?;
    let (_open_file, current_id) = populate_staged_file(fd, reader, meta)?;
    publish_verified_stage_entry(
        stage.stage_fd(),
        stage.entry_name(),
        parent_fd,
        leaf,
        &current_id,
    )?;
    Ok(current_id)
}

#[cfg(target_os = "linux")]
fn is_tmpfile_fallback_errno(err: Errno) -> bool {
    matches!(
        err,
        Errno::OPNOTSUPP | Errno::ISDIR | Errno::INVAL | Errno::NOENT | Errno::ACCESS | Errno::XDEV
    )
}

#[cfg(target_os = "linux")]
fn default_open_tmpfile(parent_fd: &OwnedFd) -> Result<OwnedFd, Errno> {
    let flags = OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC;
    rustix::fs::openat(parent_fd, ".", flags, Mode::RUSR | Mode::WUSR)
}

#[cfg(target_os = "linux")]
fn link_tmpfile_into(file: &std::fs::File, dir_fd: &OwnedFd, name: &OsStr) -> Result<(), Errno> {
    let proc_fd = format!("/proc/self/fd/{}", file.as_raw_fd());
    rustix::fs::linkat(CWD, proc_fd, dir_fd, name, AtFlags::SYMLINK_FOLLOW)
}

#[cfg(target_os = "linux")]
struct LinuxPublishTarget<'a> {
    parent_fd: &'a OwnedFd,
    leaf: &'a OsStr,
    previous_id: Option<&'a RestoredFileId>,
    meta: RestoredFileMeta,
}

#[cfg(target_os = "linux")]
fn rewind_and_publish_in_private_dir(
    open_file: &mut std::fs::File,
    target: LinuxPublishTarget<'_>,
) -> Result<RestoredFileId, ConfinedFsError> {
    open_file
        .seek(io::SeekFrom::Start(0))
        .map_err(ConfinedFsError::Extract)?;
    stage_and_publish_in_private_dir(target.parent_fd, target.leaf, open_file, target.meta)
}

#[cfg(target_os = "linux")]
fn publish_populated_tmpfile_with(
    mut open_file: std::fs::File,
    current_id: RestoredFileId,
    target: LinuxPublishTarget<'_>,
    mut link_fn: impl FnMut(&std::fs::File, &OwnedFd, &OsStr) -> Result<(), Errno>,
) -> Result<RestoredFileId, ConfinedFsError> {
    if target.previous_id.is_none() {
        match link_fn(&open_file, target.parent_fd, target.leaf) {
            Ok(()) => return Ok(current_id),
            Err(Errno::EXIST) => {}
            Err(err) if is_tmpfile_fallback_errno(err) => {
                return rewind_and_publish_in_private_dir(&mut open_file, target);
            }
            Err(err) => return Err(extract_errno(err)),
        }
    }
    let stage = PrivateStageDir::create(target.parent_fd)?;
    match link_fn(&open_file, stage.stage_fd(), stage.entry_name()) {
        Ok(()) => {
            publish_verified_stage_entry(
                stage.stage_fd(),
                stage.entry_name(),
                target.parent_fd,
                target.leaf,
                &current_id,
            )?;
            Ok(current_id)
        }
        Err(err) if is_tmpfile_fallback_errno(err) => {
            drop(stage);
            rewind_and_publish_in_private_dir(&mut open_file, target)
        }
        Err(err) => Err(extract_errno(err)),
    }
}

#[cfg(target_os = "linux")]
fn stage_and_publish_linux_with(
    target: LinuxPublishTarget<'_>,
    reader: &mut dyn Read,
    open_tmpfile: impl FnOnce(&OwnedFd) -> Result<OwnedFd, Errno>,
    link_fn: impl FnMut(&std::fs::File, &OwnedFd, &OsStr) -> Result<(), Errno>,
) -> Result<RestoredFileId, ConfinedFsError> {
    match open_tmpfile(target.parent_fd) {
        Ok(fd) => {
            let (open_file, current_id) = populate_staged_file(fd, reader, target.meta)?;
            publish_populated_tmpfile_with(open_file, current_id, target, link_fn)
        }
        Err(err) if is_tmpfile_fallback_errno(err) => {
            stage_and_publish_in_private_dir(target.parent_fd, target.leaf, reader, target.meta)
        }
        Err(err) => Err(extract_errno(err)),
    }
}

#[cfg(target_os = "linux")]
fn write_confined_file_linux_with(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
    open_tmpfile: impl FnOnce(&OwnedFd) -> Result<OwnedFd, Errno>,
    link_fn: impl FnMut(&std::fs::File, &OwnedFd, &OsStr) -> Result<(), Errno>,
) -> Result<WrittenFileOutcome, ConfinedFsError> {
    let parent_rel = rel.parent().unwrap_or(Path::new(""));
    let leaf = rel
        .file_name()
        .ok_or_else(|| ConfinedFsError::Extract(io::Error::other("missing backup file name")))?;
    let parent_fd = ensure_confined_dir(root, parent_rel)?;
    let previous_id = inspect_existing_leaf(&parent_fd, leaf)?;
    let target = LinuxPublishTarget {
        parent_fd: &parent_fd,
        leaf,
        previous_id: previous_id.as_ref(),
        meta,
    };
    let current_id = stage_and_publish_linux_with(target, reader, open_tmpfile, link_fn)?;
    Ok(WrittenFileOutcome {
        previous_id,
        current_id,
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn write_confined_file_with_tmpfile_hooks(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
    open_tmpfile_err: Option<Errno>,
    mut link_err: Option<Errno>,
) -> Result<WrittenFileOutcome, ConfinedFsError> {
    write_confined_file_linux_with(
        root,
        rel,
        reader,
        meta,
        |fd| open_tmpfile_err.map_or_else(|| default_open_tmpfile(fd), Err),
        |file, dir, name| {
            link_err
                .take()
                .map_or_else(|| link_tmpfile_into(file, dir, name), Err)
        },
    )
}

#[cfg(target_os = "linux")]
pub(super) fn write_confined_file(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<WrittenFileOutcome, ConfinedFsError> {
    write_confined_file_linux_with(
        root,
        rel,
        reader,
        meta,
        default_open_tmpfile,
        link_tmpfile_into,
    )
}

#[cfg(not(target_os = "linux"))]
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
    let current_id = stage_and_publish_in_private_dir(&parent_fd, leaf, reader, meta)?;
    Ok(WrittenFileOutcome {
        previous_id,
        current_id,
    })
}
