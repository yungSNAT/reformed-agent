//! Automatic pre/post-command file synchronization controls for SSH backends.

use std::path::{Path, PathBuf};

use hermes_core::{AgentError, TerminalBackend};

use crate::file_sync::{transfer_from_remote, transfer_to_remote, SyncOutcome};

/// Configuration for automatic local/remote file synchronization around SSH
/// command execution.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SshAutoSyncSpec {
    /// Local workspace root directory for relative sync paths.
    pub local_root: PathBuf,
    /// Relative paths uploaded from local to remote before command execution.
    pub upload_paths: Vec<PathBuf>,
    /// Relative paths downloaded from remote to local after command execution.
    pub download_paths: Vec<PathBuf>,
}

impl SshAutoSyncSpec {
    /// Create an automatic sync specification rooted at `local_root` with empty
    /// upload and download path lists.
    #[must_use]
    pub fn new(local_root: PathBuf) -> Self {
        Self {
            local_root,
            upload_paths: Vec::new(),
            download_paths: Vec::new(),
        }
    }

    /// Configure relative paths to upload before command execution.
    #[must_use]
    pub fn with_upload_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.upload_paths = paths;
        self
    }

    /// Configure relative paths to download after command execution.
    #[must_use]
    pub fn with_download_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.download_paths = paths;
        self
    }
}

enum SyncDirection {
    Upload,
    Download,
}

async fn run_sync_with<B: TerminalBackend + ?Sized>(
    direction: SyncDirection,
    sync_enabled: bool,
    local_root: &Path,
    backend: &B,
    paths: &[PathBuf],
) -> Result<SyncOutcome, AgentError> {
    if !sync_enabled {
        let label = match direction {
            SyncDirection::Upload => "upload to remote",
            SyncDirection::Download => "download from remote",
        };
        let count = paths.len();
        tracing::debug!("ssh_sync_files disabled; skipping {label} ({count})");
        return Ok(SyncOutcome::SkippedDisabled);
    }
    let files = match direction {
        SyncDirection::Upload => transfer_to_remote(local_root, backend, paths).await?,
        SyncDirection::Download => transfer_from_remote(local_root, backend, paths).await?,
    };
    Ok(SyncOutcome::Synced { files })
}

pub(crate) async fn sync_files_to_remote_with<B: TerminalBackend + ?Sized>(
    sync_enabled: bool,
    local_root: &Path,
    backend: &B,
    paths: &[PathBuf],
) -> Result<SyncOutcome, AgentError> {
    run_sync_with(
        SyncDirection::Upload,
        sync_enabled,
        local_root,
        backend,
        paths,
    )
    .await
}

pub(crate) async fn sync_files_from_remote_with<B: TerminalBackend + ?Sized>(
    sync_enabled: bool,
    local_root: &Path,
    backend: &B,
    paths: &[PathBuf],
) -> Result<SyncOutcome, AgentError> {
    run_sync_with(
        SyncDirection::Download,
        sync_enabled,
        local_root,
        backend,
        paths,
    )
    .await
}

pub(crate) async fn sync_before_command_with<B: TerminalBackend + ?Sized>(
    sync_enabled: bool,
    auto_sync: Option<&SshAutoSyncSpec>,
    backend: &B,
) -> Result<SyncOutcome, AgentError> {
    let Some(spec) = auto_sync else {
        return Ok(SyncOutcome::Synced { files: 0 });
    };
    sync_files_to_remote_with(sync_enabled, &spec.local_root, backend, &spec.upload_paths).await
}

pub(crate) async fn sync_after_command_with<B: TerminalBackend + ?Sized>(
    sync_enabled: bool,
    auto_sync: Option<&SshAutoSyncSpec>,
    backend: &B,
) -> Result<SyncOutcome, AgentError> {
    let Some(spec) = auto_sync else {
        return Ok(SyncOutcome::Synced { files: 0 });
    };
    sync_files_from_remote_with(
        sync_enabled,
        &spec.local_root,
        backend,
        &spec.download_paths,
    )
    .await
}
