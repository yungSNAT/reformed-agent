// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! SQL statement constants for [`CronInboxStore`](super::CronInboxStore).

pub(super) const SQL_INIT: &str = "CREATE TABLE IF NOT EXISTS cron_inbox (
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
    ON cron_inbox(profile_id, owner_key, seq DESC);
CREATE INDEX IF NOT EXISTS idx_cron_inbox_profile_bytes
    ON cron_inbox(profile_id, owner_key, payload_bytes);
CREATE INDEX IF NOT EXISTS idx_cron_inbox_unread
    ON cron_inbox(profile_id, owner_key) WHERE status = 'published' AND unread = 1;
CREATE INDEX IF NOT EXISTS idx_cron_inbox_pending
    ON cron_inbox(profile_id, owner_key, seq) WHERE status = 'pending';";

pub(super) const EXPECTED_SCHEMA_OBJECTS: i64 = 5;
pub(super) const SQL_SCHEMA_CURRENT: &str = "SELECT COUNT(*) FROM sqlite_master \
    WHERE (type = 'table' AND name = 'cron_inbox') OR (type = 'index' AND tbl_name = 'cron_inbox' \
    AND name IN ('idx_cron_inbox_owner_seq', 'idx_cron_inbox_profile_bytes', \
    'idx_cron_inbox_unread', 'idx_cron_inbox_pending'))";

pub(super) const SQL_COMMIT_PUBLISHED: &str = "UPDATE cron_inbox SET status = 'published'
    WHERE profile_id = ?1 AND owner_key = ?2 AND job_id = ?3 AND run_id = ?4";

pub(super) const SQL_COMMIT_PUBLISHED_BY_ID: &str = "UPDATE cron_inbox SET status = 'published'
    WHERE id = ?1 AND profile_id = ?2 AND owner_key = ?3";

pub(super) const SQL_DELETE_PENDING_BY_ID: &str = "DELETE FROM cron_inbox
    WHERE id = ?1 AND profile_id = ?2 AND owner_key = ?3 AND status = 'pending'";

pub(in crate::inbox) const SQL_OWNER_USAGE: &str =
    "SELECT COUNT(*), COALESCE(SUM(payload_bytes), 0)
    FROM cron_inbox WHERE profile_id = ?1 AND owner_key = ?2";

pub(in crate::inbox) const SQL_DELETE_OLDEST_OWNER: &str = "DELETE FROM cron_inbox WHERE seq = (
    SELECT seq FROM cron_inbox
    WHERE profile_id = ?1 AND owner_key = ?2 AND status = 'published'
    ORDER BY seq ASC LIMIT 1)";

pub(in crate::inbox) const SQL_PROFILE_USAGE: &str =
    "SELECT COUNT(*), COALESCE(SUM(payload_bytes), 0)
    FROM cron_inbox WHERE profile_id = ?1";

pub(in crate::inbox) const SQL_PENDING_BY_OWNER: &str =
    "SELECT id, profile_id, owner_key, job_id, job_name, run_id,
    session_id, kind, preview, output, status, unread, delivered_at, read_at
    FROM cron_inbox WHERE profile_id = ?1 AND owner_key = ?2 AND status = 'pending'
    ORDER BY seq ASC";

pub(in crate::inbox) const SQL_PENDING_OWNERS_BY_PROFILE: &str = "SELECT owner_key FROM cron_inbox
    WHERE profile_id = ?1 AND status = 'pending'
    GROUP BY owner_key
    ORDER BY MIN(seq) ASC";

pub(in crate::inbox) const SQL_UNREAD_COUNT: &str = "SELECT COUNT(*) FROM cron_inbox
    WHERE profile_id = ?1 AND owner_key = ?2 AND status = 'published' AND unread = 1";

pub(super) const SQL_MARK_READ_ID: &str =
    "UPDATE cron_inbox SET unread = 0, read_at = COALESCE(read_at, ?1)
    WHERE id = ?2 AND profile_id = ?3 AND owner_key = ?4 AND status = 'published'";

pub(super) const SQL_MARK_READ_RUN: &str = "UPDATE cron_inbox SET unread = 0, read_at = COALESCE(read_at, ?1)
    WHERE profile_id = ?2 AND owner_key = ?3 AND job_id = ?4 AND run_id = ?5 AND status = 'published'";

pub(super) const SQL_CURSOR_SEQ: &str = "SELECT seq FROM cron_inbox
    WHERE profile_id = ?1 AND owner_key = ?2 AND id = ?3 AND status = 'published'";

pub(in crate::inbox) const SQL_PAGE_ROWS: &str =
    "SELECT id, profile_id, owner_key, job_id, job_name, run_id,
    session_id, kind, preview, output, status, unread, delivered_at, read_at
    FROM cron_inbox
    WHERE profile_id = ?1 AND owner_key = ?2 AND status != 'pending' AND (?3 IS NULL OR seq < ?3)
    ORDER BY seq DESC LIMIT ?4";

pub(super) const SQL_INSERT_ROW: &str = "INSERT INTO cron_inbox (
    id, profile_id, owner_key, job_id, job_name, run_id, session_id,
    kind, preview, output, payload_bytes, status, unread, delivered_at, read_at
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 1, ?13, NULL)";

pub(super) const SQL_BY_DEDUPE_KEY: &str =
    "SELECT id, profile_id, owner_key, job_id, job_name, run_id,
    session_id, kind, preview, output, status, unread, delivered_at, read_at
    FROM cron_inbox
    WHERE profile_id = ?1 AND owner_key = ?2 AND job_id = ?3 AND run_id = ?4";
