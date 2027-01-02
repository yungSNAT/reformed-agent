// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tracing::warn;

use super::{
    api_error, sse_http_header, wait_for_run_event_snapshot, write_json, ApiServerRuntime,
    RunRecord, RunStore, HTTP_BAD_REQUEST, HTTP_NOT_FOUND,
};

pub(super) const DEFAULT_MAX_PERSISTED_RUNS: usize = 256;
const MAX_IDENTIFIER_LEN: usize = 128;
const RUN_STORE_FILENAME: &str = "api_runs.json";
const RUN_STORE_SCHEMA_VERSION: u32 = 1;
const MAX_RUN_STORE_BYTES: u64 = 4_194_304;

#[derive(Debug, Serialize, Deserialize)]
struct PersistedRunStore {
    version: u32,
    runs: Vec<RunRecord>,
}

pub(super) struct ValidatedIds {
    pub(super) session_id: Option<String>,
    pub(super) user_id: String,
    pub(super) conversation: Option<String>,
    pub(super) previous_response_id: Option<String>,
}

pub(super) fn default_run_store_path() -> PathBuf {
    hermes_config::paths::hermes_home().join(RUN_STORE_FILENAME)
}

fn validate_raw_id<'a>(field: &str, value: &'a str) -> Result<&'a str, String> {
    if value.len() > MAX_IDENTIFIER_LEN {
        return Err(format!(
            "Invalid {field}: exceeds {MAX_IDENTIFIER_LEN} bytes"
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("Invalid {field}: contains control characters"));
    }
    Ok(value.trim())
}

fn validate_non_empty_id(field: &str, trimmed: &str) -> Result<String, String> {
    if trimmed == "."
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
    {
        return Err(format!(
            "Invalid {field}: contains forbidden path characters"
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_optional_id(field: &str, raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = validate_raw_id(field, value)?;
    if trimmed.is_empty() {
        return Err(format!("Invalid {field}: must not be empty"));
    }
    validate_non_empty_id(field, trimmed).map(Some)
}

fn validate_optional_user_id(raw: Option<&str>) -> Result<String, String> {
    let Some(value) = raw else {
        return Ok("api-client".to_string());
    };
    let trimmed = validate_raw_id("user", value)?;
    if trimmed.is_empty() {
        return Ok("api-client".to_string());
    }
    validate_non_empty_id("user", trimmed)
}

pub(super) async fn validate_or_bad_request(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    session_id: Option<&str>,
    user: Option<&str>,
    conversation: Option<&str>,
    previous_response_id: Option<&str>,
) -> Result<Option<ValidatedIds>, Box<dyn std::error::Error + Send + Sync>> {
    let validated = (|| -> Result<ValidatedIds, String> {
        Ok(ValidatedIds {
            session_id: validate_optional_id("session_id", session_id)?,
            user_id: validate_optional_user_id(user)?,
            conversation: validate_optional_id("conversation", conversation)?,
            previous_response_id: validate_optional_id(
                "previous_response_id",
                previous_response_id,
            )?,
        })
    })();
    match validated {
        Ok(ids) => Ok(Some(ids)),
        Err(msg) => {
            write_json(
                writer,
                HTTP_BAD_REQUEST,
                &api_error(msg, "invalid_request_error", 400),
            )
            .await?;
            Ok(None)
        }
    }
}

fn parse_last_event_id(raw: Option<&str>) -> Result<Option<u64>, &'static str> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return Err("Invalid Last-Event-ID header");
    }
    trimmed
        .parse::<u64>()
        .map(Some)
        .map_err(|_| "Invalid Last-Event-ID header")
}

fn event_sequence(event: &serde_json::Value, idx: usize) -> u64 {
    event["seq"].as_u64().unwrap_or(idx as u64 + 1)
}

fn format_run_events_sse(record: &RunRecord, last_event_id: Option<u64>) -> String {
    let mut out = String::new();
    for (idx, event) in record.events.iter().enumerate() {
        let seq = event_sequence(event, idx);
        if last_event_id.is_some_and(|after| seq <= after) {
            continue;
        }
        let event_type = event["type"]
            .as_str()
            .unwrap_or("run.event")
            .replace(['\r', '\n'], "");
        out.push_str("id: ");
        out.push_str(&seq.to_string());
        out.push('\n');
        out.push_str("event: ");
        out.push_str(&event_type);
        out.push('\n');
        out.push_str("data: ");
        out.push_str(&event.to_string());
        out.push_str("\n\n");
    }
    out.push_str("data: [DONE]\n\n");
    out
}

pub(super) async fn handle_get_run_events(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    runtime: &ApiServerRuntime,
    run_id: &str,
    last_event_id_header: Option<&str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncWriteExt;

    let last_event_id = match parse_last_event_id(last_event_id_header) {
        Ok(id) => id,
        Err(message) => {
            write_json(
                writer,
                HTTP_BAD_REQUEST,
                &api_error(message, "invalid_request_error", 400),
            )
            .await?;
            return Ok(());
        }
    };
    let record = wait_for_run_event_snapshot(runtime.run_store.clone(), run_id).await;
    if let Some(record) = record {
        let header = sse_http_header();
        writer.write_all(header.as_bytes()).await?;
        let data = format_run_events_sse(&record, last_event_id);
        writer.write_all(data.as_bytes()).await?;
    } else {
        write_json(
            writer,
            HTTP_NOT_FOUND,
            &api_error("Run not found", "not_found", 404),
        )
        .await?;
    }
    Ok(())
}

fn read_run_store_bytes(path: &Path, max_bytes: u64) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read as _;

    match std::fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }
    let (file, _) = hermes_config::open_regular_file_no_follow(path, path)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err.to_string()))?;
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "run store exceeded size limit",
        ));
    }
    Ok(Some(bytes))
}

impl RunStore {
    pub(super) fn with_limits(max_runs: usize, storage_path: Option<PathBuf>) -> Self {
        Self {
            records: HashMap::new(),
            order: VecDeque::new(),
            notifiers: HashMap::new(),
            max_runs: max_runs.max(1),
            storage_path,
        }
    }

    pub(super) fn load_from_path(path: PathBuf, max_runs: usize) -> Self {
        Self::load_from_path_with_caps(path, max_runs, MAX_RUN_STORE_BYTES)
    }

    fn load_from_path_with_caps(path: PathBuf, max_runs: usize, max_bytes: u64) -> Self {
        let mut store = Self::with_limits(max_runs, Some(path.clone()));
        let bytes = match read_run_store_bytes(&path, max_bytes) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return store,
            Err(err) => {
                warn!(path = %path.display(), error = %err, "Ignoring unusable API run store");
                store.storage_path = None;
                return store;
            }
        };
        let persisted = match serde_json::from_slice::<PersistedRunStore>(&bytes) {
            Ok(data) if data.version == RUN_STORE_SCHEMA_VERSION => data,
            Ok(data) => {
                warn!(
                    version = data.version,
                    "Ignoring API run store with unsupported schema version"
                );
                store.storage_path = None;
                return store;
            }
            Err(err) => {
                warn!(path = %path.display(), error = %err, "Ignoring corrupt API run store");
                store.storage_path = None;
                return store;
            }
        };
        if store.recover_loaded_runs(persisted.runs) {
            store.persist_if_configured();
        }
        store
    }

    fn recover_loaded_runs(&mut self, runs: Vec<RunRecord>) -> bool {
        let mut recovered_active = false;
        let now = jiff::Timestamp::now().as_second();
        for mut record in runs {
            if record.is_active() {
                record.status = "failed".to_string();
                record.completed_at = Some(now);
                record.push_event(
                    "run.failed",
                    Some(serde_json::json!({"error": "Run interrupted by server restart"})),
                );
                recovered_active = true;
            }
            let run_id = record.run_id.clone();
            self.notifiers
                .insert(run_id.clone(), Arc::new(Notify::new()));
            self.records.insert(run_id.clone(), record);
            self.order.retain(|existing| existing != &run_id);
            self.order.push_back(run_id);
        }
        self.evict_if_needed();
        recovered_active
    }

    fn evict_one(&mut self) {
        let victim_idx = self
            .order
            .iter()
            .position(|id| self.records.get(id).is_some_and(RunRecord::is_terminal))
            .unwrap_or(0);
        let evicted_id = self
            .order
            .remove(victim_idx)
            .expect("order non-empty during eviction");
        self.records.remove(&evicted_id);
        if let Some(notifier) = self.notifiers.remove(&evicted_id) {
            notifier.notify_waiters();
        }
    }

    pub(super) fn evict_if_needed(&mut self) {
        for _ in 0..self.order.len().saturating_sub(self.max_runs) {
            self.evict_one();
        }
    }

    fn encode_snapshot(&self) -> std::io::Result<Vec<u8>> {
        let runs: Vec<RunRecord> = self
            .order
            .iter()
            .filter_map(|id| self.records.get(id).cloned())
            .collect();
        let payload = PersistedRunStore {
            version: RUN_STORE_SCHEMA_VERSION,
            runs,
        };
        serde_json::to_vec(&payload).map_err(std::io::Error::other)
    }

    fn encode_bounded_snapshot(&mut self, max_bytes: u64) -> std::io::Result<Option<Vec<u8>>> {
        for _ in 0..self.order.len().saturating_sub(1) {
            let bytes = self.encode_snapshot()?;
            if bytes.len() as u64 <= max_bytes {
                return Ok(Some(bytes));
            }
            self.evict_one();
        }
        let bytes = self.encode_snapshot()?;
        Ok((bytes.len() as u64 <= max_bytes).then_some(bytes))
    }

    pub(super) fn persist_if_configured(&mut self) {
        self.persist_with_cap(MAX_RUN_STORE_BYTES);
    }

    fn persist_with_cap(&mut self, max_bytes: u64) {
        let Some(path) = self.storage_path.clone() else {
            return;
        };
        let result = (|| -> std::io::Result<()> {
            let bytes = self.encode_snapshot()?;
            if bytes.len() as u64 <= max_bytes {
                hermes_config::atomic_write_owner_only(&path, &bytes)
                    .map_err(std::io::Error::other)?;
                return Ok(());
            }

            let mut bounded = self.clone();
            let Some(bytes) = bounded.encode_bounded_snapshot(max_bytes)? else {
                return Ok(());
            };
            hermes_config::atomic_write_owner_only(&path, &bytes).map_err(std::io::Error::other)?;
            *self = bounded;
            Ok(())
        })();
        if let Err(err) = result {
            warn!(path = %path.display(), error = %err, "Failed to persist API run store");
        }
    }
}

#[cfg(test)]
#[path = "run_persistence_tests.rs"]
mod tests;
