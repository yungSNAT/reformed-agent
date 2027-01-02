// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Unix dirfd-pinned TOCTOU-safe profile locking, alias I/O, and deletion.

use std::future::Future;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hermes_core::AgentError;
use rustix::fs::{
    flock, fstat, openat, renameat, statat, unlinkat, AtFlags, FileType, FlockOperation, Mode,
    OFlags, RawMode, Stat, CWD,
};
use rustix::io::Errno;

use crate::profile_store::{
    cfg_err, confirm_profile_delete, io_err, profile_aliases_path, resolve_profile_name,
    validate_delete_profile_component, ProfileAliases,
};

static ALIASES_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn ensure_regular_stat(stat: &Stat, path: &Path, action: &str) -> Result<(u64, u64), AgentError> {
    let ft = FileType::from_raw_mode(stat.st_mode as RawMode);
    if ft != FileType::RegularFile {
        return Err(cfg_err(format!(
            "Refusing to {action} '{}'",
            path.display()
        )));
    }
    #[cfg_attr(
        target_os = "linux",
        expect(clippy::unnecessary_cast, reason = "st_dev is i32 on macOS")
    )]
    let dev = stat.st_dev as u64;
    #[cfg_attr(
        any(target_os = "linux", target_os = "macos"),
        expect(
            clippy::unnecessary_cast,
            reason = "st_ino width differs on 32-bit Unix"
        )
    )]
    let ino = stat.st_ino as u64;
    Ok((dev, ino))
}

fn open_and_fstat_regular(dir: &OwnedFd, filename: &str) -> Result<(Stat, OwnedFd), Errno> {
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let pin = openat(dir, filename, flags, Mode::empty())?;
    Ok((fstat(&pin)?, pin))
}

fn check_same_identity(same: bool, resolved: &str) -> Result<(), AgentError> {
    if !same {
        return Err(cfg_err(format!(
            "Profile '{resolved}' changed before deletion; aborting"
        )));
    }
    Ok(())
}

pub(crate) fn load_profile_aliases_in_dir(
    dir: &OwnedFd,
    profiles_dir: &Path,
) -> Result<ProfileAliases, AgentError> {
    let path = profile_aliases_path(profiles_dir);
    let (stat, fd) = match open_and_fstat_regular(dir, "aliases.json") {
        Ok(ok) => ok,
        Err(Errno::NOENT) => return Ok(ProfileAliases::new()),
        Err(Errno::LOOP | Errno::MLINK) => {
            return Err(cfg_err(format!(
                "Refusing to use symlinked aliases file '{}'",
                path.display()
            )));
        }
        Err(e) => return Err(io_err("read", &path, e)),
    };
    let _ = ensure_regular_stat(&stat, &path, "use non-regular aliases file")?;
    let mut raw = String::new();
    std::fs::File::from(fd)
        .read_to_string(&mut raw)
        .map_err(|e| io_err("read", &path, e))?;
    serde_json::from_str(&raw).map_err(|e| cfg_err(format!("parse {}: {e}", path.display())))
}

pub(crate) fn ensure_aliases_target_writable(dir: &OwnedFd, path: &Path) -> Result<(), AgentError> {
    match statat(dir, "aliases.json", AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => {
            let _ = ensure_regular_stat(&stat, path, "overwrite non-regular aliases file")?;
            Ok(())
        }
        Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(io_err("stat", path, e)),
    }
}

pub(crate) fn save_profile_aliases_in_dir(
    dir: &OwnedFd,
    profiles_dir: &Path,
    aliases: &ProfileAliases,
) -> Result<(), AgentError> {
    let path = profile_aliases_path(profiles_dir);
    let raw = serde_json::to_string_pretty(aliases).map_err(|e| cfg_err(e.to_string()))?;
    let tmp = format!(
        ".aliases.json.tmp.{}.{}",
        std::process::id(),
        ALIASES_TMP_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let fd = openat(dir, &tmp, flags, Mode::from_raw_mode(0o600))
        .map_err(|e| io_err("write", &path, e))?;
    let res = (|| {
        let mut file = std::fs::File::from(fd);
        file.write_all(raw.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|e| io_err("write", &path, e))?;
        ensure_aliases_target_writable(dir, &path)?;
        renameat(dir, &tmp, dir, "aliases.json").map_err(|e| io_err("write", &path, e))
    })();
    if res.is_err() {
        let _ = unlinkat(dir, &tmp, AtFlags::empty());
    }
    res
}

#[derive(Debug)]
pub(crate) struct ProfileTarget {
    pub(crate) filename: String,
    pub(crate) dev: u64,
    pub(crate) ino: u64,
    pub(crate) _pin: OwnedFd,
}

pub(crate) struct ProfileDirLock(pub(crate) OwnedFd);

impl Drop for ProfileDirLock {
    fn drop(&mut self) {
        let _ = flock(&self.0, FlockOperation::Unlock);
    }
}

pub(crate) fn classify_flock_result(res: Result<(), Errno>) -> Result<bool, Errno> {
    match res {
        Ok(()) => Ok(true),
        Err(Errno::WOULDBLOCK) => Ok(false),
        Err(e) => Err(e),
    }
}

pub(crate) async fn acquire_dir_lock_with(
    dir: OwnedFd,
    mut try_lock: impl FnMut(&OwnedFd) -> Result<bool, Errno>,
) -> Result<ProfileDirLock, AgentError> {
    while !try_lock(&dir).map_err(|e| AgentError::Io(format!("lock profiles dir: {e}")))? {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    Ok(ProfileDirLock(dir))
}

async fn acquire_dir_lock(dir: OwnedFd) -> Result<ProfileDirLock, AgentError> {
    acquire_dir_lock_with(dir, |fd| {
        classify_flock_result(flock(fd, FlockOperation::NonBlockingLockExclusive))
    })
    .await
}

pub(crate) fn open_profiles_dir_fd(profiles_dir: &Path) -> Result<OwnedFd, Errno> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    openat(CWD, profiles_dir, flags, Mode::empty())
}

pub(crate) async fn lock_profiles_dir_if_exists(
    profiles_dir: &Path,
) -> Result<Option<ProfileDirLock>, AgentError> {
    match open_profiles_dir_fd(profiles_dir) {
        Ok(fd) => Ok(Some(acquire_dir_lock(fd).await?)),
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::MLINK) => Ok(None),
        Err(e) => Err(io_err("open", profiles_dir, e)),
    }
}

fn profiles_dir_open_error(dir: &Path, req: &str, res: &str, err: Errno) -> AgentError {
    match err {
        Errno::NOENT => cfg_err(format!("Profile '{req}' not found (resolved to '{res}')")),
        Errno::LOOP | Errno::MLINK | Errno::NOTDIR => cfg_err(format!(
            "Refusing to delete profile: '{}' is not a real directory",
            dir.display()
        )),
        e => io_err("open", dir, e),
    }
}

pub(crate) fn open_profiles_dir_nofollow(
    profiles_dir: &Path,
    requested: &str,
    resolved: &str,
) -> Result<OwnedFd, AgentError> {
    open_profiles_dir_fd(profiles_dir)
        .map_err(|e| profiles_dir_open_error(profiles_dir, requested, resolved, e))
}

pub(crate) fn resolve_regular_profile_target(
    dir: &OwnedFd,
    profiles_dir: &Path,
    requested: &str,
    resolved: &str,
) -> Result<ProfileTarget, AgentError> {
    for ext in ["yaml", "yml"] {
        let filename = format!("{resolved}.{ext}");
        let path = profiles_dir.join(&filename);
        match statat(dir, &filename, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => {
                let (dev, ino) =
                    ensure_regular_stat(&stat, &path, "delete non-regular profile entry")?;
                let (fstat, pin) =
                    open_and_fstat_regular(dir, &filename).map_err(|e| io_err("open", &path, e))?;
                let (fdev, fino) =
                    ensure_regular_stat(&fstat, &path, "delete non-regular profile entry")?;
                check_same_identity((fdev, fino) == (dev, ino), resolved)?;
                return Ok(ProfileTarget {
                    filename,
                    dev,
                    ino,
                    _pin: pin,
                });
            }
            Err(Errno::NOENT) => continue,
            Err(e) => return Err(io_err("stat", &path, e)),
        }
    }
    Err(cfg_err(format!(
        "Profile '{requested}' not found (resolved to '{resolved}')"
    )))
}

fn unlink_verified_target(
    dir: &OwnedFd,
    profiles_dir: &Path,
    requested: &str,
    resolved: &str,
    target: &ProfileTarget,
) -> Result<PathBuf, AgentError> {
    let verified = resolve_regular_profile_target(dir, profiles_dir, requested, resolved)?;
    let same = (&verified.filename, verified.dev, verified.ino)
        == (&target.filename, target.dev, target.ino);
    check_same_identity(same, resolved)?;
    let display_path = profiles_dir.join(&verified.filename);
    unlinkat(dir, &verified.filename, AtFlags::empty())
        .map_err(|e| io_err("remove", &display_path, e))?;
    Ok(display_path)
}

pub(crate) async fn confirm_and_delete_target_locked_with<
    Fut: Future<Output = Result<bool, AgentError>>,
>(
    profiles_dir: &Path,
    requested: &str,
    resolved: &str,
    target: ProfileTarget,
    confirm: impl FnOnce(String) -> Fut,
    after_unlink: impl FnOnce(&OwnedFd) -> Result<(), AgentError>,
) -> Result<Option<PathBuf>, AgentError> {
    let prompt = format!(
        "Delete profile '{resolved}' ({})?",
        profiles_dir.join(&target.filename).display()
    );
    if !confirm(prompt).await? {
        println!("Aborted.");
        return Ok(None);
    }
    let dir = open_profiles_dir_nofollow(profiles_dir, requested, resolved)?;
    let lock = acquire_dir_lock(dir).await?;
    let removed = unlink_verified_target(&lock.0, profiles_dir, requested, resolved, &target)?;
    after_unlink(&lock.0)?;
    Ok(Some(removed))
}

#[cfg(test)]
#[cfg(any(coverage, feature = "coverage-gen"))]
pub(crate) async fn delete_profile_locked_with<Fut: Future<Output = Result<bool, AgentError>>>(
    profiles_dir: &Path,
    requested: &str,
    resolved: &str,
    confirm: impl FnOnce(String) -> Fut,
    after_unlink: impl FnOnce(&OwnedFd) -> Result<(), AgentError>,
) -> Result<Option<PathBuf>, AgentError> {
    let target = {
        let dir = open_profiles_dir_nofollow(profiles_dir, requested, resolved)?;
        let lock = acquire_dir_lock(dir).await?;
        resolve_regular_profile_target(&lock.0, profiles_dir, requested, resolved)?
    };
    confirm_and_delete_target_locked_with(
        profiles_dir,
        requested,
        resolved,
        target,
        confirm,
        after_unlink,
    )
    .await
}

#[cfg(test)]
#[cfg(any(coverage, feature = "coverage-gen"))]
pub(crate) async fn delete_profile_file_with<Fut: Future<Output = Result<bool, AgentError>>>(
    profiles_dir: &Path,
    requested: &str,
    resolved: &str,
    confirm: impl FnOnce(String) -> Fut,
) -> Result<Option<PathBuf>, AgentError> {
    delete_profile_locked_with(profiles_dir, requested, resolved, confirm, |_| Ok(())).await
}

#[cfg(test)]
#[cfg(any(coverage, feature = "coverage-gen"))]
pub(crate) async fn delete_profile_file(
    profiles_dir: &Path,
    requested: &str,
    resolved: &str,
    yes: bool,
) -> Result<Option<PathBuf>, AgentError> {
    delete_profile_file_with(profiles_dir, requested, resolved, |p| {
        confirm_profile_delete(p, yes)
    })
    .await
}

fn read_active_profile_in_dir(dir: &OwnedFd) -> Option<String> {
    let fd = openat(
        dir,
        ".active_profile",
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .ok()?;
    let mut raw = String::new();
    std::fs::File::from(fd)
        .take(4096)
        .read_to_string(&mut raw)
        .ok()?;
    Some(raw.trim().to_owned()).filter(|s| !s.is_empty())
}

pub(crate) fn clear_active_profile_on_delete_in_dir(dir: &OwnedFd, resolved: &str) {
    if read_active_profile_in_dir(dir).as_deref() == Some(resolved) {
        let _ = unlinkat(dir, ".active_profile", AtFlags::empty());
    }
}

pub(crate) fn retain_aliases_on_delete_in_dir(
    dir: &OwnedFd,
    profiles_dir: &Path,
    aliases: &mut ProfileAliases,
    resolved: &str,
) -> Result<(), AgentError> {
    let mut current = load_profile_aliases_in_dir(dir, profiles_dir)?;
    current.retain(|_, target| target != resolved);
    save_profile_aliases_in_dir(dir, profiles_dir, &current)?;
    *aliases = current;
    Ok(())
}

pub(crate) async fn resolve_delete_profile_under_lock(
    profiles_dir: &Path,
    aliases: &mut ProfileAliases,
    requested: &str,
) -> Result<(String, ProfileTarget), AgentError> {
    let dir = match open_profiles_dir_fd(profiles_dir) {
        Ok(fd) => fd,
        Err(err) => {
            validate_delete_profile_component(requested)?;
            return Err(profiles_dir_open_error(
                profiles_dir,
                requested,
                requested,
                err,
            ));
        }
    };
    let lock = acquire_dir_lock(dir).await?;
    *aliases = load_profile_aliases_in_dir(&lock.0, profiles_dir)?;
    let resolved = resolve_profile_name(requested, aliases);
    validate_delete_profile_component(&resolved)?;
    let target = resolve_regular_profile_target(&lock.0, profiles_dir, requested, &resolved)?;
    Ok((resolved, target))
}

pub(crate) async fn delete_profile_action(
    profiles_dir: &Path,
    _aliases_path: &Path,
    aliases: &mut ProfileAliases,
    name: Option<&str>,
    yes: bool,
) -> Result<(), AgentError> {
    let requested =
        name.ok_or_else(|| cfg_err("Missing profile name. Usage: reformed profile delete <name>"))?;
    let (resolved, target) =
        resolve_delete_profile_under_lock(profiles_dir, aliases, requested).await?;
    let Some(display_path) = confirm_and_delete_target_locked_with(
        profiles_dir,
        requested,
        &resolved,
        target,
        |p| confirm_profile_delete(p, yes),
        |dir| {
            retain_aliases_on_delete_in_dir(dir, profiles_dir, aliases, &resolved)?;
            clear_active_profile_on_delete_in_dir(dir, &resolved);
            Ok(())
        },
    )
    .await?
    else {
        return Ok(());
    };
    println!("Deleted profile '{resolved}' ({})", display_path.display());
    Ok(())
}
