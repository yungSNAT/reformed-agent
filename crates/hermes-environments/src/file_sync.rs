//! File synchronization between local and remote environments.
//!
//! Provides bidirectional file sync between the local filesystem and a
//! remote `TerminalBackend`, with optional watch-and-sync capability.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hermes_core::{AgentError, TerminalBackend};
use tokio::io::AsyncWriteExt;

static ATOMIC_WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
mod optout_tests;
#[cfg(test)]
mod watcher_tests;

/// Result of a file synchronization operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SyncOutcome {
    /// Files were transferred between local and remote environments.
    Synced {
        /// Number of files transferred.
        files: usize,
    },
    /// Synchronization was skipped because file sync is disabled.
    SkippedDisabled,
}

/// Bidirectional file synchronization between local and remote environments.
pub struct FileSync {
    local_root: PathBuf,
    remote_backend: Arc<dyn TerminalBackend>,
    sync_enabled: bool,
}

impl FileSync {
    /// Create a new FileSync instance with synchronization enabled by default.
    ///
    /// - `local_root`: Root directory on the local filesystem.
    /// - `remote_backend`: A `TerminalBackend` used to read/write files remotely.
    pub fn new(local_root: PathBuf, remote_backend: Arc<dyn TerminalBackend>) -> Self {
        Self {
            local_root,
            remote_backend,
            sync_enabled: true,
        }
    }

    /// Configure whether file synchronization is enabled.
    #[must_use]
    pub fn with_sync_enabled(mut self, enabled: bool) -> Self {
        self.sync_enabled = enabled;
        self
    }

    /// Enable or disable file synchronization in place.
    pub fn set_sync_enabled(&mut self, enabled: bool) {
        self.sync_enabled = enabled;
    }

    /// Whether file synchronization is currently enabled.
    #[must_use]
    pub fn sync_enabled(&self) -> bool {
        self.sync_enabled
    }

    /// Get the local root path.
    pub fn local_root(&self) -> &Path {
        &self.local_root
    }

    /// Sync local files to the remote environment, reporting whether sync ran
    /// or was skipped because sync is disabled.
    pub async fn sync_to_remote_with_outcome(
        &self,
        paths: &[PathBuf],
    ) -> Result<SyncOutcome, AgentError> {
        if !self.sync_enabled {
            tracing::debug!("file sync disabled; skipping upload ({})", paths.len());
            return Ok(SyncOutcome::SkippedDisabled);
        }
        let files =
            transfer_to_remote(&self.local_root, self.remote_backend.as_ref(), paths).await?;
        Ok(SyncOutcome::Synced { files })
    }

    /// Sync local files to the remote environment.
    ///
    /// For each path (relative to `local_root`), reads the local file and
    /// writes it to the same relative path on the remote backend. When file
    /// sync is disabled, returns `Ok(())` without reading local files or
    /// touching the remote backend.
    pub async fn sync_to_remote(&self, paths: &[PathBuf]) -> Result<(), AgentError> {
        let _ = self.sync_to_remote_with_outcome(paths).await?;
        Ok(())
    }

    /// Sync remote files to the local environment, reporting whether sync ran
    /// or was skipped because sync is disabled.
    pub async fn sync_from_remote_with_outcome(
        &self,
        paths: &[PathBuf],
    ) -> Result<SyncOutcome, AgentError> {
        if !self.sync_enabled {
            tracing::debug!("file sync disabled; skipping download ({})", paths.len());
            return Ok(SyncOutcome::SkippedDisabled);
        }
        let files =
            transfer_from_remote(&self.local_root, self.remote_backend.as_ref(), paths).await?;
        Ok(SyncOutcome::Synced { files })
    }

    /// Sync remote files to the local environment.
    ///
    /// For each path (relative to `local_root`), reads from the remote
    /// backend and writes to the local filesystem. When file sync is disabled,
    /// returns `Ok(())` without reading from the remote backend or modifying
    /// local files.
    pub async fn sync_from_remote(&self, paths: &[PathBuf]) -> Result<(), AgentError> {
        let _ = self.sync_from_remote_with_outcome(paths).await?;
        Ok(())
    }

    /// Watch local files for changes and sync them, or return
    /// [`SyncOutcome::SkippedDisabled`] immediately when sync is disabled.
    pub async fn watch_and_sync_with_outcome(&self) -> Result<SyncOutcome, AgentError> {
        if !self.sync_enabled {
            tracing::info!("watch_and_sync skipped because file sync is disabled");
            return Ok(SyncOutcome::SkippedDisabled);
        }
        self.watch_and_sync_loop().await
    }

    /// Watch local files for changes and sync them to the remote environment.
    ///
    /// When file sync is disabled, returns `Ok(())` immediately without
    /// walking `local_root`. Otherwise runs an infinite polling loop that
    /// checks for modifications. Call from a spawned task; cancel via the
    /// returned `JoinHandle`.
    pub async fn watch_and_sync(&self) -> Result<(), AgentError> {
        let _ = self.watch_and_sync_with_outcome().await?;
        Ok(())
    }

    async fn watch_and_sync_loop(&self) -> Result<SyncOutcome, AgentError> {
        use std::collections::HashMap;

        let mut last_modified: HashMap<PathBuf, std::time::SystemTime> = HashMap::new();

        loop {
            let entries = Self::walk_dir(&self.local_root).await?;

            let mut changed = Vec::new();
            for entry in &entries {
                let meta = tokio::fs::metadata(entry).await.map_err(|e| {
                    AgentError::Io(format!("Failed to stat '{}': {}", entry.display(), e))
                })?;
                let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);

                let relative = entry
                    .strip_prefix(&self.local_root)
                    .unwrap_or(entry)
                    .to_path_buf();

                if last_modified.get(&relative) != Some(&modified) {
                    last_modified.insert(relative.clone(), modified);
                    changed.push(relative);
                }
            }

            if !changed.is_empty() {
                let count = changed.len();
                tracing::info!("watch_and_sync: {count} files changed, syncing...");
                self.sync_to_remote(&changed).await?;
            }

            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        }
    }

    async fn walk_dir(dir: &Path) -> Result<Vec<PathBuf>, AgentError> {
        let mut result = Vec::new();
        let mut stack = vec![dir.to_path_buf()];

        while let Some(current) = stack.pop() {
            let mut entries = tokio::fs::read_dir(&current).await.map_err(|e| {
                AgentError::Io(format!(
                    "Failed to read directory '{}': {}",
                    current.display(),
                    e
                ))
            })?;

            while let Some(entry) = entries
                .next_entry()
                .await
                .map_err(|e| AgentError::Io(format!("Failed to read dir entry: {}", e)))?
            {
                let path = entry.path();
                if path.is_dir() {
                    if should_descend_dir(&path) {
                        stack.push(path);
                    }
                } else {
                    result.push(path);
                }
            }
        }

        Ok(result)
    }
}

fn should_descend_dir(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    !name.starts_with('.') && name != "target" && name != "node_modules"
}

pub(crate) async fn transfer_to_remote<B: TerminalBackend + ?Sized>(
    local_root: &Path,
    remote_backend: &B,
    paths: &[PathBuf],
) -> Result<usize, AgentError> {
    for path in paths {
        let local_path = local_root.join(path);
        let content = tokio::fs::read_to_string(&local_path).await.map_err(|e| {
            AgentError::Io(format!(
                "Failed to read local file '{}': {}",
                local_path.display(),
                e
            ))
        })?;

        let remote_path = path.to_string_lossy();
        remote_backend.write_file(&remote_path, &content).await?;

        tracing::debug!("Synced to remote: {}", remote_path);
    }
    Ok(paths.len())
}

pub(crate) async fn transfer_from_remote<B: TerminalBackend + ?Sized>(
    local_root: &Path,
    remote_backend: &B,
    paths: &[PathBuf],
) -> Result<usize, AgentError> {
    for path in paths {
        let remote_path = path.to_string_lossy();
        let content = remote_backend.read_file(&remote_path, None, None).await?;

        let local_path = local_root.join(path);
        if let Some(parent) = local_path.parent() {
            tokio::fs::create_dir_all(parent).await.map_err(|e| {
                AgentError::Io(format!(
                    "Failed to create directory '{}': {}",
                    parent.display(),
                    e
                ))
            })?;
        }

        atomic_write_text(&local_path, &content).await?;

        tracing::debug!("Synced from remote: {}", remote_path);
    }
    Ok(paths.len())
}

fn atomic_temp_path(path: &Path) -> Result<PathBuf, AgentError> {
    let file_name = path
        .file_name()
        .ok_or_else(|| AgentError::Io(format!("Missing filename for '{}'", path.display())))?
        .to_string_lossy();
    let parent = path
        .parent()
        .ok_or_else(|| AgentError::Io(format!("Missing parent for '{}'", path.display())))?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let seq = ATOMIC_WRITE_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(
        ".{}.hermes-sync-{}-{}-{}.tmp",
        file_name,
        std::process::id(),
        nanos,
        seq
    )))
}

fn temp_sync_error(op: &str, tmp_path: &Path, err: std::io::Error) -> AgentError {
    AgentError::Io(format!(
        "Failed to {op} temporary sync file '{}': {err}",
        tmp_path.display()
    ))
}

async fn write_and_sync_temp(tmp_path: &Path, content: &[u8]) -> Result<(), AgentError> {
    let err = |op| move |e| temp_sync_error(op, tmp_path, e);
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp_path)
        .await
        .map_err(err("create"))?;
    file.write_all(content).await.map_err(err("write"))?;
    file.sync_all().await.map_err(err("sync"))
}

async fn atomic_write_text(path: &Path, content: &str) -> Result<(), AgentError> {
    let tmp_path = atomic_temp_path(path)?;
    let result = async {
        write_and_sync_temp(&tmp_path, content.as_bytes()).await?;

        tokio::fs::rename(&tmp_path, path).await.map_err(|e| {
            AgentError::Io(format!(
                "Failed to replace local file '{}' from '{}': {}",
                path.display(),
                tmp_path.display(),
                e
            ))
        })?;
        Ok(())
    }
    .await;

    if result.is_err() {
        let _ = tokio::fs::remove_file(&tmp_path).await;
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use hermes_core::CommandOutput;
    use std::collections::HashMap;

    pub(super) struct MockBackend {
        pub(super) files: HashMap<String, String>,
        pub(super) writes: Option<tokio::sync::mpsc::UnboundedSender<(String, String)>>,
    }

    #[async_trait]
    impl TerminalBackend for MockBackend {
        async fn execute_command(
            &self,
            _command: &str,
            _timeout: Option<u64>,
            _workdir: Option<&str>,
            _background: bool,
            _pty: bool,
        ) -> Result<CommandOutput, AgentError> {
            Ok(CommandOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
            })
        }

        async fn read_file(
            &self,
            path: &str,
            _offset: Option<u64>,
            _limit: Option<u64>,
        ) -> Result<String, AgentError> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| AgentError::Io(format!("missing mock file: {path}")))
        }

        async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError> {
            if let Some(writes) = self.writes.as_ref() {
                writes
                    .send((path.to_string(), content.to_string()))
                    .expect("test receives remote writes");
            }
            Ok(())
        }

        async fn file_exists(&self, path: &str) -> Result<bool, AgentError> {
            Ok(self.files.contains_key(path))
        }
    }

    #[tokio::test]
    async fn atomic_write_text_replaces_existing_file_and_cleans_temp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("nested").join("example.txt");
        tokio::fs::create_dir_all(target.parent().unwrap())
            .await
            .expect("mkdir");
        tokio::fs::write(&target, "old").await.expect("seed");

        atomic_write_text(&target, "new contents")
            .await
            .expect("atomic write");

        let actual = tokio::fs::read_to_string(&target).await.expect("read");
        assert_eq!(actual, "new contents");

        let mut entries = tokio::fs::read_dir(target.parent().unwrap())
            .await
            .expect("read dir");
        while let Some(entry) = entries.next_entry().await.expect("entry") {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.contains(".hermes-sync-"),
                "temporary sync file was not cleaned up: {name}"
            );
        }
    }

    #[tokio::test]
    async fn atomic_write_text_reports_a_missing_parent() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("missing").join("summary.txt");

        let result = atomic_write_text(&target, "fixture summary").await;
        assert!(matches!(
            result,
            Err(AgentError::Io(message))
                if message.starts_with("Failed to create temporary sync file")
                    && message.contains("summary.txt")
        ));
        assert!(tokio::fs::read_dir(root.path())
            .await
            .expect("read root dir")
            .next_entry()
            .await
            .expect("read root entry")
            .is_none());
    }

    #[tokio::test]
    async fn sync_from_remote_uses_atomic_local_write() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut files = HashMap::new();
        files.insert("subdir/file.txt".to_string(), "remote contents".to_string());
        let backend = Arc::new(MockBackend {
            files,
            writes: None,
        });
        assert_eq!(
            backend
                .execute_command("noop", None, None, false, false)
                .await
                .unwrap()
                .exit_code,
            0
        );
        assert!(backend.file_exists("subdir/file.txt").await.unwrap());
        let sync = FileSync::new(dir.path().to_path_buf(), backend);

        sync.sync_from_remote(&[PathBuf::from("subdir/file.txt")])
            .await
            .expect("sync");
        assert!(sync
            .sync_from_remote(&[PathBuf::from("missing.txt")])
            .await
            .is_err());

        let actual = tokio::fs::read_to_string(dir.path().join("subdir/file.txt"))
            .await
            .expect("read synced file");
        assert_eq!(actual, "remote contents");

        let no_parent = FileSync::new(
            PathBuf::new(),
            Arc::new(MockBackend {
                files: HashMap::from([(String::new(), "x".to_string())]),
                writes: None,
            }),
        );
        assert!(no_parent.sync_from_remote(&[PathBuf::new()]).await.is_err());
    }
}
