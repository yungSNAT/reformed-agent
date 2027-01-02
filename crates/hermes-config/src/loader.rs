// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Configuration loading from YAML, JSON, and environment variables.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// Re-export ConfigError for convenience
pub use hermes_core::ConfigError;

use crate::config::{
    DisplayConfig, GatewayConfig, ProxyConfig, TerminalBackendType, TerminalConfig,
    TerminalHomeMode, VertexConfig, WebConfig,
};
use crate::merge::{config_as_json, deep_merge, use_current_names};
use crate::paths;

const MANAGED_SCOPE_ENV: &str = MANAGED_DIR_ENV;
#[cfg(not(test))]
const DEFAULT_MANAGED_SCOPE_DIR: &str = "/etc/hermes";

// ---------------------------------------------------------------------------
// ConfigError conversion helpers
// ---------------------------------------------------------------------------

/// Helper function to convert serde_yaml::Error to ConfigError (avoids orphan rule).
fn yaml_to_config_error(e: serde_yaml::Error) -> ConfigError {
    ConfigError::ParseError(e.to_string())
}

/// Helper function to convert serde_json::Error to ConfigError (avoids orphan rule).
fn json_to_config_error(e: serde_json::Error) -> ConfigError {
    ConfigError::ParseError(e.to_string())
}

/// Helper function to convert std::io::Error to ConfigError (avoids orphan rule).
fn io_to_config_error(e: std::io::Error) -> ConfigError {
    ConfigError::ParseError(e.to_string())
}

fn strip_error_path<'a>(path: &str, message: &'a str) -> &'a str {
    if path == "." {
        message
    } else {
        message
            .strip_prefix(path)
            .and_then(|rest| rest.strip_prefix(": "))
            .unwrap_or(message)
    }
}

fn format_named_error(path: &str, fault: String) -> ConfigError {
    // The path of the whole file is a dot.
    let named = if path == "." {
        fault
    } else {
        format!("{path}: {fault}")
    };
    ConfigError::ParseError(named)
}

fn config_parse_error(path: &str, message: &str) -> ConfigError {
    let fault = safe_parse_fault(strip_error_path(path, message))
        .unwrap_or_else(|| "invalid value".to_string());
    format_named_error(path, fault)
}

/// Reads configuration. An error names the key and, for known-safe serde/YAML shapes, the fault
/// or expected type; serde's own message can quote the invalid value, which may be a secret.
fn read_config<'de, T, D>(deserializer: D) -> Result<T, ConfigError>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
    D::Error: std::fmt::Display,
{
    serde_path_to_error::deserialize(deserializer)
        .map_err(|err| config_parse_error(&err.path().to_string(), &err.inner().to_string()))
}

/// `text` without the byte order mark Windows PowerShell 5.1 puts before UTF-8. The YAML parser
/// counts the mark as a column, so it takes the second top-level key for a new document.
pub fn skip_byte_order_mark(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Reads a raw YAML document. Libyaml syntax errors use static parser text and keep their reason
/// and location; value-level faults still go through [`safe_parse_fault`] so oversized scalars or
/// duplicate keys cannot echo secrets.
fn read_yaml_root(contents: &str) -> Result<serde_yaml::Value, ConfigError> {
    let contents = skip_byte_order_mark(contents);
    serde_path_to_error::deserialize(serde_yaml::Deserializer::from_str(contents)).map_err(|err| {
        let path = err.path().to_string();
        let message = err.inner().to_string();
        if let Some(fault) = safe_parse_fault(strip_error_path(&path, &message)) {
            return format_named_error(&path, fault);
        }
        if let Err(syntax) = serde_yaml::from_str::<serde::de::IgnoredAny>(contents) {
            return yaml_to_config_error(syntax);
        }
        format_named_error(&path, "invalid value".to_string())
    })
}

/// Reads JSON configuration. Syntax and EOF errors from `serde_json` use static messages and keep
/// their reason and location; data errors go through [`config_parse_error`] so values stay out.
fn read_json_config<'de, T, R>(
    deserializer: &mut serde_json::Deserializer<R>,
) -> Result<T, ConfigError>
where
    T: serde::Deserialize<'de>,
    R: serde_json::de::Read<'de>,
{
    serde_path_to_error::deserialize(deserializer).map_err(|err| {
        if !err.inner().is_data() {
            return json_to_config_error(err.into_inner());
        }
        config_parse_error(&err.path().to_string(), &err.inner().to_string())
    })
}

fn safe_parse_fault(message: &str) -> Option<String> {
    // Only standard serde shapes put a static expected type after the last `, expected `.
    // `unknown variant`/`unknown field` with no choices end in `, there are no ...`,
    // so matching `, expected ` there would echo text from the value itself.
    let has_expected_clause = message.starts_with("invalid type: ")
        || message.starts_with("invalid value: ")
        || message.starts_with("invalid length ")
        || ((message.starts_with("unknown variant ") || message.starts_with("unknown field "))
            && !message.ends_with(", there are no variants")
            && !message.ends_with(", there are no fields"));
    if let Some((_, expected)) = message
        .rsplit_once(", expected ")
        .filter(|_| has_expected_clause)
    {
        return Some(format!("expected {expected}"));
    }
    if message.starts_with("missing field ")
        || message.starts_with("duplicate field ")
        || message.starts_with("unknown anchor")
        || message.starts_with("trailing characters")
    {
        return Some(message.to_string());
    }
    None
}

static ATOMIC_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn target_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

fn atomic_temp_path(path: &Path) -> Result<PathBuf, ConfigError> {
    let parent = target_parent(path);
    let file_name = path.file_name().ok_or_else(|| {
        ConfigError::ParseError(format!("invalid config path: {}", path.display()))
    })?;
    let nonce = ATOMIC_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(format!(".tmp.{}.{}", std::process::id(), nonce));
    Ok(parent.join(temp_name))
}

/// The file an atomic write to `path` must replace.
///
/// Renaming onto a symlink replaces the link and leaves its target stale, so a
/// link is followed to the file it names, whether or not that file exists yet.
pub fn resolve_symlink_target(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    // Linux follows at most 40 links, so the 41st read must find the file. A
    // longer chain is a loop, and the write then replaces the first link, as a
    // plain rename would.
    for _ in 0..=40 {
        let Ok(target) = std::fs::read_link(&current) else {
            return current;
        };
        // A relative target is resolved against the link's folder.
        current = current.parent().unwrap_or(Path::new("")).join(target);
    }
    path.to_path_buf()
}

/// `resolve_symlink_target` for a credential write, which must not create
/// the folder a link names: an error when `path` links to a file whose
/// folder is missing, as when the link points into a file system that is not
/// mounted. Creating the folder would put the credential on the file system
/// below the mount point. A path that is not a link is returned as it is.
///
/// shortcut: a link to a file directly in an unmounted mount point passes,
/// as that folder exists on the file system below; telling it apart needs
/// the mount table.
pub fn resolve_credential_link_target(path: &Path) -> std::io::Result<PathBuf> {
    let target = resolve_symlink_target(path);
    if target != path {
        let folder = target_parent(&target);
        if !folder.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "{} links to {}, whose folder does not exist",
                    path.display(),
                    target.display()
                ),
            ));
        }
    }
    Ok(target)
}

#[derive(Clone, Copy)]
enum AtomicWriteMode<'a> {
    PreserveExisting,
    OwnerOnly,
    NoFollowExisting {
        identity: Option<crate::FileIdentity>,
        profile: Option<&'a str>,
    },
}

impl AtomicWriteMode<'_> {
    fn private_temp(self) -> bool {
        match self {
            Self::OwnerOnly => true,
            Self::PreserveExisting => false,
            Self::NoFollowExisting { profile, .. } => {
                #[cfg(unix)]
                let private = profile.is_some() && config_chmod_enabled();
                #[cfg(not(unix))]
                let private = profile.is_some();
                private
            }
        }
    }

    fn check_profile_bytes(self, path: &Path, mut file: &std::fs::File) -> Result<(), ConfigError> {
        use std::io::{Read, Seek};
        // An editor outside the profile lock can write in place whilst the
        // new file is syncing. Recheck the bytes before the final path checks.
        // Such a writer can still race the last check and the rename.
        if let Self::NoFollowExisting {
            profile: Some(original),
            ..
        } = self
        {
            file.rewind().map_err(io_to_config_error)?;
            let mut current = Vec::with_capacity(original.len());
            file.take(original.len() as u64 + 1)
                .read_to_end(&mut current)
                .map_err(io_to_config_error)?;
            if current != original.as_bytes() {
                return Err(ConfigError::MergeConflict(format!(
                    "{} changed during the update",
                    path.display()
                )));
            }
        }
        Ok(())
    }
}

/// Atomically write bytes to a path by writing a sibling temp file then renaming.
///
/// A symlinked `path` keeps its link: the temp file is staged beside the
/// link's target, on the target's filesystem, and renamed over the target.
///
/// A rewritten file keeps its access: on Unix the temp file is created with
/// the existing file's permission bits, set again past the umask before any
/// bytes are written (the owner
/// becomes the writer; where the filesystem refuses the change, the file gets
/// the default mode, as before); on Windows the replacement keeps the
/// existing file's DACL.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    atomic_write_bytes_with_mode(path, bytes, AtomicWriteMode::PreserveExisting, None)
}

/// Refuses to overwrite an existing regular file that has another hard link
/// (and on Unix is accessible beyond its owner), matching
/// `atomic_write_owner_only`'s hard-link guard.
pub fn check_owner_only_hard_links(path: &Path, target: &Path) -> std::io::Result<()> {
    // Another account can hard-link a Unix file it cannot read, and a
    // file already 0600 shows nothing under its other names.
    #[cfg(unix)]
    let exposed = |meta: &std::fs::Metadata| {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o077 != 0
    };
    #[cfg(not(unix))]
    let exposed = |_: &std::fs::Metadata| true;
    if let Some(links) = crate::file_identity(target)
        .map(|id| id.links)
        // A folder's link count counts its subfolders, not other names for it.
        .filter(|&n| {
            n > 1 && std::fs::metadata(target).is_ok_and(|meta| meta.is_file() && exposed(&meta))
        })
    {
        return Err(std::io::Error::other(format!(
            "{} has {links} hard links, so the others would keep the old content and access; not writing it",
            path.display()
        )));
    }
    Ok(())
}

/// Atomically write private bytes to `path`, keeping a symlinked store linked
/// whilst refusing a link whose target folder is missing. The file is
/// owner-only from creation (`0o600` on Unix; on Windows the DACL of
/// [`crate::owner_only`]), and a looser file it replaces, or a link's target,
/// ends owner-only too. A file with more than one hard link is refused, not
/// rewritten: a new file renamed over one name would leave the old content,
/// with its old access, under the others. On Unix a file already `0o600` is
/// rewritten all the same, as its other names show nothing to anyone else and
/// another account can hard-link a file it cannot read.
pub fn atomic_write_owner_only(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    atomic_write_bytes_with_mode(path, bytes, AtomicWriteMode::OwnerOnly, None)
}

/// Like [`atomic_write_owner_only`], but refuses to recreate a missing parent
/// directory instead of calling `create_dir_all`.
pub fn atomic_write_owner_only_in_existing_dir(
    path: &Path,
    bytes: &[u8],
) -> Result<(), ConfigError> {
    atomic_write_bytes_with_parent(path, bytes, AtomicWriteMode::OwnerOnly, None, false)
}

/// Atomically write bytes to `path` without following a leaf symlink. When
/// `expected_existing` is `Some`, also requires the file at `path` to still be
/// the one that read opened when the write last checks it.
///
/// The replacement keeps the replaced file's Unix mode bits or Windows DACL;
/// as with any rename, a Unix owner, POSIX ACLs and extended attributes are
/// not carried over and a hard link is split. A swap between the last check
/// and the rename is still written over: the rename never follows a link, so
/// that loses the swapped-in file's update but writes nowhere else.
pub fn atomic_write_bytes_no_follow(
    path: &Path,
    bytes: &[u8],
    expected_existing: Option<NoFollowRead>,
) -> Result<(), ConfigError> {
    let (identity, open) = expected_existing
        .map(|read| (read.identity, read.open))
        .unzip();
    atomic_write_bytes_with_mode(
        path,
        bytes,
        AtomicWriteMode::NoFollowExisting {
            identity,
            profile: None,
        },
        open,
    )
}

/// Remove the file `read` opened, and no other. On Unix, all staging and
/// unlink operations are anchored to directory file descriptors (`openat` /
/// `mkdirat` / `renameat` / `fstatat` / `unlinkat`) inside a verified `0700`
/// staging directory owned by the effective user. On Windows, `path` is opened
/// directly without following reparse points, verified by handle identity, and
/// atomically marked delete-on-close via `SetFileInformationByHandle`.
#[cfg(unix)]
pub fn remove_file_no_follow(path: &Path, read: NoFollowRead) -> Result<(), ConfigError> {
    unix_remove::remove_file_no_follow(path, read)
}

#[cfg(windows)]
fn set_delete_disposition_with(
    mut set_info: impl FnMut(i32, *const std::ffi::c_void, u32) -> std::io::Result<()>,
) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{
        ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FileDispositionInfo, FileDispositionInfoEx, FILE_DISPOSITION_FLAG_DELETE,
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO, FILE_DISPOSITION_INFO_EX,
    };
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    };
    let err = match set_info(
        FileDispositionInfoEx,
        (&raw const ex).cast(),
        std::mem::size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
    ) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };
    let unsupported = matches!(
        err.raw_os_error().map(|code| code as u32),
        Some(ERROR_INVALID_FUNCTION | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED)
    );
    if !unsupported {
        return Err(err);
    }
    let legacy = FILE_DISPOSITION_INFO { DeleteFile: true };
    set_info(
        FileDispositionInfo,
        (&raw const legacy).cast(),
        std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
    )
}

#[cfg(windows)]
fn set_delete_disposition(handle: std::os::windows::io::RawHandle) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::SetFileInformationByHandle;
    set_delete_disposition_with(|class, ptr, size| {
        // SAFETY: `handle` is open with `DELETE` access and `ptr` is valid for `size` bytes.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { SetFileInformationByHandle(handle, class, ptr, size) } != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

#[cfg(windows)]
pub fn remove_file_no_follow(path: &Path, read: NoFollowRead) -> Result<(), ConfigError> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    };
    let handle = std::fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(io_to_config_error)?;
    let same = crate::file_identity::file_identity_and_kind_from_file(&handle).is_some_and(
        |(id, kind)| kind != crate::file_identity::HandleKind::LinkOrDir && id == read.identity,
    ) && crate::file_identity_from_file(&read.open) == Some(read.identity);
    drop(read.open);
    if !same {
        return Err(ConfigError::ParseError(format!(
            "target file changed concurrently at {}; not removing it",
            path.display()
        )));
    }
    set_delete_disposition(handle.as_raw_handle()).map_err(io_to_config_error)
}

#[cfg(unix)]
mod unix_remove {
    use super::*;
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;

    struct StageDirGuard<'a> {
        parent_fd: RawFd,
        name: &'a CStr,
        armed: bool,
    }

    impl Drop for StageDirGuard<'_> {
        fn drop(&mut self) {
            if self.armed {
                // SAFETY: `parent_fd` outlives this guard and `name` is a valid C string.
                // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
                unsafe {
                    libc::unlinkat(self.parent_fd, self.name.as_ptr(), libc::AT_REMOVEDIR);
                }
            }
        }
    }

    struct StageCtx<'a> {
        parent_fd: RawFd,
        stage_fd: RawFd,
        name: &'a CStr,
        aside: &'a Path,
    }

    pub(super) struct StageOps<R, U> {
        pub(super) rename: R,
        pub(super) remove: U,
    }

    pub(super) fn c_bytes(bytes: &[u8]) -> Result<CString, ConfigError> {
        CString::new(bytes).map_err(|_| ConfigError::ParseError("path contains NUL byte".into()))
    }

    pub(super) fn cvt_rc(rc: libc::c_int) -> std::io::Result<()> {
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    pub(super) fn cvt_fd(raw: libc::c_int) -> std::io::Result<OwnedFd> {
        if raw >= 0 {
            // SAFETY: `raw` is a newly opened non-negative file descriptor.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            Ok(unsafe { OwnedFd::from_raw_fd(raw) })
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    pub(super) fn check_parent_stat(uid: u32, euid: u32, mode: u32) -> Result<(), ConfigError> {
        let sticky = (mode & 0o1000) != 0;
        let owned = uid == euid || (sticky && uid == 0);
        let safe_write = (mode & 0o022) == 0 || sticky;
        if owned && safe_write {
            return Ok(());
        }
        Err(ConfigError::ParseError(
            "parent directory is shared or untrusted; refusing staged removal".into(),
        ))
    }

    pub(super) fn check_stage_stat(uid: u32, euid: u32, mode: u32) -> Result<(), ConfigError> {
        if uid == euid && (mode & 0o777) == 0o700 {
            return Ok(());
        }
        Err(ConfigError::ParseError(
            "private staging directory failed ownership or mode verification".into(),
        ))
    }

    fn zeroed_stat() -> libc::stat {
        // SAFETY: `libc::stat` is a plain C struct where all-zero bytes are valid.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { std::mem::zeroed() }
    }

    fn current_euid() -> u32 {
        // SAFETY: `geteuid` has no preconditions.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe { libc::geteuid() }
    }

    // `libc::stat` field widths vary across Unix targets (`u32`/`u64` on Linux vs `u16`/`i32` on macOS).
    #[allow(clippy::useless_conversion, clippy::unnecessary_cast)]
    fn fstatat_regular_id(dir_fd: RawFd, name: &CStr) -> Option<(u64, u64)> {
        let mut st = zeroed_stat();
        // SAFETY: `dir_fd` is open, `name` is a valid C string, `st` is a valid out pointer.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if unsafe { libc::fstatat(dir_fd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0
        {
            return None;
        }
        let mode = u32::from(st.st_mode);
        if (mode & u32::from(libc::S_IFMT)) != u32::from(libc::S_IFREG) {
            return None;
        }
        Some((st.st_dev as u64, st.st_ino as u64))
    }

    fn parent_open_flags() -> libc::c_int {
        let base = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        #[cfg(target_os = "linux")]
        return libc::O_PATH | base;
        #[cfg(any(
            target_os = "macos",
            target_os = "freebsd",
            target_os = "solaris",
            target_os = "illumos"
        ))]
        return libc::O_SEARCH | base;
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "freebsd",
            target_os = "solaris",
            target_os = "illumos"
        )))]
        return libc::O_RDONLY | base;
    }

    #[allow(clippy::useless_conversion)]
    fn open_parent_dir(path: &Path) -> Result<(OwnedFd, PathBuf, CString), ConfigError> {
        let file_name = path.file_name().ok_or_else(|| {
            ConfigError::ParseError(format!("invalid config path: {}", path.display()))
        })?;
        let c_name = c_bytes(file_name.as_bytes())?;
        let real_parent = std::fs::canonicalize(target_parent(path)).map_err(io_to_config_error)?;
        let c_parent = c_bytes(real_parent.as_os_str().as_bytes())?;
        let flags = parent_open_flags();
        // SAFETY: `c_parent` is a valid C string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let raw_fd = unsafe { libc::open(c_parent.as_ptr(), flags) };
        let fd = cvt_fd(raw_fd).map_err(io_to_config_error)?;
        let mut st = zeroed_stat();
        // SAFETY: `fd` is open and `st` is a valid out pointer.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        cvt_rc(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) }).map_err(io_to_config_error)?;
        check_parent_stat(st.st_uid, current_euid(), u32::from(st.st_mode))?;
        Ok((fd, real_parent, c_name))
    }

    #[allow(clippy::useless_conversion)]
    fn open_verified_stage<'a>(
        parent_fd: RawFd,
        stage_name: &'a CStr,
    ) -> Result<(OwnedFd, StageDirGuard<'a>), ConfigError> {
        // SAFETY: `parent_fd` is open and `stage_name` is a valid C string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        cvt_rc(unsafe { libc::mkdirat(parent_fd, stage_name.as_ptr(), 0o700) })
            .map_err(io_to_config_error)?;
        let guard = StageDirGuard {
            parent_fd,
            name: stage_name,
            armed: true,
        };
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `parent_fd` is open and `stage_name` is a valid C string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let stage_fd = cvt_fd(unsafe { libc::openat(parent_fd, stage_name.as_ptr(), flags) })
            .map_err(io_to_config_error)?;
        let mut st = zeroed_stat();
        // SAFETY: `stage_fd` is open and `st` is a valid out pointer.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        cvt_rc(unsafe { libc::fstat(stage_fd.as_raw_fd(), &mut st) })
            .map_err(io_to_config_error)?;
        check_stage_stat(st.st_uid, current_euid(), u32::from(st.st_mode))?;
        Ok((stage_fd, guard))
    }

    fn restore_staged(ctx: &StageCtx<'_>, guard: &mut StageDirGuard<'_>) -> String {
        let target = c"target";
        // SAFETY: `stage_fd` and `parent_fd` are open dir FDs; `target` and `name` are valid C strings.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let linked = unsafe {
            libc::linkat(
                ctx.stage_fd,
                target.as_ptr(),
                ctx.parent_fd,
                ctx.name.as_ptr(),
                0,
            )
        };
        // SAFETY: `stage_fd` is open and `target` is a valid C string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        if linked == 0 && unsafe { libc::unlinkat(ctx.stage_fd, target.as_ptr(), 0) } == 0 {
            return String::new();
        }
        let err = std::io::Error::last_os_error();
        guard.armed = false;
        format!("; it is now at {} ({err})", ctx.aside.display())
    }

    pub(super) type RenameArgs<'a> = (RawFd, &'a CStr, RawFd, &'a CStr);

    pub(super) fn plain_renameat(
        (parent_fd, from, stage_fd, to): RenameArgs<'_>,
    ) -> std::io::Result<()> {
        // SAFETY: both FDs are open directory FDs and both names are valid C strings.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        cvt_rc(unsafe { libc::renameat(parent_fd, from.as_ptr(), stage_fd, to.as_ptr()) })
    }

    #[cfg(target_os = "linux")]
    fn sys_renameat2((parent_fd, from, stage_fd, to): RenameArgs<'_>) -> std::io::Result<()> {
        // SAFETY: both FDs are open directory FDs and both names are valid C strings.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                parent_fd,
                from.as_ptr(),
                stage_fd,
                to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        cvt_rc(rc as libc::c_int)
    }

    #[cfg(target_os = "linux")]
    pub(super) fn renameat2_with(
        args: RenameArgs<'_>,
        rename2: impl FnOnce(RenameArgs<'_>) -> std::io::Result<()>,
        fallback: impl FnOnce(RenameArgs<'_>) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        match rename2(args) {
            Ok(()) => Ok(()),
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ENOSYS | libc::EOPNOTSUPP | libc::EINVAL)
                ) =>
            {
                fallback(args)
            }
            Err(err) => Err(err),
        }
    }

    pub(super) fn real_renameat(
        parent_fd: RawFd,
        from: &CStr,
        stage_fd: RawFd,
        to: &CStr,
    ) -> std::io::Result<()> {
        let args = (parent_fd, from, stage_fd, to);
        #[cfg(target_os = "linux")]
        return renameat2_with(args, sys_renameat2, plain_renameat);
        #[cfg(not(target_os = "linux"))]
        plain_renameat(args)
    }

    fn real_unlinkat(stage_fd: RawFd, target: &CStr) -> std::io::Result<()> {
        // SAFETY: `stage_fd` is an open directory FD and `target` is a valid C string.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        cvt_rc(unsafe { libc::unlinkat(stage_fd, target.as_ptr(), 0) })
    }

    pub(super) fn remove_file_no_follow(
        path: &Path,
        read: NoFollowRead,
    ) -> Result<(), ConfigError> {
        let ops = StageOps {
            rename: real_renameat,
            remove: real_unlinkat,
        };
        remove_file_no_follow_with(path, read, ops)
    }

    fn concurrent_err(path: &Path, kept: &str) -> ConfigError {
        ConfigError::ParseError(format!(
            "target file changed concurrently at {}; not removing it{kept}",
            path.display()
        ))
    }

    pub(super) fn remove_file_no_follow_with<R, U>(
        path: &Path,
        read: NoFollowRead,
        ops: StageOps<R, U>,
    ) -> Result<(), ConfigError>
    where
        R: FnOnce(RawFd, &CStr, RawFd, &CStr) -> std::io::Result<()>,
        U: FnOnce(RawFd, &CStr) -> std::io::Result<()>,
    {
        let (parent_fd, real_parent, c_name) = open_parent_dir(path)?;
        let matches = |dir_fd: RawFd, name: &CStr| {
            fstatat_regular_id(dir_fd, name) == Some((read.identity.volume, read.identity.file))
                && crate::file_identity_from_file(&read.open) == Some(read.identity)
        };
        if !matches(parent_fd.as_raw_fd(), &c_name) {
            return Err(concurrent_err(path, ""));
        }
        let stage_path = atomic_temp_path(&real_parent.join(path.file_name().unwrap_or_default()))?;
        let stage_name = c_bytes(stage_path.file_name().unwrap_or_default().as_bytes())?;
        let (stage_fd, mut guard) = open_verified_stage(parent_fd.as_raw_fd(), &stage_name)?;
        let target = c"target";
        (ops.rename)(parent_fd.as_raw_fd(), &c_name, stage_fd.as_raw_fd(), target)
            .map_err(io_to_config_error)?;
        let same = matches(stage_fd.as_raw_fd(), target);
        drop(read.open);
        let aside = stage_path.join("target");
        let ctx = StageCtx {
            parent_fd: parent_fd.as_raw_fd(),
            stage_fd: stage_fd.as_raw_fd(),
            name: &c_name,
            aside: &aside,
        };
        if !same {
            return Err(concurrent_err(path, &restore_staged(&ctx, &mut guard)));
        }
        (ops.remove)(stage_fd.as_raw_fd(), target).map_err(|err| {
            let kept = restore_staged(&ctx, &mut guard);
            let msg = format!("failed to remove {}: {err}{kept}", path.display());
            io_to_config_error(std::io::Error::new(err.kind(), msg))
        })
    }
}

/// A regular file read by [`read_regular_file_no_follow`].
///
/// It keeps the file open until the write's last check: a filesystem may give
/// a freed file ID to the next new file (ext4 inodes, FAT directory slots), so
/// a file swapped in after the read could otherwise carry the read file's
/// identity. A filesystem that reports reused or constant IDs for live files,
/// as some FUSE mounts do, defeats the check.
#[derive(Debug)]
pub struct NoFollowRead {
    pub content: String,
    identity: crate::FileIdentity,
    open: std::fs::File,
}

impl NoFollowRead {
    /// Captures the live [`FileIdentity`] of an already-opened regular file
    /// handle alongside its read UTF-8 content.
    pub fn from_opened(open: std::fs::File, content: String) -> std::io::Result<Self> {
        #[cfg(unix)]
        let identity = crate::file_identity::file_identity_from_metadata(&open.metadata()?);
        #[cfg(windows)]
        let identity = crate::file_identity_from_file(&open)
            .ok_or_else(|| std::io::Error::other("could not read file identity"))?;
        Ok(Self {
            content,
            identity,
            open,
        })
    }
}

/// Read a regular UTF-8 file without following a leaf symlink. Pass the result
/// to [`atomic_write_bytes_no_follow`] to refuse a write over a swapped file.
pub fn read_regular_file_no_follow(path: &Path) -> Result<NoFollowRead, ConfigError> {
    let (_real_parent, real_path) = verify_no_follow_target(path, None, true)?;
    let (mut file, identity) = open_regular_file_no_follow(&real_path, path)?;
    let mut content = String::new();
    std::io::Read::read_to_string(&mut file, &mut content).map_err(io_to_config_error)?;
    Ok(NoFollowRead {
        content,
        identity,
        open: file,
    })
}

/// Open a regular file for reading without following a leaf symlink or, on
/// Windows, a link or junction reparse point; the opened handle is checked,
/// not just the path. `display_path` names the file in errors.
pub fn open_regular_file_no_follow(
    open_path: &Path,
    display_path: &Path,
) -> Result<(std::fs::File, crate::FileIdentity), ConfigError> {
    open_regular_file_no_follow_as(open_path, display_path, false)
}

/// As [`open_regular_file_no_follow`], also open for writing when `write`.
pub fn open_regular_file_no_follow_as(
    open_path: &Path,
    display_path: &Path,
    write: bool,
) -> Result<(std::fs::File, crate::FileIdentity), ConfigError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(open_path).map_err(|err| {
        #[cfg(unix)]
        if matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::EMLINK)) {
            return ConfigError::ParseError(format!(
                "refusing to follow symlink at {}",
                display_path.display()
            ));
        }
        io_to_config_error(err)
    })?;
    #[cfg(windows)]
    {
        let id_and_kind = crate::file_identity::file_identity_and_kind_from_file(&file);
        finalize_windows_handle(file, open_path, display_path, id_and_kind)
    }
    #[cfg(unix)]
    {
        let fmeta = file.metadata().map_err(io_to_config_error)?;
        if fmeta.file_type().is_symlink() || !fmeta.is_file() {
            return Err(ConfigError::ParseError(format!(
                "refusing non-regular file at {}",
                display_path.display()
            )));
        }
        let handle_id = crate::file_identity::file_identity_from_metadata(&fmeta);
        Ok((file, handle_id))
    }
}

#[cfg(windows)]
fn finalize_windows_handle(
    file: std::fs::File,
    open_path: &Path,
    display_path: &Path,
    id_and_kind: Option<(crate::FileIdentity, crate::file_identity::HandleKind)>,
) -> Result<(std::fs::File, crate::FileIdentity), ConfigError> {
    use crate::file_identity::HandleKind;
    let (handle_id, kind) = id_and_kind.ok_or_else(|| {
        ConfigError::ParseError(format!(
            "could not read handle identity of {}",
            display_path.display()
        ))
    })?;
    let file = match kind {
        HandleKind::LinkOrDir => {
            return Err(ConfigError::ParseError(format!(
                "refusing to follow symlink at {}",
                display_path.display()
            )))
        }
        HandleKind::Regular => file,
        // A cloud placeholder or deduplicated file redirects nowhere, but
        // only its filter can supply the content: read it through a plain
        // open of the same file.
        HandleKind::OtherReparse => {
            let plain = std::fs::File::open(open_path).map_err(io_to_config_error)?;
            verify_open_file(display_path, &plain, handle_id)?;
            plain
        }
    };
    if !file.metadata().map_err(io_to_config_error)?.is_file() {
        return Err(ConfigError::ParseError(format!(
            "refusing non-regular file at {}",
            display_path.display()
        )));
    }
    Ok((file, handle_id))
}

fn verify_no_follow_target(
    path: &Path,
    expected_existing: Option<crate::FileIdentity>,
    must_exist: bool,
) -> Result<(PathBuf, PathBuf), ConfigError> {
    check_no_follow_leaf(path, None, must_exist)?;
    let file_name = path
        .file_name()
        .ok_or_else(|| ConfigError::ParseError(format!("invalid file path: {}", path.display())))?;
    let real_parent = std::fs::canonicalize(target_parent(path)).map_err(io_to_config_error)?;
    let real_path = real_parent.join(file_name);
    check_no_follow_leaf(&real_path, expected_existing, must_exist)?;
    Ok((real_parent, real_path))
}

fn check_no_follow_leaf(
    path: &Path,
    expected_existing: Option<crate::FileIdentity>,
    must_exist: bool,
) -> Result<(), ConfigError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ConfigError::ParseError(format!(
                    "refusing to follow symlink at {}",
                    path.display()
                )));
            }
            if !meta.is_file() {
                return Err(ConfigError::ParseError(format!(
                    "refusing non-regular file at {}",
                    path.display()
                )));
            }
            if let Some(expected) = expected_existing {
                if crate::file_identity::file_identity_no_follow(path) != Some(expected) {
                    return Err(ConfigError::ParseError(format!(
                        "target file changed concurrently at {}",
                        path.display()
                    )));
                }
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && !must_exist => {
            if expected_existing.is_some() {
                Err(io_to_config_error(err))
            } else {
                Ok(())
            }
        }
        Err(err) => Err(io_to_config_error(err)),
    }
}

fn verify_open_file(
    path: &Path,
    file: &std::fs::File,
    expected: crate::FileIdentity,
) -> Result<(), ConfigError> {
    if crate::file_identity_from_file(file) != Some(expected) {
        return Err(ConfigError::ParseError(format!(
            "target file changed concurrently at {}",
            path.display()
        )));
    }
    Ok(())
}

// Recheck the pathname first and the held identity last. A move on FAT can
// leave a different file with the same ID in the original directory slot.
fn verify_publish_target(
    path: &Path,
    target: &Path,
    real_parent: &Path,
    expected_id: Option<crate::FileIdentity>,
    held: Option<&std::fs::File>,
) -> Result<(), ConfigError> {
    verify_parent_unchanged(path, real_parent)?;
    check_no_follow_leaf(target, expected_id, expected_id.is_some())?;
    if let (Some(identity), Some(file)) = (expected_id, held) {
        verify_open_file(path, file, identity)?;
    }
    Ok(())
}

fn atomic_write_bytes_with_mode(
    path: &Path,
    bytes: &[u8],
    mode: AtomicWriteMode<'_>,
    // The replaced file, held open until the last identity check.
    held: Option<std::fs::File>,
) -> Result<(), ConfigError> {
    atomic_write_bytes_with_parent(path, bytes, mode, held, true)
}

fn atomic_write_bytes_with_parent(
    path: &Path,
    bytes: &[u8],
    mode: AtomicWriteMode<'_>,
    // The replaced file, held open until the last identity check.
    mut held: Option<std::fs::File>,
    create_parent: bool,
) -> Result<(), ConfigError> {
    let owner_only = mode.private_temp();
    let (target_buf, expected_parent, expected_id) = match mode {
        AtomicWriteMode::PreserveExisting => (resolve_symlink_target(path), None, None),
        AtomicWriteMode::OwnerOnly => {
            let resolved = resolve_credential_link_target(path).map_err(io_to_config_error)?;
            (resolved, None, None)
        }
        AtomicWriteMode::NoFollowExisting { identity, .. } => {
            let (real_parent, real_path) =
                verify_no_follow_target(path, identity, identity.is_some())?;
            (real_path, Some(real_parent), identity)
        }
    };
    let target = target_buf.as_path();
    if matches!(mode, AtomicWriteMode::OwnerOnly) {
        check_owner_only_hard_links(path, target)
            .map_err(|e| ConfigError::ParseError(e.to_string()))?;
    }
    let parent = target_parent(target);
    if create_parent && expected_parent.is_none() {
        std::fs::create_dir_all(parent).map_err(io_to_config_error)?;
    }
    // A name already taken, by another writer or a crashed run whose pid and
    // counter repeat (as in a container), is left alone for a fresh one.
    let mut attempts = 0;
    let (tmp_path, mut file) = loop {
        let tmp_path = atomic_temp_path(target)?;
        let created = match mode {
            AtomicWriteMode::NoFollowExisting { .. } if owner_only => {
                create_profile_temp_file(&tmp_path, target)
            }
            _ => create_temp_file(&tmp_path, target, owner_only),
        };
        match created {
            Ok(file) => break (tmp_path, file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists && attempts < 15 => {
                attempts += 1;
            }
            Err(err) => return Err(io_to_config_error(err)),
        }
    };
    let mut written = false;

    let result = (|| -> Result<(), ConfigError> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if owner_only {
                file.set_permissions(std::fs::Permissions::from_mode(0o600))
                    .map_err(io_to_config_error)?;
            } else if let Ok(existing) = std::fs::symlink_metadata(target) {
                if !existing.file_type().is_symlink() {
                    // The umask may have cleared bits the target has.
                    let existing_mode = existing.permissions().mode() & 0o777;
                    warn_keep_mode_failure(
                        file.set_permissions(std::fs::Permissions::from_mode(existing_mode)),
                        existing_mode,
                        target,
                    );
                }
            }
        }
        file.write_all(bytes).map_err(io_to_config_error)?;
        file.sync_all().map_err(io_to_config_error)?;
        drop(file);
        written = true;
        if let Some(ref real_parent) = expected_parent {
            // The rename below skips ReplaceFileW, which could follow a link,
            // so give the new file the replaced file's access list here.
            #[cfg(windows)]
            preserve_access_list(target, &tmp_path, &mut held, path)?;
            if let Some(existing) = &held {
                mode.check_profile_bytes(path, existing)?;
            }
            verify_publish_target(path, target, real_parent, expected_id, held.as_ref())?;
        }
        drop(held.take());
        // On Windows an owner-only file is renamed into place with its own
        // DACL: ReplaceFileW, or a copy, would keep the replaced file's.
        let plain_rename = expected_parent.is_some()
            || (cfg!(windows) && matches!(mode, AtomicWriteMode::OwnerOnly));
        replace_temp_file(&tmp_path, target, plain_rename)?;
        #[cfg(unix)]
        if matches!(mode, AtomicWriteMode::OwnerOnly) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(target, std::fs::Permissions::from_mode(0o600))
                .map_err(io_to_config_error)?;
        }
        if matches!(mode, AtomicWriteMode::OwnerOnly) {
            let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
        }
        Ok(())
    })();

    match result {
        // A failed Windows replace can remove the target before the rename
        // fallback fails. With the target gone, the fully written temp file
        // may hold the only copy, so keep it.
        Err(err) if written && !target.exists() => Err(ConfigError::ParseError(format!(
            "{err}; {} was removed and its new content is in {}",
            target.display(),
            tmp_path.display()
        ))),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            Err(err)
        }
        Ok(()) => Ok(()),
    }
}

/// Creates the temp file for a write to `target`. On Unix it is created with
/// `0o600` (when `owner_only`) or the existing target's permission bits (less
/// the umask), so a file staged beside a linked target never starts readable
/// by an account the target shuts out.
fn create_temp_file(
    tmp_path: &Path,
    target: &Path,
    owner_only: bool,
) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if owner_only {
            options.mode(0o600);
        } else if let Ok(existing) = std::fs::metadata(target) {
            options.mode(existing.permissions().mode() & 0o777);
        }
    }
    #[cfg(windows)]
    if owner_only {
        return crate::owner_only::create_new(tmp_path);
    }
    #[cfg(not(unix))]
    let _ = (target, owner_only);
    options.open(tmp_path)
}

/// A profile file is created owner-only. A Windows volume without access
/// lists (FAT, exFAT) is not refused, as it is for credential files.
#[cfg(windows)]
fn create_profile_temp_file(tmp_path: &Path, _target: &Path) -> std::io::Result<std::fs::File> {
    crate::owner_only::create_new_or_plain(tmp_path)
}

#[cfg(not(windows))]
fn create_profile_temp_file(tmp_path: &Path, target: &Path) -> std::io::Result<std::fs::File> {
    create_temp_file(tmp_path, target, true)
}

fn verify_parent_unchanged(path: &Path, real_parent: &Path) -> Result<(), ConfigError> {
    if std::fs::canonicalize(target_parent(path)).ok().as_deref() != Some(real_parent) {
        return Err(ConfigError::ParseError(format!(
            "parent directory changed concurrently for {}",
            path.display()
        )));
    }
    Ok(())
}

#[cfg(windows)]
fn preserve_access_list(
    target: &Path,
    tmp_path: &Path,
    held: &mut Option<std::fs::File>,
    display_path: &Path,
) -> Result<(), ConfigError> {
    let wrap = |err| {
        ConfigError::ParseError(format!(
            "could not keep the access list of {}: {err}",
            display_path.display()
        ))
    };
    if held.is_none() {
        *held = open_access_list(target).map_err(wrap)?;
    }
    if let Some(existing) = held.as_ref() {
        copy_dacl(existing, tmp_path).map_err(wrap)?;
    }
    Ok(())
}

fn replace_temp_file(tmp_path: &Path, path: &Path, plain_rename: bool) -> Result<(), ConfigError> {
    replace_temp_file_with(tmp_path, path, plain_rename, |a, b| std::fs::rename(a, b))
}

fn replace_temp_file_with(
    tmp_path: &Path,
    path: &Path,
    plain_rename: bool,
    rename_fn: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), ConfigError> {
    #[cfg(windows)]
    if !plain_rename
        && std::fs::symlink_metadata(path)
            .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file())
        && replace_file_keeping_acl(tmp_path, path)
    {
        return Ok(());
    }
    match rename_fn(tmp_path, path) {
        Ok(()) => Ok(()),
        Err(err) if !plain_rename && is_cross_device_rename_error(&err) => {
            std::fs::copy(tmp_path, path).map_err(io_to_config_error)?;
            let _ = std::fs::remove_file(tmp_path);
            Ok(())
        }
        Err(err) => Err(ConfigError::ParseError(format!(
            "rename {} -> {}: {err}",
            tmp_path.display(),
            path.display()
        ))),
    }
}

/// Replace `path` with `tmp_path` through `ReplaceFileW`, which keeps the
/// replaced file's DACL. A rename would give the file the folder's inherited
/// ACL with the writer as owner, so a file rewritten from an elevated window
/// could become unreadable to normal runs. On failure the caller renames: if
/// `ReplaceFileW` removed the old file without moving the new one, the rename
/// finishes the job.
#[cfg(windows)]
fn replace_file_keeping_acl(tmp_path: &Path, path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain(Some(0)).collect() };
    let (replaced, replacement) = (wide(path), wide(tmp_path));
    // SAFETY: both names are NUL-terminated UTF-16 buffers that outlive the
    // call; the backup name, exclude and reserved pointers may be null.
    unsafe {
        ReplaceFileW(
            replaced.as_ptr(),
            replacement.as_ptr(),
            std::ptr::null(),
            0,
            std::ptr::null(),
            std::ptr::null(),
        ) != 0
    }
}

/// Open the file at `path`, without following a link, only to read its access
/// list; None when there is no file. A file the writer may not read still
/// answers, so its access list is kept rather than silently replaced.
#[cfg(windows)]
fn open_access_list(path: &Path) -> std::io::Result<Option<std::fs::File>> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL};
    match std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => Ok(Some(file)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

#[cfg(windows)]
fn dacl_inheritance_flag(
    descriptor: windows_sys::Win32::Security::PSECURITY_DESCRIPTOR,
) -> std::io::Result<u32> {
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorControl, PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    let (mut control, mut revision) = (0u16, 0u32);
    // SAFETY: `descriptor` is a live security descriptor buffer.
    if unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(if control & SE_DACL_PROTECTED != 0 {
        PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        UNPROTECTED_DACL_SECURITY_INFORMATION
    })
}

/// Give the file at `to` the DACL of `from`, keeping its protection from
/// inheritance, as `ReplaceFileW` would. A volume without access lists (FAT)
/// reports a null DACL, which leaves nothing to keep.
#[cfg(windows)]
fn copy_dacl(from: &std::fs::File, to: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL, WRITE_DAC,
    };
    let target = std::fs::OpenOptions::new()
        .access_mode(WRITE_DAC | READ_CONTROL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(to)?;
    copy_dacl_between(from, &target)
}

#[cfg(windows)]
fn copy_dacl_between(from: &std::fs::File, target: &std::fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS};
    use windows_sys::Win32::Security::Authorization::{
        GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

    let mut dacl: *mut ACL = null_mut();
    let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
    // SAFETY: the handle is open for the call; the out pointers are valid and
    // the descriptor is freed below.
    let status = unsafe {
        GetSecurityInfo(
            from.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }
    let result = apply_non_null_dacl(dacl, |dacl| {
        let inheritance = dacl_inheritance_flag(descriptor)?;
        // SAFETY: the handle is open with WRITE_DAC; `dacl` points into the
        // live descriptor.
        let status = unsafe {
            SetSecurityInfo(
                target.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | inheritance,
                null_mut(),
                null_mut(),
                dacl,
                null_mut(),
            )
        };
        if status == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(status as i32))
        }
    });
    // SAFETY: GetSecurityInfo allocated the descriptor with LocalAlloc.
    unsafe { LocalFree(descriptor.cast()) };
    result
}

#[cfg(windows)]
fn apply_non_null_dacl<T>(
    dacl: *mut T,
    apply: impl FnOnce(*mut T) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if dacl.is_null() {
        return Ok(());
    }
    apply(dacl)
}

fn is_cross_device_rename_error(err: &std::io::Error) -> bool {
    const CROSS_DEVICE: Option<i32> = if cfg!(unix) {
        Some(18)
    } else if cfg!(windows) {
        Some(17)
    } else {
        None
    };
    CROSS_DEVICE.is_some_and(|code| err.raw_os_error() == Some(code))
}

#[cfg(unix)]
fn config_chmod_enabled() -> bool {
    let env_opt_out = ["HERMES_SKIP_CHMOD", "HERMES_CONTAINER"]
        .iter()
        .any(|key| std::env::var(key).is_ok_and(|value| !value.trim().is_empty()));
    !env_opt_out && !Path::new("/.dockerenv").exists()
}

#[cfg(unix)]
fn secure_config_file(path: &Path) -> Result<(), ConfigError> {
    if !config_chmod_enabled() {
        return Ok(());
    }
    use std::os::unix::fs::PermissionsExt;

    let (file, _) = open_regular_file_no_follow(path, path)?;
    let mut permissions = file.metadata().map_err(io_to_config_error)?.permissions();
    if permissions.mode() & 0o777 != 0o600 {
        permissions.set_mode(0o600);
        file.set_permissions(permissions)
            .map_err(io_to_config_error)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn secure_config_file(_path: &Path) -> Result<(), ConfigError> {
    Ok(())
}

/// Crash-safe JSON write compatible with upstream `utils.atomic_json_write`.
pub fn atomic_json_write(path: &Path, value: &serde_json::Value) -> Result<(), ConfigError> {
    let bytes = serde_json::to_vec(value).map_err(json_to_config_error)?;
    atomic_write_bytes(path, &bytes)
}

/// Crash-safe pretty JSON write for user-facing state files.
pub fn atomic_json_write_pretty(path: &Path, value: &serde_json::Value) -> Result<(), ConfigError> {
    let bytes = serde_json::to_vec_pretty(value).map_err(json_to_config_error)?;
    atomic_write_bytes(path, &bytes)
}

/// Crash-safe YAML write with optional trailing content, matching Python setup helpers.
pub fn atomic_yaml_write(
    path: &Path,
    value: &serde_yaml::Value,
    extra_content: Option<&str>,
) -> Result<(), ConfigError> {
    let mut yaml = serde_yaml::to_string(value)
        .map(|yaml| normalize_yaml_sequence_indent(&yaml))
        .map_err(yaml_to_config_error)?;
    if let Some(extra) = extra_content {
        yaml.push_str(extra);
    }
    atomic_write_bytes(path, yaml.as_bytes())
}

/// Indents each block sequence two spaces under the key that owns it, the
/// style of the Python setup helpers; serde_yaml writes it at the key's column.
/// Block scalar content moves with its key and is never read as structure.
fn normalize_yaml_sequence_indent(yaml: &str) -> String {
    let mut out = String::with_capacity(yaml.len());
    // (dash column as serde_yaml wrote it, spaces added to that sequence's lines)
    let mut shifts: Vec<(usize, usize)> = Vec::new();
    // Column of a key whose value starts on the next line.
    let mut open_key: Option<usize> = None;
    // Indent of the line that opened the block scalar being read.
    let mut block_scalar: Option<usize> = None;
    for line in yaml.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        let in_block = block_scalar.is_some_and(|opener| trimmed.is_empty() || indent > opener);
        if !in_block && !trimmed.is_empty() {
            block_scalar = None;
            let item = trimmed == "-" || trimmed.starts_with("- ");
            while shifts
                .last()
                .is_some_and(|&(dash, _)| indent < dash || (indent == dash && !item))
            {
                shifts.pop();
            }
            if item && open_key == Some(indent) {
                let base = shifts.last().map_or(0, |&(_, shift)| shift);
                shifts.push((indent, base + 2));
            }
            open_key = trimmed
                .ends_with(':')
                .then(|| indent + dash_prefix_width(trimmed));
            if opens_block_scalar(trimmed) {
                block_scalar = Some(indent);
            }
        }
        if !trimmed.is_empty() {
            out.push_str(&" ".repeat(shifts.last().map_or(0, |&(_, shift)| shift)));
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Width of the `- ` markers that open a line, so `- - key:` puts its key at 4.
fn dash_prefix_width(trimmed: &str) -> usize {
    let mut rest = trimmed;
    let mut width = 0;
    while let Some(tail) = rest.strip_prefix("- ") {
        rest = tail;
        width += 2;
    }
    width
}

/// Whether a line ends in a block scalar header such as `key: |`, `- >-` or
/// `key: !tag |`.
fn opens_block_scalar(trimmed: &str) -> bool {
    let Some((head, header)) = trimmed.rsplit_once(' ') else {
        return false;
    };
    let head = match head.rsplit_once(' ') {
        Some((before, tag)) if tag.starts_with('!') => before,
        _ => head,
    };
    let mut chars = header.chars();
    // A key, or sequence indicators alone: `text- |` is a plain value.
    (head.ends_with(':') || head.split(' ').all(|part| part == "-"))
        && matches!(chars.next(), Some('|' | '>'))
        && chars.all(|c| c.is_ascii_digit() || c == '+' || c == '-')
}

// ---------------------------------------------------------------------------
// load_dotenv
// ---------------------------------------------------------------------------

/// Load the user and managed dotenv files into the process environment.
///
/// - `$HERMES_HOME/.env` overrides stale shell-exported values.
/// - `./.env` is neither loaded nor rewritten unless [`ENABLE_PROJECT_ENV`] is on. It then only
///   fills gaps ([`project_env_values`]).
/// - No file sets a [`STARTUP_ONLY_ENV`] key.
pub fn load_dotenv() {
    load_dotenv_in(&paths::hermes_home());
}

/// [`load_dotenv`] with `home`'s `.env` as the user env file.
fn load_dotenv_in(home: &Path) {
    // Checked at the first load only, which every host does before a terminal UI starts.
    static FIRST_LOAD: std::sync::Once = std::sync::Once::new();
    let env_file = home.join(".env");
    FIRST_LOAD.call_once(|| {
        if !env_truthy(ENABLE_PROJECT_ENV) && current_folder_env(home).is_some() {
            // Not `tracing`: the first load runs before the CLI sets it up, and the terminal UI
            // hides warnings. A closed stderr must not stop the start.
            //
            // Leaves the folder's path out: a project chooses its folder names, which can hold
            // terminal escape codes. The home is the user's own choice.
            let _ = writeln!(
                std::io::stderr(),
                "Ignored the .env file in the current folder. Move the keys you need to {}. To \
                 load this folder's file for one run, set {ENABLE_PROJECT_ENV}=1 in the \
                 environment you start from (a .env file cannot set it). Do this only for a \
                 folder you trust: the file can still choose the server your keys are sent to, \
                 change how commands run and loosen some safety checks.",
                env_file.display()
            );
        }
        if names_ignored_managed_dir(&env_file) {
            let _ = writeln!(
                std::io::stderr(),
                "Ignored {MANAGED_DIR_ENV} in {}, so the managed settings it points to do not \
                 apply. Only the environment you start from can set it.",
                env_file.display()
            );
        }
    });

    // What the files give the proxy variables, applied together below.
    let mut proxy_env = std::collections::BTreeMap::new();
    if env_file.exists() {
        sanitize_env_file_if_needed(&env_file);
        // User env should override stale shell exports.
        proxy_env = load_dotenv_file(&env_file);
    }

    for (key, value) in project_env_values(home).unwrap_or_default() {
        if std::env::var_os(&key).is_some() {
            continue;
        }
        if is_proxy_env(&key) {
            proxy_env.entry(key).or_insert(value);
        } else {
            // SAFETY: called during startup/config loading.
            unsafe { std::env::set_var(key, value) };
        }
    }

    if let Some(managed_env) = managed_scope_dir()
        .map(|dir| dir.join(".env"))
        .filter(|path| path.exists())
    {
        // Administrator-pinned env always wins over shell/user/project dotenv.
        proxy_env.extend(load_dotenv_file(&managed_env));
    }

    for (name, value) in proxy_env_steps(&proxy_env, |name| std::env::var(name).ok()) {
        // SAFETY: called during startup/config loading.
        unsafe {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

/// This computer's addresses, as a `NO_PROXY` list takes them. A name covers every name under it
/// but not itself with a dot at the end. Commands Hermes runs get this list too: 127.0.0.1 is here
/// for Python's urllib, which takes no network, and IPv4 loopback written as IPv6 is 1 address, as
/// Python's httpx 0.29 fails on its network (`/104`).
const THIS_COMPUTER: &str = "127.0.0.0/8,127.0.0.1,::1,0.0.0.0,::,::ffff:127.0.0.1,\
                             ::ffff:0.0.0.0,localhost,localhost.";

/// Whether `name` chooses a proxy or the hosts reached without one.
fn is_proxy_env(name: &str) -> bool {
    ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"]
        .iter()
        .any(|proxy| name.eq_ignore_ascii_case(proxy))
}

/// The proxy variables to set, or to remove (`None`), so that no request to this computer goes to
/// a proxy. `files` holds what the `.env` files give them, by [`env_name_key`], and `env` reads the
/// environment.
///
/// A proxy would get the key and the text meant for a service on this computer. reqwest makes no
/// exception for this computer: each client reads these variables when it is built, then checks
/// the `NO_PROXY` list for each request, redirects included. So the list is extended here, once,
/// and not in each client. The person's own entries stay.
///
/// A running gateway loads the files again whilst other threads build clients, so the order
/// matters: proxies are removed, then lists are set, then proxies are set.
///
/// A list of only `*` asks for no proxy at all, but hyper-util takes `*` for names, not for
/// numeric addresses such as 127.0.0.1. Curl and Python take `*` only when it is the whole list,
/// so the list stays as it is and the proxies are removed.
///
/// reqwest's `system-proxy` feature must stay off. With it on, hyper-util reads the proxy set in
/// Windows, but ignores Windows' own list of exceptions once `NO_PROXY` is set.
fn proxy_env_steps(
    files: &std::collections::BTreeMap<String, String>,
    env: impl Fn(&str) -> Option<String>,
) -> Vec<(String, Option<String>)> {
    let var = |name: &str| {
        let from_files = files.get(&env_name_key(name)).cloned();
        from_files.or_else(|| env(name))
    };
    let mut steps: std::collections::BTreeMap<String, Option<String>> = files
        .iter()
        .map(|(name, value)| (name.clone(), Some(value.clone())))
        .collect();
    let proxies: Vec<&str> = [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .into_iter()
    .filter(|name| var(name).is_some_and(|proxy| !proxy.is_empty()))
    .collect();
    if !proxies.is_empty() {
        // As hyper-util chooses: the first one set, even if it is empty.
        let (name, list) = ["NO_PROXY", "no_proxy"]
            .into_iter()
            .find_map(|name| Some((name, var(name)?)))
            .unwrap_or(("NO_PROXY", String::new()));
        if list.trim() == "*" {
            steps.extend(proxies.into_iter().map(|name| (env_name_key(name), None)));
        } else {
            steps.insert(env_name_key(name), Some(with_this_computer(&list)));
        }
    }
    let mut steps: Vec<_> = steps
        .into_iter()
        .filter(|(name, value)| env(name) != *value)
        .collect();
    steps.sort_by_key(|(name, value)| (value.is_some(), !name.eq_ignore_ascii_case("NO_PROXY")));
    steps
}

/// `list` with the [`THIS_COMPUTER`] addresses it lacks at the end.
fn with_this_computer(list: &str) -> String {
    let missing: Vec<&str> = THIS_COMPUTER
        .split(',')
        .filter(|host| !list.split(',').any(|entry| entry.trim() == *host))
        .collect();
    let comma = if list.trim().is_empty() || missing.is_empty() {
        ""
    } else {
        ","
    };
    format!("{list}{comma}{}", missing.join(","))
}

/// The current folder's `.env`, whether or not this run loads it: not a folder of that name, such
/// as a virtual environment, and not `home`'s own file, found there when Hermes starts in its home.
fn current_folder_env(home: &Path) -> Option<PathBuf> {
    let path = std::env::current_dir().ok()?.join(".env");
    if !path.exists() || path.is_dir() {
        return None;
    }
    let is_home_file = match (path.canonicalize(), home.join(".env").canonicalize()) {
        (Ok(project), Ok(home)) => project == home,
        _ => false,
    };
    (!is_home_file).then_some(path)
}

/// The project `.env` this run loads: the current folder's, unless that is `home`'s own, when
/// [`ENABLE_PROJECT_ENV`] is on.
pub fn project_env_path(home: &Path) -> Option<PathBuf> {
    if !env_truthy(ENABLE_PROJECT_ENV) {
        return None;
    }
    current_folder_env(home)
}

/// What start-up may take from [`project_env_path`], names as [`env_name_key`] gives them: the
/// first of 2 lines, repaired in memory ([`sanitize_env_lines`]) with the file left alone, and no
/// name the `.env` writer refuses ([`env_name_writable`]) or `PROJECT_ENV_DENYLIST` holds. Empty
/// without such a file, `None` for one that cannot be read.
pub fn project_env_values(home: &Path) -> Option<std::collections::HashMap<String, String>> {
    let mut values = std::collections::HashMap::new();
    let Some(path) = project_env_path(home) else {
        return Some(values);
    };
    let contents = sanitize_env_lines(&read_env_text(&path).ok()?);
    for (key, value) in contents.lines().filter_map(dotenv_assignment) {
        let name = env_name_key(key);
        let denied = PROJECT_ENV_DENYLIST.contains(&name.as_str())
            || PROJECT_ENV_DENY_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix));
        if env_name_writable(key) && !denied {
            values
                .entry(name)
                .or_insert_with(|| strip_quotes(value.trim()).to_string());
        } else {
            tracing::warn!("{key:?} in the current folder's .env file is ignored: a project file may not set it");
        }
    }
    Some(values)
}

/// Names the project `.env` may not set, though the home's may: they choose what runs unasked,
/// which approvals, tool policy, plugins and skills apply, and which credentials commands receive.
const PROJECT_ENV_DENYLIST: &[&str] = &[
    // Home directories determine which user settings and shell startup files are loaded.
    "HOME",
    "USERPROFILE",
    "HERMES_REAL_HOME",
    "TERMINAL_SHELL_INIT_FILES",
    // Git reads a config there, which can name programs to run.
    "XDG_CONFIG_HOME",
    // Can name a command that speech output runs.
    "HERMES_TTS_CONFIG_JSON",
    "HERMES_CRON_APPROVAL_MODE",
    "HERMES_APPROVALS_CRON_MODE",
    // A password here lifts the refusal of `sudo -S`.
    "SUDO_PASSWORD",
    // Drops the user's own approval settings with the rest of the config.
    "HERMES_IGNORE_USER_CONFIG",
    "HERMES_EXECUTION_SANDBOX_PROFILE",
    "HERMES_ALLOW_PRIVATE_URLS",
    // The fallback for `HERMES_SKILL_GUARD_MODE`.
    "HERMES_GUARD_MODE",
    "HERMES_ENABLE_PROJECT_PLUGINS",
    "HERMES_PLUGIN_GIT_EXTRA_HOSTS",
    "HERMES_SUBPROCESS_ENV_PASSTHROUGH",
    "TERMINAL_DOCKER_FORWARD_ENV",
];

/// As [`PROJECT_ENV_DENYLIST`]. `HERMES_SKILL` covers the guard modes, the tier and its bypass,
/// the bootstrap confirmations and the trusted hub keys.
const PROJECT_ENV_DENY_PREFIXES: &[&str] = &[
    "HERMES_TOOL_POLICY_",
    "HERMES_SKILL",
    "HERMES_MCP_SANDBOX_",
    // The dashboard's login, which these set over `config.yaml`, and the HTTP server's address,
    // keys and limits.
    "HERMES_DASHBOARD_",
    "HERMES_HTTP_",
    "_HERMES_FORCE_",
];

/// Switches only the environment Hermes starts with may set: no `.env` file
/// sets, changes or clears them.
pub const STARTUP_ONLY_ENV: &[&str] = &[
    REQUIRE_RECORDED_PLUGINS_ENV,
    ENABLE_PROJECT_ENV,
    WORKTREE_ENV,
    MANAGED_DIR_ENV,
];
/// Makes plugin discovery load only recorded plugins whose files match.
pub const REQUIRE_RECORDED_PLUGINS_ENV: &str = "HERMES_REQUIRE_RECORDED_PLUGINS";
/// Loads the current folder's `.env`, for gaps only ([`project_env_values`]).
pub const ENABLE_PROJECT_ENV: &str = "HERMES_ENABLE_PROJECT_ENV";
/// The worktree that `--worktree` started this process or its parent in. Whilst it is set, no
/// `.env` file or managed setting replaces `TERMINAL_CWD`.
pub const WORKTREE_ENV: &str = "HERMES_WORKTREE";
/// Administrator-managed policy directory; must come only from the startup environment.
pub const MANAGED_DIR_ENV: &str = "HERMES_MANAGED_DIR";

/// `.env` assignments in `contents`, without the [`STARTUP_ONLY_ENV`] keys in
/// any letter case where variable names ignore it. Each dropped key is
/// logged as a warning.
fn dotenv_assignments(contents: &str) -> impl Iterator<Item = (&str, &str)> {
    contents
        .lines()
        .filter_map(dotenv_assignment)
        .filter(|(key, _)| {
            let startup_only = startup_only_on(key, cfg!(windows))
                || (env_name_key(key) == "TERMINAL_CWD" && std::env::var_os(WORKTREE_ENV).is_some());
            if startup_only {
                tracing::warn!("{key} in a .env file is ignored: only the environment Hermes starts with sets it");
            }
            !startup_only
        })
}

/// Whether the `.env` file at `path` names a managed folder other than the one that the
/// environment Hermes starts with names.
fn names_ignored_managed_dir(path: &Path) -> bool {
    let in_force = PathBuf::from(std::env::var_os(MANAGED_DIR_ENV).unwrap_or_default());
    let contents = read_env_text(path).unwrap_or_default();
    sanitize_env_lines(&contents)
        .lines()
        .filter_map(dotenv_assignment)
        .any(|(key, value)| {
            let dir = strip_quotes(value.trim());
            env_name_key(key) == MANAGED_DIR_ENV && !dir.is_empty() && in_force != Path::new(dir)
        })
}

/// Whether `key` names a [`STARTUP_ONLY_ENV`] switch, comparing as a platform
/// whose variable names ignore case does when `ignores_case`.
fn startup_only_on(key: &str, ignores_case: bool) -> bool {
    STARTUP_ONLY_ENV.contains(&env_name_key_on(key, ignores_case).as_str())
}

fn should_report_unreadable_env_path(path: &Path) -> bool {
    static REPORTED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::OnceLock::new();
    REPORTED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(path.to_path_buf())
}

/// Sets what the file at `path` holds, except the proxy variables, which it returns by
/// [`env_name_key`] for [`proxy_env_steps`].
fn load_dotenv_file(path: &Path) -> std::collections::BTreeMap<String, String> {
    let mut proxy_env = std::collections::BTreeMap::new();
    let contents = match read_env_text(path) {
        Ok(c) => c,
        Err(err) => {
            // Once per path, and not through `tracing`, as for an ignored project file.
            if should_report_unreadable_env_path(path) {
                let _ = writeln!(
                    std::io::stderr(),
                    "Could not read {}, so none of its keys are set: {err}",
                    path.display()
                );
            }
            return proxy_env;
        }
    };

    for (key, value) in dotenv_assignments(&contents) {
        let value = strip_quotes(value.trim());
        if is_proxy_env(key) {
            proxy_env.insert(env_name_key(key), value.to_string());
        } else {
            // SAFETY: called during startup/config loading.
            unsafe { std::env::set_var(key, value) };
        }
    }
    proxy_env
}

/// The raw bytes and decoded text of the `.env` file at `path`. Windows PowerShell saves text as
/// UTF-16, or as UTF-8 behind a byte order mark, which would otherwise become part of the first
/// key's name. NUL characters are rejected so environment updates cannot panic.
fn read_env_bytes_and_text(path: &Path) -> std::io::Result<(Vec<u8>, String)> {
    fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Option<String> {
        let units = bytes.chunks(2).map(|pair| pair.try_into().map(unit));
        String::from_utf16(&units.collect::<Result<Vec<u16>, _>>().ok()?).ok()
    }
    let bytes = std::fs::read(path)?;
    let text = match bytes.as_slice() {
        [0xff, 0xfe, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] | rest => String::from_utf8(rest.to_vec()).ok(),
    }
    .filter(|text| !text.contains('\0'));
    let text = text.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the file is neither UTF-8 nor UTF-16 text; save it as UTF-8",
        )
    })?;
    Ok((bytes, text))
}

/// The text of the `.env` file at `path`.
fn read_env_text(path: &Path) -> std::io::Result<String> {
    read_env_bytes_and_text(path).map(|(_, text)| text)
}

/// Split a `.env` line into its trimmed key and raw value. Blank lines,
/// comments and lines without a key give `None`. A leading `export `, as
/// shell files write it, is dropped, as python-dotenv does.
pub fn dotenv_assignment(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.starts_with('#') {
        return None;
    }
    let assignment = trimmed
        .strip_prefix("export")
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map_or(trimmed, str::trim_start);
    let (key, value) = assignment.split_once('=')?;
    let key = key.trim();
    (!key.is_empty()).then_some((key, value))
}

/// Repairs the assignments in the file at `path` and saves it as UTF-8, the only encoding that
/// other readers of the file know.
fn sanitize_env_file_if_needed(path: &Path) {
    let Ok((saved, original)) = read_env_bytes_and_text(path) else {
        return;
    };
    let sanitized = sanitize_env_lines(&original);
    if saved != sanitized.as_bytes() {
        let _ = atomic_write_bytes(path, sanitized.as_bytes());
    }
}

/// Apply the startup assignment repairs in memory without writing to the profile.
pub fn sanitize_env_lines(contents: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for line in contents.lines() {
        out.extend(split_concatenated_assignments(line));
    }
    let mut sanitized = out.join("\n");
    if contents.ends_with('\n') {
        sanitized.push('\n');
    }
    sanitized
}

fn split_concatenated_assignments(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return vec![line.to_string()];
    }

    let mut segments = Vec::new();
    let mut current = trimmed.to_string();
    loop {
        let Some((key, value)) = current.split_once('=') else {
            segments.push(current);
            break;
        };
        let key = key.trim();
        if key.is_empty() {
            segments.push(current);
            break;
        }
        if let Some(split_idx) = find_embedded_assignment_start(value) {
            let left = value[..split_idx].trim_end();
            segments.push(format!("{key}={left}"));
            current = value[split_idx..].trim_start().to_string();
            continue;
        }
        segments.push(format!("{key}={}", value.trim()));
        break;
    }
    segments
}

fn find_embedded_assignment_start(value: &str) -> Option<usize> {
    let bytes = value.as_bytes();
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        if let Some(q) = quote {
            if bytes[i] == q {
                quote = None;
            }
        } else if bytes[i] == b'"' || bytes[i] == b'\'' {
            quote = Some(bytes[i]);
        } else if bytes[i].is_ascii_uppercase() {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit() || bytes[j] == b'_')
            {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                let key = &value[i..j];
                if key.len() >= 4 && key.contains('_') {
                    return Some(i);
                }
            }
            // No shorter uppercase suffix of `i..j` can pass once `i..j` fails.
            i = j;
        }
        i += 1;
    }
    None
}

/// `s` without one pair of matching surrounding quotes, as a `.env` value is read.
pub fn strip_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name).ok().is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Whether this run ignores the user's config files (`--ignore-user-config`).
pub fn user_config_ignored() -> bool {
    env_truthy("HERMES_IGNORE_USER_CONFIG")
}

/// Whether the most recent [`load_config`] in this process skipped the managed scope's
/// `config.yaml`: one it could not read, parse, take as a mapping or convert, or whose overlay
/// did not deserialise or validate. A missing file, or one naming nothing, is not skipped.
static MANAGED_CONFIG_SKIPPED: AtomicBool = AtomicBool::new(false);

/// [`MANAGED_CONFIG_SKIPPED`].
pub fn managed_config_skipped() -> bool {
    MANAGED_CONFIG_SKIPPED.load(Ordering::Relaxed)
}

/// Return the active managed-scope directory, if configured.
///
/// Python Hermes treats `$HERMES_MANAGED_DIR` as an optional administrator
/// overlay and falls back to `/etc/hermes` in production. Unit tests skip the
/// default path so a developer machine's real managed install cannot leak into
/// deterministic tests.
pub fn managed_scope_dir() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(MANAGED_SCOPE_ENV)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty() && path.is_dir())
    {
        return Some(path);
    }

    #[cfg(not(test))]
    {
        let path = PathBuf::from(DEFAULT_MANAGED_SCOPE_DIR);
        path.is_dir().then_some(path)
    }

    #[cfg(test)]
    None
}

/// Read the named file directly, even when runtime settings ignore the user layer.
fn read_config_document(path: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("Failed to read {}: {err}", path.display())),
    }
}

/// Parsing a YAML mapping here also detects duplicate keys. Blank and
/// comment-only documents, like explicit nulls, have no settings.
fn config_mapping(path: &Path, text: &str) -> Result<Option<serde_yaml::Mapping>, String> {
    match serde_yaml::from_str(text) {
        Ok(serde_yaml::Value::Mapping(map)) => {
            // YAML distinguishes e.g. 16 from '16'. The runtime reads both
            // as the same string key, so check that view before a value is lost.
            serde_yaml::from_str::<crate::managed_policy::schema::NoDupJson>(text)
                .map_err(|err| format!("Failed to parse {}: {err}", path.display()))?;
            Ok(Some(map))
        }
        Ok(serde_yaml::Value::Null) => Ok(None),
        Ok(_) => Err(format!(
            "Failed to parse {}: expected a YAML mapping",
            path.display()
        )),
        Err(err) => Err(format!("Failed to parse {}: {err}", path.display())),
    }
}

type ManagedOverlay = (serde_json::Value, std::collections::HashMap<String, String>);

fn try_load_managed_config_overlay() -> Result<Option<ManagedOverlay>, String> {
    let Some(dir) = managed_scope_dir() else {
        return Ok(None);
    };
    let path = dir.join("config.yaml");
    let Some((_, original)) = read_config_views(&path)? else {
        return Ok(None);
    };
    // Normalise values without turning distinct spellings such as 0x10 and
    // '16' into a single managed setting.
    let mut root = serde_yaml::to_value(original)
        .map_err(|err| format!("Failed to convert {}: {err}", path.display()))?;
    let env_sources = collect_normalized_provider_api_key_env_sources(&root);
    expand_env_vars_in_yaml(&mut root);
    if let serde_yaml::Value::Mapping(ref mut map) = root {
        crate::python_yaml_compat::normalize_config_yaml_root(map);
    }
    mark_platform_enabled_explicit(&mut root, "slack");
    mark_platform_enabled_explicit(&mut root, "ntfy");
    let value = serde_json::to_value(root)
        .map_err(|err| format!("Failed to convert {}: {err}", path.display()))?;
    Ok(Some((value, env_sources)))
}

fn load_managed_config_overlay_with_sources() -> Option<ManagedOverlay> {
    try_load_managed_config_overlay().unwrap_or_else(|err| {
        tracing::warn!("managed scope: {err}");
        None
    })
}

// The runtime reads keys as written. Converting parsed YAML to JSON instead
// could fold two differently spelt keys such as 0x10 and '16' into one.
fn config_json(path: &Path, text: &str) -> Result<serde_json::Value, String> {
    serde_yaml::from_str(text).map_err(|err| format!("Failed to parse {}: {err}", path.display()))
}

fn user_config_layer(path: &Path) -> Result<Option<serde_json::Value>, String> {
    if user_config_ignored() {
        return Ok(None);
    }
    Ok(read_config_views(path)?.map(|(_, value)| value))
}

/// Validate both views against the same bytes. The raw mapping retains
/// templates for edits and the runtime view retains the original key names.
fn read_config_views(
    path: &Path,
) -> Result<Option<(serde_yaml::Mapping, serde_json::Value)>, String> {
    let Some(text) = read_config_document(path)? else {
        return Ok(None);
    };
    parse_config_views(path, &text)
}

fn parse_config_views(
    path: &Path,
    text: &str,
) -> Result<Option<(serde_yaml::Mapping, serde_json::Value)>, String> {
    let text = skip_byte_order_mark(text);
    let Some(map) = config_mapping(path, text)? else {
        return Ok(None);
    };
    Ok(Some((map, config_json(path, text)?)))
}

/// Load raw user config plus managed-scope overlay for standalone runtime readers.
///
/// This intentionally returns a raw value instead of [`GatewayConfig`] so
/// narrow subsystems can keep reading upstream-compatible keys that the typed
/// config model does not own, while still honoring administrator-pinned leaves.
pub fn load_effective_config_yaml_value(path: &Path) -> Option<serde_json::Value> {
    let user = user_config_layer(path).unwrap_or_else(|err| {
        tracing::warn!("{err}");
        None
    });
    with_managed_overlay(user, load_managed_config_overlay_with_sources())
}

/// [`load_effective_config_yaml_value`] for a reader that keeps its last good settings.
/// A broken user or managed file must not replace the last successful read.
pub fn try_load_effective_config_yaml_value(
    path: &Path,
) -> Result<Option<serde_json::Value>, String> {
    Ok(with_managed_overlay(
        user_config_layer(path)?,
        try_load_managed_config_overlay()?,
    ))
}

fn with_managed_overlay(
    user: Option<serde_json::Value>,
    managed: Option<ManagedOverlay>,
) -> Option<serde_json::Value> {
    let mut base = user.unwrap_or_else(|| serde_json::json!({}));
    let had_user = base.as_object().is_some_and(|obj| !obj.is_empty());

    if let Some((overlay, _)) = &managed {
        merge_managed_overlay(&mut base, overlay);
    }

    if had_user || managed.is_some() {
        Some(base)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// load_config
// ---------------------------------------------------------------------------

/// Load the full configuration, applying the priority chain:
///
///   managed config/env > env vars > .env > cli-config.yaml > config.yaml > gateway.json > defaults
///
/// If `home_dir` is provided it overrides the `HERMES_HOME` env var.
pub fn load_config(home_dir: Option<&str>) -> Result<GatewayConfig, ConfigError> {
    // Load .env before anything else so env overrides see those values;
    // a given home supplies its own .env.
    match home_dir {
        Some(home) => load_dotenv_in(Path::new(home)),
        None => load_dotenv(),
    }
    load_config_keeping_env(home_dir)
}

/// [`load_config`] without loading any `.env` into the process environment,
/// which start-up has already done: for a read after start-up, such as a tool
/// reading its settings, which must not change values the host manages (the
/// desktop gateway tracks key changes apart from the environment, and a later
/// `.env` load would bring back a key it removed).
pub fn load_config_keeping_env(home_dir: Option<&str>) -> Result<GatewayConfig, ConfigError> {
    // Determine effective hermes home
    let effective_home = home_dir
        .map(|s| s.to_string())
        .or_else(|| std::env::var("HERMES_HOME").ok())
        .unwrap_or_else(|| paths::hermes_home().to_string_lossy().to_string());

    // Layers 1 to 3: gateway.json, config.yaml, then cli-config.yaml, over the defaults
    let mut config = if user_config_ignored() {
        GatewayConfig::default()
    } else {
        config_files::read_config_files(
            Path::new(&effective_home),
            true,
            skip_unloadable_config_file,
        )?
    };

    bridge_terminal_config_to_env(&config.terminal);
    bridge_web_config_to_env(&config.web);
    bridge_display_config_to_env(&config.display);
    bridge_vertex_config_to_env(&config.vertex);

    // Layer 4: environment variables (highest priority)
    check_terminal_backend_env()?;
    let settings_model = config.model.clone();
    let mut env_model = std::env::var("HERMES_MODEL").ok();
    apply_env_overrides(&mut config);
    normalize_provider_secrets(&mut config);

    // Each path stores the record once from the single overlay read, so a concurrent
    // change to the managed file cannot record the wrong skip state.
    match try_load_managed_config_overlay() {
        Ok(Some((mut overlay, overlay_env_sources))) => {
            let terminal = overlay.get_mut("terminal").and_then(|t| t.as_object_mut());
            if let (Some(terminal), Some(_)) = (terminal, std::env::var_os(WORKTREE_ENV)) {
                terminal.retain(|key, _| key != "cwd" && key != "workdir");
            }
            let mut managed_config = config.clone();
            let applied =
                apply_managed_config_overlay(&mut managed_config, &overlay, &overlay_env_sources)
                    .and_then(|()| {
                        normalize_provider_secrets(&mut managed_config);
                        validate_config(&managed_config).map_err(|err| err.to_string())
                    });
            match applied {
                Ok(()) => {
                    MANAGED_CONFIG_SKIPPED.store(false, Ordering::Relaxed);
                    config = managed_config;
                    env_model = env_model.filter(|_| overlay.get("model").is_none());
                    bridge_managed_overlay_to_env(&config, &overlay);
                }
                Err(err) => {
                    MANAGED_CONFIG_SKIPPED.store(true, Ordering::Relaxed);
                    skip_unloadable_config(
                        "the managed scope config overlay",
                        Some(&overlay),
                        &err,
                    )?
                }
            }
        }
        Ok(None) => {
            MANAGED_CONFIG_SKIPPED.store(false, Ordering::Relaxed);
        }
        Err(err) => {
            tracing::warn!("managed scope: {err}");
            MANAGED_CONFIG_SKIPPED.store(true, Ordering::Relaxed);
        }
    }

    // The managed settings can name a provider too, so this waits for them.
    if let Some(typed) = env_model {
        config.model = Some(config.keep_startup_provider(settings_model.as_deref(), &typed));
    }

    config
        .safety
        .hold(files_allow_cloud(Path::new(&effective_home)));

    // Record the effective home dir
    config.home_dir = Some(effective_home);

    // Validate
    validate_config(&config)?;

    // Literal credentials in the config files are secrets the process now
    // holds; redaction and the tool registry match them exactly.
    register_config_secrets(config_as_json(&config));

    Ok(config)
}

#[cfg(unix)]
fn warn_keep_mode_failure(result: std::io::Result<()>, existing_mode: u32, target: &Path) {
    if let Err(err) = result {
        let target = target.display();
        tracing::warn!("could not keep mode {existing_mode:o} for {target}: {err}");
    }
}

fn register_config_secrets(serialized: Result<serde_json::Value, serde_json::Error>) {
    match serialized {
        Ok(value) => hermes_core::secret_values::register_json("config", &value),
        Err(err) => tracing::warn!(
            "the configuration could not be scanned for secret values ({err}); only their shapes are redacted"
        ),
    }
}

fn apply_managed_config_overlay(
    config: &mut GatewayConfig,
    overlay: &serde_json::Value,
    overlay_env_sources: &std::collections::HashMap<String, String>,
) -> Result<(), String> {
    let mut current: serde_yaml::Mapping = serde_json::from_value(overlay.clone())
        .map_err(|err| format!("failed to apply config overlay: {err}"))?;
    use_current_names(&mut current);
    let overlay = &serde_json::to_value(current)
        .map_err(|err| format!("failed to apply config overlay: {err}"))?;
    let mut base =
        config_as_json(config).map_err(|err| format!("failed to serialize base config: {err}"))?;
    merge_managed_overlay(&mut base, overlay);
    let mut merged: GatewayConfig =
        read_config(base).map_err(|err| format!("failed to apply config overlay: {err}"))?;
    for (name, provider) in &mut merged.llm_providers {
        let overlay_sets_key = overlay
            .get("llm_providers")
            .and_then(|m| m.get(name))
            .and_then(|p| p.get("api_key"))
            .is_some_and(|v| !v.is_null());
        provider.api_key_env_source = if overlay_sets_key {
            overlay_env_sources.get(name).cloned()
        } else {
            config
                .llm_providers
                .get(name)
                .and_then(|p| p.api_key_env_source.clone())
        };
    }
    if overlay
        .get("gateway")
        .is_none_or(|gateway| gateway.is_object() && gateway.get("profile_routes").is_none())
    {
        merged.gateway.profile_routes = config.gateway.profile_routes.take();
    }
    merged.home_dir = config.home_dir.take();
    *config = merged;
    Ok(())
}

/// [`deep_merge`] of the managed overlay, except that a managed `model` naming only a provider
/// keeps the user's model under that provider instead of replacing it, as upstream does.
fn merge_managed_overlay(base: &mut serde_json::Value, overlay: &serde_json::Value) {
    let kept = base
        .get("model")
        .and_then(|user| user_model_under_managed_provider(overlay.get("model"), user));
    deep_merge(base, overlay);
    if let Some(model) = kept {
        base["model"] = model;
    }
}

/// The user's `model` moved under the provider a managed `model` names alone (normalised to
/// `provider:`), or `None` when the managed layer names a model or no model at all. A user
/// block not yet normalised keeps its fields; a `provider:model` string keeps its model part.
fn user_model_under_managed_provider(
    managed: Option<&serde_json::Value>,
    user: &serde_json::Value,
) -> Option<serde_json::Value> {
    let provider = managed?.as_str()?.strip_suffix(':')?;
    if let Some(block) = user.as_object() {
        let mut block = block.clone();
        block.insert("provider".to_string(), provider.into());
        return Some(block.into());
    }
    let model = user.as_str()?;
    let model = model.split_once(':').map_or(model, |(_, model)| model);
    Some(format!("{provider}:{model}").into())
}

/// Skips a configuration file that failed to load, as
/// [`skip_unloadable_config`] decides.
fn skip_unloadable_config_file(path: &Path, err: ConfigError) -> Result<(), ConfigError> {
    // Even if duplicate settings prevent a strict read, a named non-local
    // terminal backend must still prevent falling back to local execution.
    let root = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_yaml::from_str(skip_byte_order_mark(&text)).ok());
    skip_unloadable_config(&path.display().to_string(), root.as_ref(), &err)
}

/// Skips a configuration source that failed to load, with a warning, unless
/// its raw `root` names a terminal backend other than local: skipping it
/// would leave the backend local, so commands would run on this machine in
/// place of the isolation chosen. A source that cannot be read as YAML at all
/// names no backend and is skipped.
fn skip_unloadable_config(
    source: &str,
    root: Option<&serde_json::Value>,
    err: &dyn std::fmt::Display,
) -> Result<(), ConfigError> {
    let named = root
        .and_then(|root| root.get("terminal"))
        .and_then(|terminal| terminal.get("backend").or_else(|| terminal.get("env_type")))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case("local"));
    if let Some(name) = named {
        return Err(ConfigError::ValidationError(format!(
            "{source} sets the terminal backend `{name}` but could not be loaded: {err}. \
             Commands are not run on this machine instead; fix it so that it loads, with a \
             backend this build knows: local, docker, ssh, singularity, modal or daytona."
        )));
    }
    tracing::warn!("Failed to load {source}: {err}");
    Ok(())
}

fn bridge_managed_overlay_to_env(config: &GatewayConfig, overlay: &serde_json::Value) {
    if overlay.get("model").is_some() {
        if let Some(model) = config.model.as_deref() {
            set_env_override("HERMES_MODEL", model.to_string());
        }
    }
    if overlay.get("personality").is_some() {
        if let Some(personality) = config.personality.as_deref() {
            set_env_override("HERMES_PERSONALITY", personality.to_string());
        }
    }
    if overlay.get("max_turns").is_some() {
        set_env_override("HERMES_MAX_TURNS", config.max_turns.to_string());
    }
    if overlay.get("system_prompt").is_some() {
        if let Some(prompt) = config.system_prompt.as_deref() {
            set_env_override("HERMES_SYSTEM_PROMPT", prompt.to_string());
        }
    }
    if overlay.get("prefill_messages_file").is_some() {
        if let Some(path) = config.prefill_messages_file.as_deref() {
            set_env_override("HERMES_PREFILL_MESSAGES_FILE", path.to_string());
        }
    }
    if let Some(kanban) = overlay.get("kanban").and_then(|value| value.as_object()) {
        if kanban.contains_key("dispatch_in_gateway") {
            set_env_override(
                "HERMES_KANBAN_DISPATCH_IN_GATEWAY",
                config.kanban.dispatch_in_gateway.to_string(),
            );
        }
    }
    if let Some(security) = overlay.get("security").and_then(|value| value.as_object()) {
        if security.contains_key("allow_private_urls") {
            set_env_override(
                "HERMES_ALLOW_PRIVATE_URLS",
                config.security.allow_private_urls.to_string(),
            );
        }
    }
    bridge_managed_section_to_env(
        &config.terminal,
        overlay.get("terminal"),
        terminal_config_env_bridge_pairs(),
    );
    bridge_managed_section_to_env(
        &config.web,
        overlay.get("web"),
        web_config_env_bridge_pairs(),
    );
    bridge_managed_section_to_env(
        &config.display,
        overlay.get("display"),
        display_config_env_bridge_pairs(),
    );
    bridge_managed_section_to_env(
        &config.vertex,
        overlay.get("vertex"),
        &[
            ("project_id", "VERTEX_PROJECT_ID"),
            ("region", "VERTEX_REGION"),
        ],
    );
}

fn bridge_managed_section_to_env<T: serde::Serialize>(
    config: &T,
    overlay: Option<&serde_json::Value>,
    pairs: &[(&str, &str)],
) {
    let Some(overlay_map) = overlay.and_then(|value| value.as_object()) else {
        return;
    };
    let config_value = match serde_json::to_value(config) {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!("managed scope: failed to bridge config section to env: {err}");
            return;
        }
    };
    for (overlay_key, env_key) in pairs {
        if !overlay_map.contains_key(*overlay_key) {
            continue;
        }
        let config_key = match *overlay_key {
            "env_type" => "backend",
            "cwd" => "workdir",
            key => key,
        };
        if let Some(value) = config_value
            .get(config_key)
            .and_then(json_value_to_env_string)
        {
            set_env_override(env_key, value);
        }
    }
}

fn json_value_to_env_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(value) => Some(value.clone()),
        serde_json::Value::Number(value) => Some(value.to_string()),
        serde_json::Value::Bool(value) => Some(value.to_string()),
        serde_json::Value::Array(values) => {
            let joined = values
                .iter()
                .filter_map(json_value_to_env_string)
                .collect::<Vec<_>>()
                .join(",");
            (!joined.trim().is_empty()).then_some(joined)
        }
        _ => None,
    }
}

fn set_env_override(name: &str, value: String) {
    if value.trim().is_empty() {
        return;
    }
    // SAFETY: configuration loading runs during CLI/gateway startup.
    unsafe { std::env::set_var(name, value) };
}

// ---------------------------------------------------------------------------
// load_from_yaml
// ---------------------------------------------------------------------------

/// Load a GatewayConfig from a YAML file.
pub fn load_from_yaml(path: &Path) -> Result<GatewayConfig, ConfigError> {
    Ok(load_from_yaml_inner(path, true)?.1)
}

/// The file as [`GatewayConfig`] reads it, before and after the defaults fill what it leaves out.
fn load_from_yaml_inner(
    path: &Path,
    expand_env_refs: bool,
) -> Result<(serde_yaml::Value, GatewayConfig), ConfigError> {
    let contents = std::fs::read_to_string(path).map_err(io_to_config_error)?;
    let (_, root, config) = load_yaml_text_inner(&contents, expand_env_refs)?;
    Ok((root, config))
}

/// Parses YAML text into `(raw_before_normalize, normalized_root, config)`.
fn load_yaml_text_inner(
    contents: &str,
    expand_env_refs: bool,
) -> Result<(Option<serde_yaml::Value>, serde_yaml::Value, GatewayConfig), ConfigError> {
    let mut root: serde_yaml::Value = read_yaml_root(contents)?;
    let raw = (!expand_env_refs).then(|| root.clone());
    let api_key_env_sources = if expand_env_refs {
        let sources = collect_normalized_provider_api_key_env_sources(&root);
        expand_env_vars_in_yaml(&mut root);
        sources
    } else {
        std::collections::HashMap::new()
    };
    if let serde_yaml::Value::Mapping(ref mut m) = root {
        crate::python_yaml_compat::normalize_config_yaml_root(m);
    }
    mark_platform_enabled_explicit(&mut root, "slack");
    mark_platform_enabled_explicit(&mut root, "ntfy");
    let mut config: GatewayConfig = read_config(root.clone())?;
    for (provider_name, env_var) in api_key_env_sources {
        if let Some(provider) = config.llm_providers.get_mut(&provider_name) {
            provider.api_key_env_source = Some(env_var);
        }
    }
    crate::python_yaml_compat::drop_written_default_platform_toolsets(
        &mut config.platform_toolsets,
    );
    normalize_platform_aliases(&mut config);
    Ok((raw, root, config))
}

fn expand_env_vars_keeping_api_key_refs(value: &mut serde_yaml::Value) {
    match value {
        serde_yaml::Value::String(s) => *s = expand_env_refs_in_str(s),
        serde_yaml::Value::Sequence(items) => {
            items
                .iter_mut()
                .for_each(expand_env_vars_keeping_api_key_refs);
        }
        serde_yaml::Value::Mapping(map) => {
            for (k, v) in map.iter_mut() {
                if k.as_str() == Some("api_key") {
                    if let serde_yaml::Value::String(s) = v {
                        let expanded = expand_env_refs_in_str(s);
                        if expanded.trim().is_empty()
                            || s.trim()
                                .strip_prefix("${")
                                .and_then(|r| r.strip_suffix('}'))
                                .is_none()
                        {
                            *s = expanded;
                        }
                        continue;
                    }
                }
                expand_env_vars_keeping_api_key_refs(v);
            }
        }
        _ => {}
    }
}

fn collect_normalized_provider_api_key_env_sources(
    root: &serde_yaml::Value,
) -> std::collections::HashMap<String, String> {
    let mut normalized = root.clone();
    expand_env_vars_keeping_api_key_refs(&mut normalized);
    if let serde_yaml::Value::Mapping(ref mut m) = normalized {
        crate::python_yaml_compat::normalize_config_yaml_root(m);
    }
    collect_provider_api_key_env_sources(&normalized)
}

fn collect_provider_api_key_env_sources(
    root: &serde_yaml::Value,
) -> std::collections::HashMap<String, String> {
    let Some(providers) = root
        .get("llm_providers")
        .and_then(serde_yaml::Value::as_mapping)
    else {
        return std::collections::HashMap::new();
    };
    providers
        .iter()
        .filter_map(|(name, entry)| {
            let provider_name = name.as_str()?;
            let env_var = entry
                .get("api_key")
                .and_then(serde_yaml::Value::as_str)?
                .trim()
                .strip_prefix("${")?
                .strip_suffix('}')?
                .trim();
            (!env_var.is_empty()).then(|| (provider_name.to_string(), env_var.to_string()))
        })
        .collect()
}

pub fn expand_env_vars_in_yaml(value: &mut serde_yaml::Value) {
    match value {
        serde_yaml::Value::String(s) => {
            *s = expand_env_refs_in_str(s);
        }
        serde_yaml::Value::Sequence(items) => {
            for item in items {
                expand_env_vars_in_yaml(item);
            }
        }
        serde_yaml::Value::Mapping(map) => {
            for value in map.values_mut() {
                expand_env_vars_in_yaml(value);
            }
        }
        _ => {}
    }
}

/// Fills in each `${NAME}` in `input` from the environment. One that is not set stays as written.
pub fn expand_env_refs_in_str(input: &str) -> String {
    let mut output = String::new();
    let mut rest = input;
    while let Some(start) = rest.find("${") {
        output.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find('}') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let name = &after_open[..end];
        if !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            match std::env::var(name) {
                Ok(value) => output.push_str(&value),
                Err(_) => {
                    output.push_str("${");
                    output.push_str(name);
                    output.push('}');
                }
            }
        } else {
            output.push_str("${");
            output.push_str(name);
            output.push('}');
        }
        rest = &after_open[end + 1..];
    }
    output.push_str(rest);
    output
}

fn mark_platform_enabled_explicit(root: &mut serde_yaml::Value, platform: &str) {
    let serde_yaml::Value::Mapping(root_map) = root else {
        return;
    };
    let platforms_key = serde_yaml::Value::String("platforms".to_string());
    let platform_key = serde_yaml::Value::String(platform.to_string());
    let enabled_key = serde_yaml::Value::String("enabled".to_string());
    let marker_key = serde_yaml::Value::String("_enabled_explicit".to_string());

    let Some(serde_yaml::Value::Mapping(platforms)) = root_map.get_mut(&platforms_key) else {
        return;
    };
    let Some(serde_yaml::Value::Mapping(platform_block)) = platforms.get_mut(&platform_key) else {
        return;
    };
    if !platform_block.contains_key(&enabled_key) {
        return;
    }

    // PlatformConfig flattens extra keys into the platform mapping.
    platform_block.insert(marker_key, serde_yaml::Value::Bool(true));
}

fn normalize_platform_aliases(config: &mut GatewayConfig) {
    normalize_discord_allow_from_alias(config);
}

fn normalize_discord_allow_from_alias(config: &mut GatewayConfig) {
    let Some(discord) = config.platforms.get_mut("discord") else {
        return;
    };
    if let Some(users) = discord_allow_from(discord) {
        discord.allowed_users = users;
    }
}

/// The users a Discord block that lists no `allowed_users` names under `allow_from`.
pub(crate) fn discord_allow_from(discord: &crate::PlatformConfig) -> Option<Vec<String>> {
    if !discord.allowed_users.is_empty() {
        return None;
    }
    let direct = discord.extra.get("allow_from");
    let nested = discord
        .extra
        .get("extra")
        .and_then(|value| value.get("allow_from"));
    direct
        .and_then(json_value_to_string_list)
        .or_else(|| nested.and_then(json_value_to_string_list))
}

pub(crate) fn json_value_to_string_list(value: &serde_json::Value) -> Option<Vec<String>> {
    match value {
        serde_json::Value::String(raw) => Some(comma_separated_values(raw)),
        serde_json::Value::Array(items) => {
            let values = items
                .iter()
                .filter_map(json_scalar_to_string)
                .flat_map(|raw| comma_separated_values(&raw))
                .collect::<Vec<_>>();
            Some(values)
        }
        _ => json_scalar_to_string(value).map(|raw| comma_separated_values(&raw)),
    }
}

fn json_scalar_to_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(raw) => Some(raw.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn comma_separated_values(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Load `config.yaml` from disk if it exists; otherwise return defaults (no env merge).
pub fn load_user_config_file(path: &Path) -> Result<GatewayConfig, ConfigError> {
    if path.try_exists().map_err(io_to_config_error)? {
        load_existing_user_config_file(path)
    } else {
        Ok(GatewayConfig::default())
    }
}

/// Parse and validate YAML user config text without expanding environment references.
/// Returns the YAML value as parsed (before key normalisation) alongside the validated config.
pub fn user_config_from_text(
    text: &str,
) -> Result<(serde_yaml::Value, GatewayConfig), ConfigError> {
    let (raw, _, mut cfg) = load_yaml_text_inner(text, false)?;
    normalize_platform_aliases(&mut cfg);
    normalize_provider_secrets(&mut cfg);
    validate_config(&cfg)?;
    Ok((
        raw.expect("raw YAML captured when expand_env_refs is false"),
        cfg,
    ))
}

/// Load and validate a user config without expanding environment references.
/// A missing file is an error, even if it disappeared after a metadata check.
pub fn load_existing_user_config_file(path: &Path) -> Result<GatewayConfig, ConfigError> {
    let contents = std::fs::read_to_string(path).map_err(io_to_config_error)?;
    user_config_from_text(&contents).map(|(_, cfg)| cfg)
}

fn normalize_provider_secrets(config: &mut GatewayConfig) {
    for provider in config.llm_providers.values_mut() {
        if provider
            .api_key
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            provider.api_key = None;
            provider.api_key_env_source = None;
        }
        if provider
            .api_key_env
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            provider.api_key_env = None;
        }
        if provider
            .base_url
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            provider.base_url = None;
        }
        if provider
            .oauth_token_url
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            provider.oauth_token_url = None;
        }
        if provider
            .oauth_client_id
            .as_ref()
            .is_some_and(|v| v.trim().is_empty())
        {
            provider.oauth_client_id = None;
        }
    }

    config.llm_providers.retain(|_, provider| {
        provider.api_key.is_some()
            || provider.api_key_env.is_some()
            || provider.base_url.is_some()
            || provider.command.is_some()
            || !provider.args.is_empty()
            || provider.model.is_some()
            || !provider.models.is_empty()
            || !provider.discover_models
            || provider.api_mode.is_some()
            || provider.max_tokens.is_some()
            || provider.temperature.is_some()
            || provider.extra_body.is_some()
            || provider.rate_limit.is_some()
            || !provider.credential_pool.is_empty()
            || provider.request_timeout_seconds.is_some()
            || provider.oauth_token_url.is_some()
            || provider.oauth_client_id.is_some()
    });
}

include!("loader/user_config_patch.rs");

mod cloud_rule;
mod config_files;
pub use cloud_rule::files_allow_cloud;
pub use config_files::load_config_files;
mod config_path;
mod config_update;
pub use config_update::{lock_for_update, persist_model_selection, UserConfigEdit};
mod record;
pub use record::create_new_owner_only_text;

include!("loader/config_write.rs");

// ---------------------------------------------------------------------------
// load_from_json
// ---------------------------------------------------------------------------

/// Load a GatewayConfig from a JSON file.
pub fn load_from_json(path: &Path) -> Result<GatewayConfig, ConfigError> {
    Ok(load_from_json_inner(path)?.1)
}

/// [`load_from_yaml_inner`] for a JSON file.
fn load_from_json_inner(path: &Path) -> Result<(serde_yaml::Value, GatewayConfig), ConfigError> {
    let contents = std::fs::read_to_string(path).map_err(io_to_config_error)?;
    let mut json = serde_json::Deserializer::from_str(&contents);
    let mut config: GatewayConfig = read_json_config(&mut json)?;
    json.end().map_err(json_to_config_error)?;
    crate::python_yaml_compat::drop_written_default_platform_toolsets(
        &mut config.platform_toolsets,
    );
    normalize_platform_aliases(&mut config);
    let root: serde_json::Value = serde_json::from_str(&contents).map_err(json_to_config_error)?;
    let root = serde_yaml::to_value(root).map_err(yaml_to_config_error)?;
    Ok((root, config))
}

/// Resolve the prefill JSON file using upstream-compatible precedence.
///
/// `prefill_messages_file` at the top level is canonical. The nested
/// `agent.prefill_messages_file` key remains a legacy fallback for older
/// generated configs.
pub fn resolve_prefill_messages_file(config: &GatewayConfig) -> Option<String> {
    env_var_nonempty("HERMES_PREFILL_MESSAGES_FILE")
        .or_else(|| trimmed_optional(config.prefill_messages_file.as_deref()))
        .or_else(|| trimmed_optional(config.agent.prefill_messages_file.as_deref()))
}

/// Resolve a configured prefill JSON path, mapping relative paths under HERMES_HOME.
pub fn resolve_prefill_messages_path(config: &GatewayConfig) -> Option<PathBuf> {
    let path = expand_home_path(&resolve_prefill_messages_file(config)?);
    if path.is_absolute() {
        return Some(path);
    }
    let home = config
        .home_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(paths::hermes_home);
    Some(home.join(path))
}

/// Load configured ephemeral prefill messages.
///
/// Invalid or missing files match Python behavior: warn and continue without
/// prefill rather than blocking startup.
pub fn load_prefill_messages(config: &GatewayConfig) -> Vec<hermes_core::Message> {
    let Some(path) = resolve_prefill_messages_path(config) else {
        return Vec::new();
    };
    load_prefill_messages_file(&path)
}

pub fn load_prefill_messages_file(path: &Path) -> Vec<hermes_core::Message> {
    if !path.exists() {
        tracing::warn!("Prefill messages file not found: {}", path.display());
        return Vec::new();
    }
    let p = path.display();
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(err) => {
            tracing::warn!("Failed to load prefill messages from {p}: {err}");
            return Vec::new();
        }
    };
    let value = match serde_json::from_str::<serde_json::Value>(&contents) {
        Ok(value) => value,
        Err(err) => {
            tracing::warn!("Failed to parse prefill messages from {p}: {err}");
            return Vec::new();
        }
    };
    if !value.is_array() {
        tracing::warn!("Prefill messages file must contain a JSON array: {p}");
        return Vec::new();
    }
    match read_config::<Vec<hermes_core::Message>, _>(value) {
        Ok(messages) => messages,
        Err(err) => {
            tracing::warn!("Failed to parse prefill messages from {p}: {err}");
            Vec::new()
        }
    }
}

include!("loader/env_bridges.rs");

#[cfg(test)]
pub(crate) mod tests;
