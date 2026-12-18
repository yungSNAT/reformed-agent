//! Anchored, handle-pinned storage and protected staging for `mcp_auth.json`.
//!
//! Anchors directory resolution at the operator-selected config directory,
//! pins every subdirectory component without following symlinks, serialises
//! mutations via an exclusive lock under `<parent>/mcp-tokens/.mcp_auth.lock`,
//! and stages atomic owner-only replacements inside `<parent>/mcp-tokens/`
//! (covered by `file_safety`, `credential_guard`, and image guards) instead of
//! leaving temp siblings beside `mcp_auth.json`.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hermes_config::pinned_dir::{PinnedDir, PinnedDirOpen, PinnedEntryKind};
use hermes_core::AgentError;

use super::MAX_MCP_AUTH_BYTES;

/// Protected subdirectory under the profile directory used for lock and atomic
/// staging files. Covered by `file_safety`, `credential_guard`, and image guards.
pub(crate) const MCP_AUTH_STAGE_DIR: &str = "mcp-tokens";
pub(crate) const MCP_AUTH_LOCK_FILENAME: &str = ".mcp_auth.lock";

static STAGE_NONCE: AtomicU64 = AtomicU64::new(0);

pub(super) struct PinnedAuthTarget {
    pub(super) dir: PinnedDir,
    pub(super) parent_path: PathBuf,
    pub(super) file_name: String,
    pub(super) target_path: PathBuf,
}

pub(super) struct McpAuthLockGuard {
    _lock: File,
    pub(super) stage_dir: PinnedDir,
    pub(super) stage_path: PathBuf,
}

pub(super) struct StagedTempGuard {
    path: Option<PathBuf>,
}

impl StagedTempGuard {
    pub(super) fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub(super) fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagedTempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn io_to_agent_err(err: io::Error) -> AgentError {
    AgentError::Io(err.to_string())
}

fn utf8_to_agent_err(err: std::string::FromUtf8Error) -> AgentError {
    AgentError::Io(err.to_string())
}

pub(super) fn stage_temp_prefix(file_name: &str) -> String {
    format!(".{file_name}.tmp.")
}

fn split_auth_path(path: &Path) -> Result<(&Path, String), AgentError> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| {
            AgentError::Io(format!(
                "MCP auth path has no parent directory: {}",
                path.display()
            ))
        })?;
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return Err(AgentError::Io(format!(
            "MCP auth path has no file name: {}",
            path.display()
        )));
    };
    if name.as_bytes().contains(&0) {
        return Err(AgentError::Io(format!(
            "cannot inspect {}: invalid MCP auth file name",
            path.display()
        )));
    }
    Ok((parent, name.to_string()))
}

fn open_pinned_anchor(anchor: &Path) -> Result<PinnedDir, AgentError> {
    match PinnedDir::open_existing(anchor) {
        Ok(Some(dir)) => Ok(dir),
        Ok(None) => Err(AgentError::Io(format!(
            "MCP auth directory does not exist: {}",
            anchor.display()
        ))),
        Err(err) => Err(AgentError::Io(format!(
            "refusing unsafe MCP auth directory {}: {err}",
            anchor.display()
        ))),
    }
}

pub(super) fn require_opened_dir(
    open: PinnedDirOpen,
    path: &Path,
) -> Result<PinnedDir, AgentError> {
    match open {
        PinnedDirOpen::Opened(dir) => Ok(dir),
        PinnedDirOpen::Link => Err(AgentError::Io(format!(
            "refusing symlinked MCP auth directory {}",
            path.display()
        ))),
        PinnedDirOpen::Missing => Err(AgentError::Io(format!(
            "MCP auth directory does not exist: {}",
            path.display()
        ))),
        PinnedDirOpen::Other(err) => Err(AgentError::Io(format!(
            "refusing unsafe MCP auth directory {}: {err}",
            path.display()
        ))),
    }
}

pub(super) fn open_anchored_parent(
    anchor: &Path,
    path: &Path,
) -> Result<PinnedAuthTarget, AgentError> {
    let (parent, file_name) = split_auth_path(path)?;
    let rel_parent = parent.strip_prefix(anchor).map_err(|_| {
        AgentError::Io(format!(
            "MCP auth path {} escapes config directory {}",
            path.display(),
            anchor.display()
        ))
    })?;
    let mut dir = open_pinned_anchor(anchor)?;
    let mut walked = anchor.to_path_buf();
    for component in rel_parent.components() {
        let Component::Normal(name) = component else {
            return Err(AgentError::Io(format!(
                "refusing non-canonical MCP auth path {}",
                path.display()
            )));
        };
        walked.push(name);
        dir = require_opened_dir(dir.open_child_dir_checked(name), &walked)?;
    }
    let target_path = walked.join(&file_name);
    Ok(PinnedAuthTarget {
        dir,
        parent_path: walked,
        file_name,
        target_path,
    })
}

pub(super) fn open_unanchored_parent(path: &Path) -> Result<PinnedAuthTarget, AgentError> {
    let (parent, _) = split_auth_path(path)?;
    open_anchored_parent(parent, path)
}

fn pinned_child_exists(dir: &PinnedDir, name: &str) -> bool {
    !matches!(
        dir.open_child_dir_checked(OsStr::new(name)),
        PinnedDirOpen::Missing
    )
}

pub(super) fn has_existing_auth_or_stage(target: &PinnedAuthTarget) -> bool {
    pinned_child_exists(&target.dir, &target.file_name)
        || pinned_child_exists(&target.dir, MCP_AUTH_STAGE_DIR)
}

pub(super) fn validate_auth_file_meta(
    path: &Path,
    is_symlink: bool,
    is_file: bool,
    len: u64,
) -> Result<u64, AgentError> {
    if is_symlink || !is_file {
        return Err(AgentError::Io(format!(
            "refusing symlink or non-regular file at {}",
            path.display()
        )));
    }
    if len > MAX_MCP_AUTH_BYTES {
        return Err(AgentError::Io(format!(
            "MCP auth file {} exceeds {MAX_MCP_AUTH_BYTES} bytes",
            path.display()
        )));
    }
    Ok(len)
}

fn inspect_pinned_target(target: &PinnedAuthTarget) -> Result<Option<u64>, AgentError> {
    match target
        .dir
        .open_child_dir_checked(OsStr::new(&target.file_name))
    {
        PinnedDirOpen::Missing => return Ok(None),
        PinnedDirOpen::Opened(_) | PinnedDirOpen::Link => {
            return Err(AgentError::Io(format!(
                "refusing symlink or non-regular file at {}",
                target.target_path.display()
            )));
        }
        PinnedDirOpen::Other(_) => {}
    }
    let meta = fs::symlink_metadata(&target.target_path).map_err(io_to_agent_err)?;
    validate_auth_file_meta(
        &target.target_path,
        meta.file_type().is_symlink(),
        meta.is_file(),
        meta.len(),
    )
    .map(Some)
}

pub(super) fn read_mcp_auth_text_pinned(
    target: &PinnedAuthTarget,
) -> Result<Option<String>, AgentError> {
    if inspect_pinned_target(target)?.is_none() {
        return Ok(None);
    }
    let bytes = target
        .dir
        .read_regular_file(&target.file_name)
        .map_err(io_to_agent_err)?;
    validate_auth_file_meta(&target.target_path, false, true, bytes.len() as u64)?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(utf8_to_agent_err)
}

fn ensure_stage_dir(
    parent: &PinnedDir,
    parent_path: &Path,
) -> Result<(PinnedDir, PathBuf), AgentError> {
    let stage_path = parent_path.join(MCP_AUTH_STAGE_DIR);
    let opened = match parent.open_child_dir_checked(OsStr::new(MCP_AUTH_STAGE_DIR)) {
        PinnedDirOpen::Missing => {
            hermes_config::create_dir_owner_only(&stage_path).map_err(io_to_agent_err)?;
            parent.open_child_dir_checked(OsStr::new(MCP_AUTH_STAGE_DIR))
        }
        PinnedDirOpen::Opened(dir) => {
            hermes_config::create_dir_owner_only(&stage_path).map_err(io_to_agent_err)?;
            PinnedDirOpen::Opened(dir)
        }
        other => other,
    };
    let dir = require_opened_dir(opened, &stage_path)?;
    Ok((dir, stage_path))
}

fn create_lock_file_new(path: &Path) -> io::Result<File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

pub(super) fn ignore_already_exists(res: io::Result<File>) -> Result<(), AgentError> {
    match res {
        Ok(_) => Ok(()),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(io_to_agent_err(err)),
    }
}

pub(super) fn require_locked_file(lock: Option<File>, path: &Path) -> Result<File, AgentError> {
    lock.ok_or_else(|| {
        AgentError::Io(format!(
            "MCP auth lock file disappeared: {}",
            path.display()
        ))
    })
}

pub(super) fn acquire_auth_lock(target: &PinnedAuthTarget) -> Result<McpAuthLockGuard, AgentError> {
    let (stage_dir, stage_path) = ensure_stage_dir(&target.dir, &target.parent_path)?;
    let lock_path = stage_path.join(MCP_AUTH_LOCK_FILENAME);
    let lock = match stage_dir
        .lock_existing_regular_file(MCP_AUTH_LOCK_FILENAME)
        .map_err(io_to_agent_err)?
    {
        Some(file) => file,
        None => {
            ignore_already_exists(create_lock_file_new(&lock_path))?;
            let locked = stage_dir
                .lock_existing_regular_file(MCP_AUTH_LOCK_FILENAME)
                .map_err(io_to_agent_err)?;
            require_locked_file(locked, &lock_path)?
        }
    };
    Ok(McpAuthLockGuard {
        _lock: lock,
        stage_dir,
        stage_path,
    })
}

fn sweep_stale_stage_temps(
    stage_dir: &PinnedDir,
    stage_path: &Path,
    file_name: &str,
) -> Result<(), AgentError> {
    let prefix = stage_temp_prefix(file_name);
    let entries = stage_dir
        .list_entries_with_stats()
        .map_err(io_to_agent_err)?;
    for entry in entries {
        let is_stale = entry.kind == PinnedEntryKind::RegularFile
            && entry
                .name
                .to_str()
                .is_some_and(|name| name.starts_with(&prefix));
        if is_stale {
            let _ = fs::remove_file(stage_path.join(&entry.name));
        }
    }
    Ok(())
}

fn stage_temp_bytes(
    stage_path: &Path,
    file_name: &str,
    bytes: &[u8],
) -> Result<(PathBuf, StagedTempGuard), AgentError> {
    let nonce = STAGE_NONCE.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        "{}{}.{}",
        stage_temp_prefix(file_name),
        std::process::id(),
        nonce
    );
    let tmp_path = stage_path.join(tmp_name);
    let guard = StagedTempGuard::new(tmp_path.clone());
    hermes_config::atomic_write_owner_only(&tmp_path, bytes)
        .map_err(|err| AgentError::Io(err.to_string()))?;
    Ok((tmp_path, guard))
}

pub(super) fn write_mcp_auth_bytes_locked(
    target: &PinnedAuthTarget,
    lock: &McpAuthLockGuard,
    bytes: &[u8],
) -> Result<(), AgentError> {
    if bytes.len() as u64 > MAX_MCP_AUTH_BYTES {
        return Err(AgentError::Config(format!(
            "MCP auth payload for {} exceeds {MAX_MCP_AUTH_BYTES} bytes",
            target.target_path.display()
        )));
    }
    inspect_pinned_target(target)?;
    hermes_config::check_owner_only_hard_links(&target.target_path, &target.target_path)
        .map_err(io_to_agent_err)?;
    sweep_stale_stage_temps(&lock.stage_dir, &lock.stage_path, &target.file_name)?;
    let (tmp_path, mut guard) = stage_temp_bytes(&lock.stage_path, &target.file_name, bytes)?;
    fs::rename(&tmp_path, &target.target_path).map_err(io_to_agent_err)?;
    guard.disarm();
    #[cfg(unix)]
    let _ = File::open(&target.parent_path).and_then(|dir| dir.sync_all());
    Ok(())
}
