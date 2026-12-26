// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Job persistence layer for the cron scheduler.
//!
//! Provides a trait for persisting cron jobs and a file-based implementation
//! that stores jobs as JSON files in `~/.hermes/cron/`.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use rusqlite::TransactionBehavior;
use tokio::fs;

use crate::job::CronJob;

mod read_only;
mod sqlite_hardening;

pub use read_only::{read_jobs, JobFiles};

// ---------------------------------------------------------------------------
// JobPersistence trait
// ---------------------------------------------------------------------------

/// Trait for persisting cron job state.
#[async_trait]
pub trait JobPersistence: Send + Sync {
    /// Stable sibling locks for independent schedulers sharing this store.
    /// Purely in-memory implementations only need the scheduler's own mutex.
    fn coordination_dir(&self) -> Option<PathBuf> {
        None
    }

    /// Save all jobs (bulk replace).
    async fn save_jobs(&self, jobs: &[CronJob]) -> Result<(), CronPersistenceError>;

    /// Load all persisted jobs.
    async fn load_jobs(&self) -> Result<Vec<CronJob>, CronPersistenceError>;

    /// Save or update a single job.
    async fn save_job(&self, job: &CronJob) -> Result<(), CronPersistenceError>;

    /// Delete a single job by ID.
    async fn delete_job(&self, id: &str) -> Result<(), CronPersistenceError>;
}

// ---------------------------------------------------------------------------
// CronPersistenceError
// ---------------------------------------------------------------------------

/// Errors that can occur during persistence operations.
#[derive(Debug, thiserror::Error)]
pub enum CronPersistenceError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("Corrupted persistence data: {0}")]
    Corrupted(String),

    #[error("SQLite error: {0}")]
    Sqlite(String),
}

impl From<rusqlite::Error> for CronPersistenceError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// FileJobPersistence
// ---------------------------------------------------------------------------

/// File-based job persistence. Stores each job as a JSON file in `data_dir`.
///
/// Directory structure:
/// ```text
/// data_dir/
///   <job-id>.json
///   <job-id>.json
/// ```
#[derive(Debug, Clone)]
pub struct FileJobPersistence {
    data_dir: PathBuf,
}

impl FileJobPersistence {
    /// Create a new file persistence instance using the default data directory.
    ///
    /// The default location is determined by the `directories` crate:
    /// - macOS: `~/Library/Application Support/hermes/cron/`
    /// - Linux: `~/.local/share/hermes/cron/`
    /// - Windows: `C:\Users\{User}\AppData\Roaming\hermes\cron\`
    pub fn new() -> Self {
        Self {
            data_dir: default_data_dir(),
        }
    }

    /// Create a file persistence instance with a custom data directory.
    pub fn with_dir(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    /// Return the data directory path.
    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    /// Ensure the data directory exists.
    async fn ensure_dir(&self) -> Result<(), std::io::Error> {
        fs::create_dir_all(&self.data_dir).await?;
        secure_dir(&self.data_dir).await
    }

    /// Return the file path for a given job ID.
    fn job_path(&self, id: &str) -> PathBuf {
        self.data_dir.join(format!("{}.json", id))
    }

    /// Atomically write a job file by writing to a temporary file and renaming.
    ///
    /// A symlinked job file keeps its link: the temporary file is staged
    /// beside the link's target and renamed over the target.
    async fn atomic_write_job(&self, id: &str, contents: &str) -> Result<(), std::io::Error> {
        let dst = hermes_config::resolve_symlink_target(&self.job_path(id));
        // A dangling link can name a folder that does not exist yet.
        let parent = dst.parent().unwrap_or(&self.data_dir);
        fs::create_dir_all(parent).await?;
        let tmp = dst.with_file_name(format!(".{}.{}.tmp", id, uuid::Uuid::new_v4()));
        fs::write(&tmp, contents).await?;
        secure_file(&tmp).await?;
        fs::rename(&tmp, &dst).await?;
        secure_file(&dst).await?;
        Ok(())
    }
}

#[cfg(unix)]
enum OwnerOnlyKind {
    Dir,
    File,
}

#[cfg(unix)]
fn owner_only_permissions(kind: OwnerOnlyKind) -> std::fs::Permissions {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    let mode = match kind {
        OwnerOnlyKind::Dir => 0o700,
        OwnerOnlyKind::File => 0o600,
    };
    Permissions::from_mode(mode)
}

#[cfg(unix)]
async fn secure_owner_only(
    path: &std::path::Path,
    kind: OwnerOnlyKind,
) -> Result<(), std::io::Error> {
    if fs::try_exists(path).await.unwrap_or(false) {
        fs::set_permissions(path, owner_only_permissions(kind)).await?;
    }
    Ok(())
}

#[cfg(unix)]
async fn secure_dir(path: &std::path::Path) -> Result<(), std::io::Error> {
    secure_owner_only(path, OwnerOnlyKind::Dir).await
}

#[cfg(not(unix))]
async fn secure_dir(_path: &std::path::Path) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(unix)]
async fn secure_file(path: &std::path::Path) -> Result<(), std::io::Error> {
    secure_owner_only(path, OwnerOnlyKind::File).await
}

#[cfg(not(unix))]
async fn secure_file(_path: &std::path::Path) -> Result<(), std::io::Error> {
    Ok(())
}

impl Default for FileJobPersistence {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl JobPersistence for FileJobPersistence {
    fn coordination_dir(&self) -> Option<PathBuf> {
        Some(self.data_dir.join(".scheduler"))
    }

    async fn save_jobs(&self, jobs: &[CronJob]) -> Result<(), CronPersistenceError> {
        self.ensure_dir().await?;

        // Bulk save is treated as a replace operation:
        // 1) atomically write each desired job
        // 2) remove stale JSON files no longer present in `jobs`
        for job in jobs {
            check_job_name(&job.id)?;
        }
        let mut keep_ids = HashSet::new();
        for job in jobs {
            let contents = serde_json::to_string_pretty(job)?;
            self.atomic_write_job(&job.id, &contents).await?;
            keep_ids.insert(job.id.clone());
        }

        let mut entries = fs::read_dir(&self.data_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension() != Some(OsStr::new("json")) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !stem.eq_ignore_ascii_case("suggestions") && !keep_ids.contains(stem) {
                fs::remove_file(path).await?;
            }
        }
        Ok(())
    }

    async fn load_jobs(&self) -> Result<Vec<CronJob>, CronPersistenceError> {
        self.ensure_dir().await?;
        let mut jobs = Vec::new();

        let mut entries = fs::read_dir(&self.data_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if is_job_file(&path) {
                let contents = fs::read_to_string(&path).await?;
                let job = serde_json::from_str::<CronJob>(&contents).map_err(|e| {
                    CronPersistenceError::Corrupted(format!(
                        "failed to parse job file {}: {}",
                        path.display(),
                        e
                    ))
                })?;
                jobs.push(job);
            }
        }

        Ok(jobs)
    }

    async fn save_job(&self, job: &CronJob) -> Result<(), CronPersistenceError> {
        check_job_name(&job.id)?;
        self.ensure_dir().await?;
        let contents = serde_json::to_string_pretty(job)?;
        self.atomic_write_job(&job.id, &contents).await?;
        Ok(())
    }

    async fn delete_job(&self, id: &str) -> Result<(), CronPersistenceError> {
        check_job_name(id)?;
        let path = self.job_path(id);
        if fs::try_exists(&path).await.unwrap_or(false) {
            fs::remove_file(path).await?;
        }
        Ok(())
    }
}

/// Whether `path` is named as a job file: `*.json` but not the suggestions catalogue.
fn is_job_file(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "json")
        && !path
            .file_stem()
            .and_then(OsStr::to_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("suggestions"))
}

fn check_job_name(id: &str) -> Result<(), CronPersistenceError> {
    if id.eq_ignore_ascii_case("suggestions") {
        return Err(CronPersistenceError::Corrupted(
            "reserved catalogue filename".into(),
        ));
    }
    Ok(())
}

/// Return the user's data directory for Hermes.
///
/// On macOS: ~/Library/Application Support/hermes
/// On Linux: ~/.local/share/hermes
/// On Windows: C:\Users\{User}\AppData\Roaming\hermes
fn default_data_dir() -> PathBuf {
    directories::ProjectDirs::from("", "hermes", "hermes")
        .map(|p| p.data_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
        .join("cron")
}

// ---------------------------------------------------------------------------
// SqliteJobPersistence
// ---------------------------------------------------------------------------

/// SQLite-based job persistence. Stores all jobs in a single `cron_jobs` table.
///
/// This is more robust than file-based persistence for concurrent access
/// and provides atomic operations.
#[derive(Debug)]
pub struct SqliteJobPersistence {
    db_path: PathBuf,
}

impl SqliteJobPersistence {
    /// Create a new SQLite persistence instance using the default data directory.
    pub fn new() -> Self {
        let dir = default_data_dir();
        Self {
            db_path: dir.join("cron_jobs.db"),
        }
    }

    /// Create a SQLite persistence instance with a custom database path.
    pub fn with_path(db_path: PathBuf) -> Self {
        Self { db_path }
    }

    /// Open a hardened WAL connection and ensure the schema exists.
    fn open_connection(&self) -> Result<rusqlite::Connection, CronPersistenceError> {
        sqlite_hardening::open_hardened_connection(&self.db_path)
    }
}

impl Default for SqliteJobPersistence {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl JobPersistence for SqliteJobPersistence {
    fn coordination_dir(&self) -> Option<PathBuf> {
        let mut dir = self.db_path.clone();
        dir.add_extension("scheduler");
        Some(dir)
    }

    async fn save_jobs(&self, jobs: &[CronJob]) -> Result<(), CronPersistenceError> {
        let mut conn = self.open_connection()?;

        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Clear existing and re-insert all
        tx.execute("DELETE FROM cron_jobs", [])?;

        for job in jobs {
            let data = serde_json::to_string(job)?;
            tx.execute(
                "INSERT INTO cron_jobs (id, data) VALUES (?1, ?2)",
                rusqlite::params![job.id, data],
            )?;
        }

        tx.commit()?;

        Ok(())
    }

    async fn load_jobs(&self) -> Result<Vec<CronJob>, CronPersistenceError> {
        let conn = self.open_connection()?;

        let mut stmt = conn.prepare("SELECT data FROM cron_jobs")?;

        let mut rows = stmt.query([])?;
        let mut jobs = Vec::new();
        while let Some(row) = rows.next()? {
            let data: String = row.get(0)?;
            let job = serde_json::from_str::<CronJob>(&data).map_err(|e| {
                CronPersistenceError::Corrupted(format!("failed to parse sqlite cron job row: {e}"))
            })?;
            jobs.push(job);
        }

        Ok(jobs)
    }

    async fn save_job(&self, job: &CronJob) -> Result<(), CronPersistenceError> {
        let conn = self.open_connection()?;
        let data = serde_json::to_string(job)?;

        conn.execute(
            "INSERT OR REPLACE INTO cron_jobs (id, data) VALUES (?1, ?2)",
            rusqlite::params![job.id, data],
        )?;

        Ok(())
    }

    async fn delete_job(&self, id: &str) -> Result<(), CronPersistenceError> {
        let conn = self.open_connection()?;

        conn.execute("DELETE FROM cron_jobs WHERE id = ?1", rusqlite::params![id])?;

        Ok(())
    }
}

#[cfg(test)]
mod tests;
