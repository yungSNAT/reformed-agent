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
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hermes_config::pinned_dir::{PinnedDir, PinnedDirOpen, PinnedEntryKind, PinnedEntryStat};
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

fn find_pinned_entry(dir: &PinnedDir, name: &str) -> Result<Option<PinnedEntryStat>, AgentError> {
    let entries = dir.list_entries_with_stats().map_err(io_to_agent_err)?;
    Ok(entries
        .into_iter()
        .find(|entry| entry.name == OsStr::new(name)))
}

pub(super) fn has_existing_auth_or_stage(target: &PinnedAuthTarget) -> Result<bool, AgentError> {
    let entries = target
        .dir
        .list_entries_with_stats()
        .map_err(io_to_agent_err)?;
    Ok(entries.iter().any(|entry| {
        entry.name == OsStr::new(&target.file_name) || entry.name == OsStr::new(MCP_AUTH_STAGE_DIR)
    }))
}

fn inspect_pinned_target(target: &PinnedAuthTarget) -> Result<Option<u64>, AgentError> {
    let Some(entry) = find_pinned_entry(&target.dir, &target.file_name)? else {
        return Ok(None);
    };
    if entry.kind != PinnedEntryKind::RegularFile {
        return Err(AgentError::Io(format!(
            "refusing symlink or non-regular file at {}",
            target.target_path.display()
        )));
    }
    if entry.len > MAX_MCP_AUTH_BYTES {
        return Err(AgentError::Io(format!(
            "MCP auth file {} exceeds {MAX_MCP_AUTH_BYTES} bytes",
            target.target_path.display()
        )));
    }
    Ok(Some(entry.len))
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

fn create_owner_only_new(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        Ok(file)
    }
    #[cfg(windows)]
    {
        hermes_config::owner_only::create_new(path)
    }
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
            ignore_already_exists(create_owner_only_new(&lock_path))?;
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
    let mut file = create_owner_only_new(&tmp_path).map_err(io_to_agent_err)?;
    let guard = StagedTempGuard::new(tmp_path.clone());
    file.write_all(bytes).map_err(io_to_agent_err)?;
    file.sync_all().map_err(io_to_agent_err)?;
    drop(file);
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
