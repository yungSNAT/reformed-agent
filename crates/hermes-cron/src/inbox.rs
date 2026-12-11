//! SQLite-backed, owner-scoped durable profile Inbox for scheduled cron jobs.
//!
//! Enforces strict `(profile_id, owner_key)` isolation derived from a
//! fire-validated [`CronJobOwner`], atomic `(profile_id, owner_key, job_id, run_id)`
//! deduplication for crash/restart publication replay, UTF-8-safe preview and
//! payload caps, same-owner oldest pruning, and fail-closed profile quota
//! rejection (never evicting another owner's entries).

use std::path::Path;

use jiff::Timestamp;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::owner::{CronJobOwner, LOCAL_CLI_OWNER_PLATFORM};

/// Kind of scheduled job delivery recorded in the durable Inbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxItemKind {
    Result,
    Error,
}

impl InboxItemKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Result => "result",
            Self::Error => "error",
        }
    }

    fn parse(raw: &str) -> Result<Self, InboxError> {
        match raw {
            "result" => Ok(Self::Result),
            "error" => Ok(Self::Error),
            other => Err(InboxError::Corrupted(format!(
                "unknown inbox kind: {other}"
            ))),
        }
    }
}

/// Two-phase publication state so crash/restart replay never duplicates items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationStatus {
    Pending,
    Published,
}

impl PublicationStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Published => "published",
        }
    }

    fn parse(raw: &str) -> Result<Self, InboxError> {
        match raw {
            "pending" => Ok(Self::Pending),
            "published" => Ok(Self::Published),
            other => Err(InboxError::Corrupted(format!(
                "unknown publication status: {other}"
            ))),
        }
    }
}

/// Immutable owner scope derived strictly from a validated [`CronJobOwner`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct InboxOwnerScope {
    profile_id: String,
    owner_key: String,
}

fn validate_segment(label: &str, raw: &str) -> Result<String, InboxError> {
    if raw.chars().any(char::is_control) {
        return Err(InboxError::InvalidOwner(format!(
            "{label} contains control characters"
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('*') || trimmed.contains(':') {
        return Err(InboxError::InvalidOwner(format!(
            "{label} must be non-empty without '*' or ':'"
        )));
    }
    Ok(trimmed.to_string())
}

impl InboxOwnerScope {
    /// Derive an immutable inbox scope from a trusted `profile_id` and
    /// fire-validated `owner`. Rejects ownerless jobs, control characters,
    /// wildcards and non-local `local_cli` spoofing.
    pub fn from_validated_owner(
        profile_id: &str,
        owner: &CronJobOwner,
    ) -> Result<Self, InboxError> {
        let profile = validate_segment("profile_id", profile_id)?;
        let platform = validate_segment("platform", &owner.platform)?.to_ascii_lowercase();
        let owner_key = if platform == LOCAL_CLI_OWNER_PLATFORM {
            if !owner.is_local_cli() {
                return Err(InboxError::InvalidOwner(
                    "local_cli inbox scope cannot carry chat_id or user_id".to_string(),
                ));
            }
            LOCAL_CLI_OWNER_PLATFORM.to_string()
        } else {
            let chat = owner
                .chat_id
                .as_deref()
                .ok_or_else(|| {
                    InboxError::InvalidOwner("external inbox owner requires chat_id".to_string())
                })
                .and_then(|v| validate_segment("chat_id", v))?;
            let user = owner
                .user_id
                .as_deref()
                .ok_or_else(|| {
                    InboxError::InvalidOwner("external inbox owner requires user_id".to_string())
                })
                .and_then(|v| validate_segment("user_id", v))?;
            format!("{platform}:{chat}:{user}")
        };
        Ok(Self {
            profile_id: profile,
            owner_key,
        })
    }

    #[must_use]
    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    #[must_use]
    pub fn owner_key(&self) -> &str {
        &self.owner_key
    }
}

/// Retention and payload limits enforced atomically on every insert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InboxLimits {
    pub max_preview_bytes: usize,
    pub max_output_bytes: usize,
    pub max_rows_per_owner: usize,
    pub max_bytes_per_owner: usize,
    pub max_rows_per_profile: usize,
    pub max_bytes_per_profile: usize,
}

impl Default for InboxLimits {
    fn default() -> Self {
        Self {
            max_preview_bytes: 280,
            max_output_bytes: 65_536,
            max_rows_per_owner: 200,
            max_bytes_per_owner: 4 * 1024 * 1024,
            max_rows_per_profile: 1_000,
            max_bytes_per_profile: 16 * 1024 * 1024,
        }
    }
}

/// Input payload for recording one scheduled job delivery.
#[derive(Debug, Clone)]
pub struct InboxDeliveryRequest {
    pub job_id: String,
    pub job_name: Option<String>,
    pub run_id: String,
    pub session_id: Option<String>,
    pub kind: InboxItemKind,
    pub output: String,
}

/// One persisted Inbox entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItem {
    pub id: String,
    pub profile_id: String,
    pub owner_key: String,
    pub job_id: String,
    pub job_name: Option<String>,
    pub run_id: String,
    pub session_id: Option<String>,
    pub kind: InboxItemKind,
    pub preview: String,
    pub output: String,
    pub status: PublicationStatus,
    pub unread: bool,
    pub delivered_at: String,
    pub read_at: Option<String>,
}

/// Errors returned by [`CronInboxStore`].
#[derive(Debug, thiserror::Error)]
pub enum InboxError {
    #[error("invalid inbox owner or scope: {0}")]
    InvalidOwner(String),
    #[error("invalid inbox delivery payload: {0}")]
    InvalidPayload(String),
    #[error("profile inbox quota exceeded (refusing to evict other owners)")]
    ProfileQuotaExceeded,
    #[error("corrupted inbox record: {0}")]
    Corrupted(String),
    #[error("sqlite inbox error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    let trimmed = s.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].to_string()
}

/// SQLite-backed transactional profile Inbox store.
pub struct CronInboxStore {
    conn: Connection,
    limits: InboxLimits,
}

impl CronInboxStore {
    /// Open (or create) a durable Inbox SQLite database at `path`.
    pub fn open(path: &Path, limits: InboxLimits) -> Result<Self, InboxError> {
        let conn = Connection::open(path)?;
        Self::init(conn, limits)
    }

    /// Open an in-memory SQLite Inbox database for tests.
    pub fn open_in_memory(limits: InboxLimits) -> Result<Self, InboxError> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn, limits)
    }

    fn init(conn: Connection, limits: InboxLimits) -> Result<Self, InboxError> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "busy_timeout", 5_000_i64)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS cron_inbox (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                id TEXT NOT NULL UNIQUE,
                profile_id TEXT NOT NULL,
                owner_key TEXT NOT NULL,
                job_id TEXT NOT NULL,
                job_name TEXT,
                run_id TEXT NOT NULL,
                session_id TEXT,
                kind TEXT NOT NULL,
                preview TEXT NOT NULL,
                output TEXT NOT NULL,
                payload_bytes INTEGER NOT NULL,
                status TEXT NOT NULL,
                unread INTEGER NOT NULL DEFAULT 1,
                delivered_at TEXT NOT NULL,
                read_at TEXT,
                UNIQUE(profile_id, owner_key, job_id, run_id)
            );
            CREATE INDEX IF NOT EXISTS idx_cron_inbox_owner_seq
                ON cron_inbox(profile_id, owner_key, seq DESC);",
        )?;
        Ok(Self { conn, limits })
    }

    /// Begin a two-phase publication by durably inserting a `Pending` row
    /// inside an immediate transaction. Replaying the same `(scope, job_id, run_id)`
    /// returns the existing row without duplicating it.
    pub fn begin_pending_publication(
        &mut self,
        scope: &InboxOwnerScope,
        req: &InboxDeliveryRequest,
    ) -> Result<InboxItem, InboxError> {
        self.insert_with_status(scope, req, PublicationStatus::Pending)
    }

    /// Commit a previously created `Pending` publication to `Published` scoped
    /// strictly to `scope`. Returns `true` when the row transitioned or was
    /// already published for this owner.
    pub fn commit_published(
        &mut self,
        scope: &InboxOwnerScope,
        job_id: &str,
        run_id: &str,
    ) -> Result<bool, InboxError> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let updated = tx.execute(
            "UPDATE cron_inbox SET status = 'published'
             WHERE profile_id = ?1 AND owner_key = ?2 AND job_id = ?3 AND run_id = ?4",
            params![scope.profile_id(), scope.owner_key(), job_id, run_id],
        )?;
        tx.commit()?;
        Ok(updated > 0)
    }

    /// Atomically record a completed (`Published`) delivery with deduplication
    /// and bounded retention.
    pub fn record_delivery(
        &mut self,
        scope: &InboxOwnerScope,
        req: &InboxDeliveryRequest,
    ) -> Result<InboxItem, InboxError> {
        self.insert_with_status(scope, req, PublicationStatus::Published)
    }

    fn insert_with_status(
        &mut self,
        scope: &InboxOwnerScope,
        req: &InboxDeliveryRequest,
        status: PublicationStatus,
    ) -> Result<InboxItem, InboxError> {
        if req.job_id.trim().is_empty() || req.run_id.trim().is_empty() {
            return Err(InboxError::InvalidPayload(
                "job_id and run_id must be non-empty".to_string(),
            ));
        }
        let output = truncate_utf8_bytes(&req.output, self.limits.max_output_bytes);
        let preview = truncate_utf8_bytes(&output, self.limits.max_preview_bytes);
        let payload_bytes = output.len() + preview.len();
        if payload_bytes > self.limits.max_bytes_per_owner
            || payload_bytes > self.limits.max_bytes_per_profile
        {
            return Err(InboxError::ProfileQuotaExceeded);
        }

        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

        // Idempotent dedupe check inside the write transaction.
        if let Some(existing) = load_by_dedupe_key(
            &tx,
            scope.profile_id(),
            scope.owner_key(),
            &req.job_id,
            &req.run_id,
        )? {
            tx.commit()?;
            return Ok(existing);
        }

        // Prune oldest rows ONLY within the SAME owner to respect owner quotas.
        loop {
            let (owner_rows, owner_bytes): (i64, i64) = tx.query_row(
                "SELECT COUNT(*), COALESCE(SUM(payload_bytes), 0)
                 FROM cron_inbox WHERE profile_id = ?1 AND owner_key = ?2",
                params![scope.profile_id(), scope.owner_key()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let fits_rows = (owner_rows as usize) < self.limits.max_rows_per_owner;
            let fits_bytes =
                (owner_bytes as usize) + payload_bytes <= self.limits.max_bytes_per_owner;
            if fits_rows && fits_bytes {
                break;
            }
            let deleted = tx.execute(
                "DELETE FROM cron_inbox WHERE seq = (
                    SELECT seq FROM cron_inbox
                    WHERE profile_id = ?1 AND owner_key = ?2
                    ORDER BY seq ASC LIMIT 1
                 )",
                params![scope.profile_id(), scope.owner_key()],
            )?;
            if deleted == 0 {
                break;
            }
        }

        // Fail closed if profile-wide quota would be exceeded (NEVER evict another owner).
        let (prof_rows, prof_bytes): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(payload_bytes), 0)
             FROM cron_inbox WHERE profile_id = ?1",
            params![scope.profile_id()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if (prof_rows as usize) + 1 > self.limits.max_rows_per_profile
            || (prof_bytes as usize) + payload_bytes > self.limits.max_bytes_per_profile
        {
            return Err(InboxError::ProfileQuotaExceeded);
        }

        let item = InboxItem {
            id: Uuid::new_v4().to_string(),
            profile_id: scope.profile_id().to_string(),
            owner_key: scope.owner_key().to_string(),
            job_id: req.job_id.clone(),
            job_name: req.job_name.clone(),
            run_id: req.run_id.clone(),
            session_id: req.session_id.clone(),
            kind: req.kind,
            preview,
            output,
            status,
            unread: true,
            delivered_at: Timestamp::now().to_string(),
            read_at: None,
        };

        tx.execute(
            "INSERT INTO cron_inbox (
                id, profile_id, owner_key, job_id, job_name, run_id, session_id,
                kind, preview, output, payload_bytes, status, unread, delivered_at, read_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, NULL)",
            params![
                item.id,
                item.profile_id,
                item.owner_key,
                item.job_id,
                item.job_name,
                item.run_id,
                item.session_id,
                item.kind.as_str(),
                item.preview,
                item.output,
                payload_bytes as i64,
                item.status.as_str(),
                item.delivered_at,
            ],
        )?;
        tx.commit()?;
        Ok(item)
    }

    /// List newest inbox items strictly for `scope`.
    pub fn list_for_owner(
        &self,
        scope: &InboxOwnerScope,
        limit: usize,
    ) -> Result<Vec<InboxItem>, InboxError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, profile_id, owner_key, job_id, job_name, run_id, session_id,
                    kind, preview, output, status, unread, delivered_at, read_at
             FROM cron_inbox
             WHERE profile_id = ?1 AND owner_key = ?2
             ORDER BY seq DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![scope.profile_id(), scope.owner_key(), limit as i64],
            row_to_item,
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// List unacknowledged (`Pending`) publications strictly for `scope`.
    pub fn pending_publications_for_owner(
        &self,
        scope: &InboxOwnerScope,
    ) -> Result<Vec<InboxItem>, InboxError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, profile_id, owner_key, job_id, job_name, run_id, session_id,
                    kind, preview, output, status, unread, delivered_at, read_at
             FROM cron_inbox
             WHERE profile_id = ?1 AND owner_key = ?2 AND status = 'pending'
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![scope.profile_id(), scope.owner_key()], row_to_item)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Count unread items strictly for `scope`.
    pub fn unread_count_for_owner(&self, scope: &InboxOwnerScope) -> Result<usize, InboxError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM cron_inbox
             WHERE profile_id = ?1 AND owner_key = ?2 AND unread = 1",
            params![scope.profile_id(), scope.owner_key()],
            |r| r.get(0),
        )?;
        Ok(count as usize)
    }

    /// Mark an item read strictly when it belongs to `scope`. Returns `false`
    /// if the ID does not exist or belongs to another owner/profile.
    pub fn mark_read_for_owner(
        &mut self,
        scope: &InboxOwnerScope,
        item_id: &str,
    ) -> Result<bool, InboxError> {
        let now = Timestamp::now().to_string();
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE cron_inbox SET unread = 0, read_at = COALESCE(read_at, ?1)
             WHERE id = ?2 AND profile_id = ?3 AND owner_key = ?4",
            params![now, item_id, scope.profile_id(), scope.owner_key()],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Mark a specific `(job_id, run_id)` read strictly when it belongs to `scope`.
    /// Preserves the row and all older rows even at owner/profile capacity.
    pub fn mark_run_read_for_owner(
        &mut self,
        scope: &InboxOwnerScope,
        job_id: &str,
        run_id: &str,
    ) -> Result<bool, InboxError> {
        let now = Timestamp::now().to_string();
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE cron_inbox SET unread = 0, read_at = COALESCE(read_at, ?1)
             WHERE profile_id = ?2 AND owner_key = ?3 AND job_id = ?4 AND run_id = ?5",
            params![
                now,
                scope.profile_id(),
                scope.owner_key(),
                job_id.trim(),
                run_id.trim()
            ],
        )?;
        tx.commit()?;
        Ok(changed > 0)
    }

    /// List one cursor-paginated page of newest inbox items strictly for `scope`.
    ///
    /// When `before_item_id` is `Some`, only items strictly older than that item (within `scope`)
    /// are returned. An unknown or cross-owner cursor returns an empty page (fail-closed).
    pub fn list_page_for_owner(
        &self,
        scope: &InboxOwnerScope,
        before_item_id: Option<&str>,
        limit: usize,
    ) -> Result<InboxPage, InboxError> {
        if limit == 0 {
            return Ok(InboxPage {
                items: Vec::new(),
                next_cursor: None,
            });
        }
        let fetch_limit = (limit.saturating_add(1)) as i64;
        let mut items = Vec::new();
        if let Some(cursor_id) = before_item_id {
            let cursor_seq: Option<i64> = self
                .conn
                .query_row(
                    "SELECT seq FROM cron_inbox
                     WHERE profile_id = ?1 AND owner_key = ?2 AND id = ?3",
                    params![scope.profile_id(), scope.owner_key(), cursor_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(seq) = cursor_seq else {
                return Ok(InboxPage {
                    items: Vec::new(),
                    next_cursor: None,
                });
            };
            let mut stmt = self.conn.prepare(
                "SELECT id, profile_id, owner_key, job_id, job_name, run_id, session_id,
                        kind, preview, output, status, unread, delivered_at, read_at
                 FROM cron_inbox
                 WHERE profile_id = ?1 AND owner_key = ?2 AND seq < ?3
                 ORDER BY seq DESC LIMIT ?4",
            )?;
            for row in stmt.query_map(
                params![scope.profile_id(), scope.owner_key(), seq, fetch_limit],
                row_to_item,
            )? {
                items.push(row??);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT id, profile_id, owner_key, job_id, job_name, run_id, session_id,
                        kind, preview, output, status, unread, delivered_at, read_at
                 FROM cron_inbox
                 WHERE profile_id = ?1 AND owner_key = ?2
                 ORDER BY seq DESC LIMIT ?3",
            )?;
            for row in stmt.query_map(
                params![scope.profile_id(), scope.owner_key(), fetch_limit],
                row_to_item,
            )? {
                items.push(row??);
            }
        }
        let has_more = items.len() > limit;
        if has_more {
            items.truncate(limit);
        }
        let next_cursor = has_more
            .then(|| items.last().map(|i| i.id.clone()))
            .flatten();
        Ok(InboxPage { items, next_cursor })
    }
}

/// One cursor-paginated slice of durable inbox results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxPage {
    pub items: Vec<InboxItem>,
    pub next_cursor: Option<String>,
}

fn load_by_dedupe_key(
    conn: &Connection,
    profile_id: &str,
    owner_key: &str,
    job_id: &str,
    run_id: &str,
) -> Result<Option<InboxItem>, InboxError> {
    conn.query_row(
        "SELECT id, profile_id, owner_key, job_id, job_name, run_id, session_id,
                kind, preview, output, status, unread, delivered_at, read_at
         FROM cron_inbox
         WHERE profile_id = ?1 AND owner_key = ?2 AND job_id = ?3 AND run_id = ?4",
        params![profile_id, owner_key, job_id, run_id],
        row_to_item,
    )
    .optional()?
    .transpose()
}

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<InboxItem, InboxError>> {
    let kind_raw: String = row.get(7)?;
    let status_raw: String = row.get(10)?;
    let unread_int: i64 = row.get(11)?;
    let kind = match InboxItemKind::parse(&kind_raw) {
        Ok(k) => k,
        Err(e) => return Ok(Err(e)),
    };
    let status = match PublicationStatus::parse(&status_raw) {
        Ok(s) => s,
        Err(e) => return Ok(Err(e)),
    };
    Ok(Ok(InboxItem {
        id: row.get(0)?,
        profile_id: row.get(1)?,
        owner_key: row.get(2)?,
        job_id: row.get(3)?,
        job_name: row.get(4)?,
        run_id: row.get(5)?,
        session_id: row.get(6)?,
        kind,
        preview: row.get(8)?,
        output: row.get(9)?,
        status,
        unread: unread_int != 0,
        delivered_at: row.get(12)?,
        read_at: row.get(13)?,
    }))
}

#[cfg(test)]
#[path = "inbox_tests.rs"]
mod tests;
