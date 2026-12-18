//! Durable Telegram polling checkpoint and backlog-gap continuity tracking.
//!
//! Persists the timestamp of the last successful `getUpdates` poll separately
//! from `last_update_id`, throttled during steady-state empty polls so idle
//! long-polling avoids unnecessary disk writes while still detecting >24h
//! outages without ever resetting `last_update_id`.

use std::fmt::Display;
use std::io;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use sha2::Digest;
use sha2::Sha256;
use tokio::io::AsyncReadExt;
use tracing::warn;

/// Minimum interval between disk writes during steady-state empty polls.
pub(in crate::platforms::telegram) const POLL_CHECKPOINT_THROTTLE_MS: i64 = 60_000;

/// Telegram server retention horizon (24 hours) for undelivered bot updates.
/// Gaps strictly exceeding this threshold indicate possible server-side expiry.
pub(in crate::platforms::telegram) const POLL_BACKLOG_GAP_THRESHOLD_MS: i64 = 24 * 60 * 60 * 1_000;

/// Schema version written to the on-disk checkpoint file.
const CHECKPOINT_VERSION: u32 = 1;

/// Upper bound on checkpoint file bytes read into memory.
const MAX_CHECKPOINT_BYTES: usize = 16 * 1024;

const fn checkpoint_version() -> u32 {
    CHECKPOINT_VERSION
}

/// Returns whether a Telegram `update_id` is in the valid non-negative range
/// that can safely advance `next_offset = update_id + 1`.
#[must_use]
pub(in crate::platforms::telegram) fn is_valid_update_id(id: i64) -> bool {
    (0..i64::MAX).contains(&id)
}

/// Returns the current Unix epoch time in milliseconds, clamped to at least 1.
#[must_use]
pub(in crate::platforms::telegram) fn unix_time_ms() -> i64 {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(duration.as_millis())
        .unwrap_or(i64::MAX)
        .max(1)
}

/// Persisted Telegram polling state with separate update-offset and poll-time
/// tracking.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(in crate::platforms::telegram) struct TelegramPollCheckpoint {
    #[serde(default = "checkpoint_version")]
    pub version: u32,
    #[serde(default)]
    pub last_update_id: Option<i64>,
    #[serde(default)]
    pub last_successful_poll_ms: Option<i64>,
}

impl Default for TelegramPollCheckpoint {
    fn default() -> Self {
        Self {
            version: CHECKPOINT_VERSION,
            last_update_id: None,
            last_successful_poll_ms: None,
        }
    }
}

/// Detected >24h gap between successful `getUpdates` polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::platforms::telegram) struct TelegramPollGap {
    pub last_successful_poll_ms: i64,
    pub resumed_at_ms: i64,
    pub elapsed_ms: i64,
    pub preserved_last_update_id: Option<i64>,
}

/// Result of loading a persisted polling checkpoint on startup or resume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::platforms::telegram) struct TelegramPollLoadOutcome {
    pub checkpoint: TelegramPollCheckpoint,
    pub gap: Option<TelegramPollGap>,
    pub recovered_corrupt: bool,
}

/// Result of recording a successful `getUpdates` poll.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::platforms::telegram) struct TelegramPollRecordOutcome {
    pub persisted: bool,
    pub gap: Option<TelegramPollGap>,
    pub persist_error: Option<String>,
}

impl TelegramPollCheckpoint {
    /// Validates checkpoint schema version and field bounds.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.version == CHECKPOINT_VERSION
            && self.last_update_id.is_none_or(is_valid_update_id)
            && self.last_successful_poll_ms.is_none_or(|ts| ts > 0)
    }

    /// Computes the next Telegram `getUpdates` offset (`last_update_id + 1`)
    /// without resetting continuity.
    #[must_use]
    pub fn next_poll_offset(&self) -> Option<i64> {
        self.last_update_id
            .filter(|id| is_valid_update_id(*id))
            .and_then(|id| id.checked_add(1))
    }

    /// Detects whether elapsed time since `last_successful_poll_ms` strictly
    /// exceeds Telegram's 24-hour retention window while preserving
    /// `last_update_id`.
    #[must_use]
    pub fn detect_gap(&self, now_ms: i64) -> Option<TelegramPollGap> {
        let last_ms = self.last_successful_poll_ms?;
        let elapsed_ms = now_ms.saturating_sub(last_ms);
        (elapsed_ms > POLL_BACKLOG_GAP_THRESHOLD_MS).then_some(TelegramPollGap {
            last_successful_poll_ms: last_ms,
            resumed_at_ms: now_ms,
            elapsed_ms,
            preserved_last_update_id: self.last_update_id,
        })
    }
}

/// Logs a structured warning when a >24h polling gap is detected.
pub(in crate::platforms::telegram) fn log_poll_gap(gap: &TelegramPollGap) {
    let gap_secs = gap.elapsed_ms / 1_000;
    warn!(
        last_successful_poll_ms = gap.last_successful_poll_ms,
        resumed_at_ms = gap.resumed_at_ms,
        gap_secs,
        preserved_last_update_id = ?gap.preserved_last_update_id,
        "Telegram polling resumed after a gap exceeding 24h; older updates may have expired server-side; preserving last_update_id offset"
    );
}

/// Derives a per-bot checkpoint path under `hermes_home` without embedding the
/// raw bot token in the filename.
#[must_use]
pub(in crate::platforms::telegram) fn poll_checkpoint_path(
    hermes_home: &Path,
    token: &str,
) -> PathBuf {
    let fingerprint = token_fingerprint(token);
    hermes_home
        .join("gateway")
        .join("telegram")
        .join(format!("poll-checkpoint-{fingerprint}.json"))
}

#[must_use]
fn token_fingerprint(token: &str) -> String {
    use std::fmt::Write as _;

    let digest = Sha256::digest(token.as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Returns whether the tracker should write the checkpoint to disk now.
///
/// Advances in `last_update_id` always persist immediately. Steady-state empty
/// polls persist at most once per `POLL_CHECKPOINT_THROTTLE_MS` (60 seconds),
/// or immediately if no poll timestamp has been persisted yet or if the wall
/// clock moved backwards.
#[must_use]
pub(in crate::platforms::telegram) fn should_persist_checkpoint(
    persisted: &TelegramPollCheckpoint,
    next_update_id: Option<i64>,
    now_ms: i64,
) -> bool {
    if next_update_id != persisted.last_update_id {
        return true;
    }
    let Some(saved_ms) = persisted.last_successful_poll_ms else {
        return true;
    };
    let elapsed_ms = now_ms.saturating_sub(saved_ms);
    !(0..POLL_CHECKPOINT_THROTTLE_MS).contains(&elapsed_ms)
}

#[must_use]
fn merge_last_update_id(existing: Option<i64>, observed: Option<i64>) -> Option<i64> {
    let observed = observed.filter(|id| is_valid_update_id(*id));
    match (existing, observed) {
        (Some(prev), Some(next)) => Some(prev.max(next)),
        (Some(prev), None) => Some(prev),
        (None, Some(next)) => Some(next),
        (None, None) => None,
    }
}

#[must_use]
fn encode_checkpoint(checkpoint: &TelegramPollCheckpoint) -> Vec<u8> {
    let mut map = serde_json::Map::new();
    map.insert(
        "version".into(),
        serde_json::Value::from(checkpoint.version),
    );
    if let Some(id) = checkpoint.last_update_id {
        map.insert("last_update_id".into(), serde_json::Value::from(id));
    }
    if let Some(ts) = checkpoint.last_successful_poll_ms {
        map.insert(
            "last_successful_poll_ms".into(),
            serde_json::Value::from(ts),
        );
    }
    let mut rendered = serde_json::Value::Object(map).to_string();
    rendered.push('\n');
    rendered.into_bytes()
}

fn parse_checkpoint_bytes(bytes: &[u8]) -> Result<TelegramPollCheckpoint, String> {
    if bytes.len() > MAX_CHECKPOINT_BYTES {
        return Err(format!("checkpoint exceeds {MAX_CHECKPOINT_BYTES} bytes"));
    }
    let checkpoint: TelegramPollCheckpoint =
        serde_json::from_slice(bytes).map_err(|err| format!("invalid checkpoint JSON: {err}"))?;
    if !checkpoint.is_valid() {
        return Err("checkpoint failed field validation".to_string());
    }
    Ok(checkpoint)
}

enum CheckpointRead {
    Missing,
    Valid(TelegramPollCheckpoint),
    Corrupt(String),
}

async fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, io::Error> {
    let file = tokio::fs::File::open(path).await?;
    let mut bytes = Vec::new();
    let limit = (max_bytes + 1) as u64;
    file.take(limit).read_to_end(&mut bytes).await?;
    Ok(bytes)
}

async fn read_checkpoint_file(path: &Path) -> CheckpointRead {
    match read_file_bounded(path, MAX_CHECKPOINT_BYTES).await {
        Ok(bytes) => match parse_checkpoint_bytes(&bytes) {
            Ok(checkpoint) => CheckpointRead::Valid(checkpoint),
            Err(reason) => CheckpointRead::Corrupt(reason),
        },
        Err(err) if err.kind() == ErrorKind::NotFound => CheckpointRead::Missing,
        Err(err) => CheckpointRead::Corrupt(format!("failed to read checkpoint: {err}")),
    }
}

fn flatten_blocking_result<E: Display>(
    result: Result<Result<(), String>, E>,
) -> Result<(), String> {
    match result {
        Ok(inner) => inner,
        Err(err) => Err(format!("poll checkpoint write task failed: {err}")),
    }
}

async fn persist_checkpoint_file(path: PathBuf, bytes: Vec<u8>) -> Result<(), String> {
    let result = tokio::task::spawn_blocking(move || {
        hermes_config::atomic_write_owner_only(&path, &bytes).map_err(|err| err.to_string())
    })
    .await;
    flatten_blocking_result(result)
}

/// Manages loading, throttling, atomic persistence, and >24h gap detection for
/// a Telegram bot's polling checkpoint.
#[derive(Debug)]
pub(in crate::platforms::telegram) struct TelegramPollCheckpointTracker {
    path: PathBuf,
    persisted: TelegramPollCheckpoint,
    current: TelegramPollCheckpoint,
    reported_gap_from_ms: Option<i64>,
}

impl TelegramPollCheckpointTracker {
    /// Creates a tracker stored in the default `hermes_home` location for the
    /// given bot token.
    #[must_use]
    pub fn for_token(token: &str) -> Self {
        Self::at_path(poll_checkpoint_path(&hermes_config::hermes_home(), token))
    }

    /// Creates a tracker backed by an explicit checkpoint file path.
    #[must_use]
    pub fn at_path(path: PathBuf) -> Self {
        Self {
            path,
            persisted: TelegramPollCheckpoint::default(),
            current: TelegramPollCheckpoint::default(),
            reported_gap_from_ms: None,
        }
    }

    /// Returns the checkpoint file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the latest in-memory checkpoint state.
    #[cfg(test)]
    #[must_use]
    pub fn checkpoint(&self) -> &TelegramPollCheckpoint {
        &self.current
    }

    /// Returns the last checkpoint state confirmed written to disk.
    #[cfg(test)]
    #[must_use]
    pub fn persisted_checkpoint(&self) -> &TelegramPollCheckpoint {
        &self.persisted
    }

    /// Loads any existing checkpoint at `now_ms`, recovering cleanly from
    /// missing or corrupt files and detecting >24h backlog gaps without
    /// discarding `last_update_id`.
    pub async fn load_at(&mut self, now_ms: i64) -> TelegramPollLoadOutcome {
        let now_ms = now_ms.max(1);
        match read_checkpoint_file(&self.path).await {
            CheckpointRead::Missing => self.reset_fresh(false),
            CheckpointRead::Corrupt(reason) => {
                let checkpoint_path = self.path.display();
                warn!(
                    path = %checkpoint_path,
                    reason = %reason,
                    "Recovering from corrupt Telegram poll checkpoint; starting fresh"
                );
                self.reset_fresh(true)
            }
            CheckpointRead::Valid(checkpoint) => {
                let gap = checkpoint.detect_gap(now_ms);
                self.reported_gap_from_ms = gap.map(|entry| entry.last_successful_poll_ms);
                self.persisted = checkpoint.clone();
                self.current = checkpoint.clone();
                TelegramPollLoadOutcome {
                    checkpoint,
                    gap,
                    recovered_corrupt: false,
                }
            }
        }
    }

    /// Records a successful `getUpdates` poll at `now_ms`, checking for an
    /// unreported >24h gap and persisting atomically when the update cursor
    /// advanced or the 60-second steady-state throttle window elapsed.
    pub async fn record_successful_poll_at(
        &mut self,
        observed_last_update_id: Option<i64>,
        now_ms: i64,
    ) -> TelegramPollRecordOutcome {
        let now_ms = now_ms.max(1);
        let gap = self
            .current
            .detect_gap(now_ms)
            .filter(|entry| self.reported_gap_from_ms != Some(entry.last_successful_poll_ms));
        let next_update_id =
            merge_last_update_id(self.current.last_update_id, observed_last_update_id);

        self.current.last_update_id = next_update_id;
        self.current.last_successful_poll_ms = Some(now_ms);
        self.reported_gap_from_ms = None;

        if !should_persist_checkpoint(&self.persisted, next_update_id, now_ms) {
            return TelegramPollRecordOutcome {
                persisted: false,
                gap,
                persist_error: None,
            };
        }

        let bytes = encode_checkpoint(&self.current);
        match persist_checkpoint_file(self.path.clone(), bytes).await {
            Ok(()) => {
                self.persisted = self.current.clone();
                TelegramPollRecordOutcome {
                    persisted: true,
                    gap,
                    persist_error: None,
                }
            }
            Err(err) => TelegramPollRecordOutcome {
                persisted: false,
                gap,
                persist_error: Some(err),
            },
        }
    }

    fn reset_fresh(&mut self, recovered_corrupt: bool) -> TelegramPollLoadOutcome {
        let fresh = TelegramPollCheckpoint::default();
        self.persisted = fresh.clone();
        self.current = fresh.clone();
        self.reported_gap_from_ms = None;
        TelegramPollLoadOutcome {
            checkpoint: fresh,
            gap: None,
            recovered_corrupt,
        }
    }
}

#[cfg(test)]
#[path = "poll_checkpoint_tests.rs"]
mod tests;
