//! Persistent registry of delivery targets confirmed unreachable by a platform.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::{debug, info, warn};

use hermes_core::errors::{GatewayError, SendErrorKind};

use super::normalize_platform;

const DEAD_TARGETS_FILE: &str = "dead_targets.json";
pub(super) const MAX_DEAD_TARGETS_BYTES: u64 = 1024 * 1024;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct DeadTargetEntry {
    platform: String,
    chat_id: String,
    reason: String,
    marked_at_unix: u64,
}

/// Persistent, best-effort registry of delivery targets that a platform has
/// confirmed unreachable, such as deleted groups or blocked bots.
#[derive(Clone)]
pub struct DeadTargetRegistry {
    path: PathBuf,
    pub(super) entries: Arc<std::sync::Mutex<HashMap<String, DeadTargetEntry>>>,
}

impl DeadTargetRegistry {
    pub fn new() -> Self {
        Self::with_path(
            hermes_config::hermes_home()
                .join("gateway")
                .join(DEAD_TARGETS_FILE),
        )
    }

    pub fn with_path(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let entries = load_dead_targets(&path);
        Self {
            path,
            entries: Arc::new(std::sync::Mutex::new(entries)),
        }
    }

    pub fn is_dead_error_kind(kind: SendErrorKind) -> bool {
        matches!(kind, SendErrorKind::Forbidden | SendErrorKind::NotFound)
    }

    pub fn is_dead(&self, platform: &str, chat_id: &str) -> bool {
        let key = dead_target_key(platform, chat_id);
        self.entries
            .lock()
            .map(|entries| entries.contains_key(&key))
            .unwrap_or(false)
    }

    pub fn mark_dead(&self, platform: &str, chat_id: &str, reason: impl Into<String>) -> bool {
        let key = dead_target_key(platform, chat_id);
        let entry = DeadTargetEntry {
            platform: normalize_platform(platform),
            chat_id: chat_id.trim().to_string(),
            reason: reason.into().chars().take(240).collect(),
            marked_at_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        };
        let Ok(mut entries) = self.entries.lock() else {
            return false;
        };
        let inserted = entries.insert(key.clone(), entry).is_none();
        flush_dead_targets(&self.path, &entries);
        if inserted {
            warn!(
                target = %key,
                "Marked delivery target as confirmed dead; future deliveries will be skipped"
            );
        }
        inserted
    }

    pub fn clear(&self, platform: &str, chat_id: &str) -> bool {
        let key = dead_target_key(platform, chat_id);
        let Ok(mut entries) = self.entries.lock() else {
            return false;
        };
        let removed = entries.remove(&key).is_some();
        if removed {
            flush_dead_targets(&self.path, &entries);
            info!(
                target = %key,
                "Cleared confirmed-dead delivery target after successful send"
            );
        }
        removed
    }

    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .map(|entries| entries.len())
            .unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for DeadTargetRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn dead_target_key(platform: &str, chat_id: &str) -> String {
    format!("{}:{}", normalize_platform(platform), chat_id.trim())
}

pub(super) fn read_regular_file_bounded(path: &Path, max_bytes: u64) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    file.metadata().ok().filter(|m| m.file_type().is_file())?;
    let mut buf = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn load_dead_targets(path: &Path) -> HashMap<String, DeadTargetEntry> {
    let Some(text) = read_regular_file_bounded(path, MAX_DEAD_TARGETS_BYTES) else {
        return HashMap::new();
    };
    serde_json::from_str::<HashMap<String, DeadTargetEntry>>(&text).unwrap_or_default()
}

pub(super) fn flush_dead_targets(path: &Path, entries: &HashMap<String, DeadTargetEntry>) {
    let Some(parent) = path.parent() else {
        return;
    };
    if let Err(err) = std::fs::create_dir_all(parent) {
        debug!(path = %parent.display(), error = %err, "Failed to create dead-target registry directory");
        return;
    }
    if let Err(err) = serde_json::to_vec_pretty(entries)
        .map_err(|err| err.to_string())
        .and_then(|bytes| {
            hermes_config::atomic_write_bytes(path, &bytes).map_err(|err| err.to_string())
        })
    {
        debug!(path = %path.display(), error = %err, "Failed to write dead-target registry");
    }
}

fn is_thread_or_message_not_found(error_text: &str) -> bool {
    let lower = error_text.to_ascii_lowercase();
    lower.contains("thread not found")
        || lower.contains("topic_deleted")
        || lower.contains("message to reply not found")
        || lower.contains("message to edit not found")
        || lower.contains("message_id_invalid")
}

pub(super) fn dead_target_reason_from_error(error: &GatewayError) -> Option<String> {
    let rendered = error.to_string();
    if is_thread_or_message_not_found(&rendered) {
        return None;
    }
    let kind = error.send_error_kind();
    DeadTargetRegistry::is_dead_error_kind(kind).then(|| format!("{kind}: {rendered}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_keys_targets_by_platform_and_chat() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let registry = DeadTargetRegistry::with_path(tmp.path().join(DEAD_TARGETS_FILE));
        assert!(registry.is_empty());
        assert!(registry.mark_dead("Telegram", " 1 ", "forbidden"));
        assert!(registry.mark_dead("telegram", "2", "forbidden"));
        assert_eq!(registry.len(), 2);
        assert!(!registry.is_empty());
        assert!(registry.is_dead("telegram", "1"));
        assert!(!registry.is_dead("telegram", "3"));
        assert!(!registry.is_dead("discord", "1"));
    }

    #[test]
    fn registry_loads_a_file_well_under_the_byte_limit() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join(DEAD_TARGETS_FILE);
        let entry = DeadTargetEntry {
            platform: "telegram".into(),
            chat_id: "42".into(),
            reason: "forbidden".into(),
            marked_at_unix: 0,
        };
        let entries = HashMap::from([(dead_target_key("telegram", "42"), entry)]);
        let mut text = serde_json::to_string(&entries).expect("serialise");
        text.push_str(&" ".repeat(64 * 1024));
        std::fs::write(&path, text).expect("write");
        assert!(DeadTargetRegistry::with_path(&path).is_dead("telegram", "42"));
    }

    #[test]
    fn each_thread_or_message_not_found_phrase_is_recognised() {
        for phrase in [
            "Thread not found",
            "TOPIC_DELETED",
            "message to reply not found",
            "Message to edit not found",
            "MESSAGE_ID_INVALID",
        ] {
            let text = format!("Bad Request: {phrase}");
            assert!(is_thread_or_message_not_found(&text), "{phrase}");
        }
        assert!(!is_thread_or_message_not_found(
            "Bad Request: chat not found"
        ));
    }
}
