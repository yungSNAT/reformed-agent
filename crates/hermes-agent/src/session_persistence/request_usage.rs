//! Per-request token and prompt-cache usage persistence in `sessions.db`.

use hermes_core::{AgentError, UsageStats};
use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::SessionPersistence;

/// One persisted LLM request's token and prompt-cache usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestUsageRecord {
    pub id: i64,
    pub session_id: String,
    pub provider: String,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub created_at: String,
}

/// Aggregated token and prompt-cache usage for a single session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUsageSummary {
    pub request_count: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

fn clamp_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn nonneg_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl SessionPersistence {
    /// Persist one LLM request's token and prompt-cache usage for `session_id`.
    pub fn record_request_usage(
        &self,
        session_id: &str,
        provider: &str,
        model: &str,
        usage: &UsageStats,
    ) -> Result<i64, AgentError> {
        let conn = self.open_and_init()?;
        let now = hermes_core::time::now_rfc3339_utc();
        conn.execute(
            "INSERT INTO request_usage (
                session_id, provider, model,
                prompt_tokens, completion_tokens,
                cache_read_tokens, cache_write_tokens, created_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                session_id,
                provider,
                model,
                clamp_i64(usage.prompt_tokens),
                clamp_i64(usage.completion_tokens),
                clamp_i64(usage.cache_read_tokens),
                clamp_i64(usage.cache_write_tokens),
                now,
            ],
        )
        .map_err(|e| AgentError::Io(format!("Failed to record request usage: {e}")))?;
        Ok(conn.last_insert_rowid())
    }

    /// Return up to `limit` persisted request-usage rows for `session_id`, newest first.
    pub fn list_request_usage(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<RequestUsageRecord>, AgentError> {
        let conn = self.open_and_init()?;
        let cap = clamp_i64(limit.max(1) as u64);
        let mut stmt = conn
            .prepare(
                "SELECT id, session_id, provider, model,
                        prompt_tokens, completion_tokens,
                        cache_read_tokens, cache_write_tokens, created_at
                 FROM request_usage
                 WHERE session_id = ?1
                 ORDER BY id DESC
                 LIMIT ?2",
            )
            .map_err(|e| AgentError::Io(format!("Failed to prepare request usage query: {e}")))?;
        let rows = stmt
            .query_map(params![session_id, cap], |row| {
                Ok(RequestUsageRecord {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    provider: row.get(2)?,
                    model: row.get(3)?,
                    prompt_tokens: nonneg_u64(row.get(4)?),
                    completion_tokens: nonneg_u64(row.get(5)?),
                    cache_read_tokens: nonneg_u64(row.get(6)?),
                    cache_write_tokens: nonneg_u64(row.get(7)?),
                    created_at: row.get(8)?,
                })
            })
            .map_err(|e| AgentError::Io(format!("Failed to query request usage: {e}")))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| AgentError::Io(format!("Failed to read usage row: {e}")))?);
        }
        Ok(out)
    }

    /// Summarize all persisted request-usage rows for `session_id` directly in SQL.
    pub fn summarize_session_usage(
        &self,
        session_id: &str,
    ) -> Result<SessionUsageSummary, AgentError> {
        let conn = self.open_and_init()?;
        conn.query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(prompt_tokens), 0),
                    COALESCE(SUM(completion_tokens), 0),
                    COALESCE(SUM(cache_read_tokens), 0),
                    COALESCE(SUM(cache_write_tokens), 0)
             FROM request_usage
             WHERE session_id = ?1",
            params![session_id],
            |row| {
                Ok(SessionUsageSummary {
                    request_count: nonneg_u64(row.get(0)?),
                    prompt_tokens: nonneg_u64(row.get(1)?),
                    completion_tokens: nonneg_u64(row.get(2)?),
                    cache_read_tokens: nonneg_u64(row.get(3)?),
                    cache_write_tokens: nonneg_u64(row.get(4)?),
                })
            },
        )
        .map_err(|e| AgentError::Io(format!("Failed to summarize session usage: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn records_lists_and_summarizes_per_request_prompt_cache_usage() {
        let tmp = TempDir::new().unwrap();
        let store = SessionPersistence::new(tmp.path());

        let empty = store.summarize_session_usage("sess-1").unwrap();
        assert_eq!(empty, SessionUsageSummary::default());
        assert!(store.list_request_usage("sess-1", 10).unwrap().is_empty());

        let u1 = UsageStats {
            prompt_tokens: 1_200,
            completion_tokens: 300,
            total_tokens: 1_500,
            estimated_cost: None,
            cache_read_tokens: 800,
            cache_write_tokens: 400,
        };
        let u2 = UsageStats {
            prompt_tokens: 2_000,
            completion_tokens: 500,
            total_tokens: 2_500,
            estimated_cost: None,
            cache_read_tokens: 1_800,
            cache_write_tokens: 0,
        };
        let id1 = store
            .record_request_usage("sess-1", "anthropic", "claude-sonnet", &u1)
            .unwrap();
        let id2 = store
            .record_request_usage("sess-1", "anthropic", "claude-sonnet", &u2)
            .unwrap();
        assert!(id2 > id1);

        // Other session stays isolated.
        store
            .record_request_usage("sess-other", "openai", "gpt-5", &u1)
            .unwrap();

        let listed = store.list_request_usage("sess-1", 10).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, id2);
        assert_eq!(listed[0].cache_read_tokens, 1_800);
        assert_eq!(listed[1].id, id1);
        assert_eq!(listed[1].cache_write_tokens, 400);

        let limited = store.list_request_usage("sess-1", 1).unwrap();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].id, id2);

        let summary = store.summarize_session_usage("sess-1").unwrap();
        assert_eq!(
            summary,
            SessionUsageSummary {
                request_count: 2,
                prompt_tokens: 3_200,
                completion_tokens: 800,
                cache_read_tokens: 2_600,
                cache_write_tokens: 400,
            }
        );
    }
}
