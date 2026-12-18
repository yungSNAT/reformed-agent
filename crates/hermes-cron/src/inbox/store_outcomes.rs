//! Backward-compatible delivery outcome schema migration, row decoding, and
//! scoped outcome queries for [`CronInboxStore`].

use std::collections::HashSet;

use rusqlite::{params, OptionalExtension, Row, Transaction, TransactionBehavior::Immediate};
use serde::{Deserialize, Serialize};

use super::CronInboxStore;
use crate::completion::DeliveryOutcome;
use crate::inbox::{InboxError, InboxItem, InboxItemKind, InboxOwnerScope, PublicationStatus};

const SQL_SET_OUTCOME_BY_ID: &str =
    "UPDATE cron_inbox SET delivery_outcome = ?1, delivery_detail = ?2
    WHERE id = ?3 AND profile_id = ?4 AND owner_key = ?5";

const SQL_OUTCOME_FOR_RUN: &str =
    "SELECT id, job_id, run_id, status, delivery_outcome, delivery_detail
    FROM cron_inbox
    WHERE profile_id = ?1 AND owner_key = ?2 AND job_id = ?3 AND run_id = ?4";

const SQL_OUTCOMES_FOR_OWNER: &str =
    "SELECT id, job_id, run_id, status, delivery_outcome, delivery_detail
    FROM cron_inbox
    WHERE profile_id = ?1 AND owner_key = ?2
    ORDER BY seq DESC LIMIT ?3";

/// Stored delivery outcome record for a cron Inbox item, preserving backward
/// compatibility with legacy JSON and SQLite rows lacking `delivery_outcome`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxDeliveryOutcomeRecord {
    pub item_id: String,
    pub job_id: String,
    pub run_id: String,
    pub status: PublicationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_outcome: Option<DeliveryOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl InboxDeliveryOutcomeRecord {
    /// Return the explicit [`DeliveryOutcome`] or fall back to the publication state default.
    #[must_use]
    pub fn effective_outcome(&self) -> DeliveryOutcome {
        self.delivery_outcome
            .unwrap_or_else(|| initial_delivery_outcome(self.status))
    }
}

pub(super) const fn initial_delivery_outcome(status: PublicationStatus) -> DeliveryOutcome {
    match status {
        PublicationStatus::Pending => DeliveryOutcome::Queued,
        PublicationStatus::Published => DeliveryOutcome::Delivered,
    }
}

pub(super) fn resolve_stored_outcome(
    status: PublicationStatus,
    raw: Option<&str>,
) -> Result<DeliveryOutcome, InboxError> {
    match raw {
        None => Ok(initial_delivery_outcome(status)),
        Some(token) => DeliveryOutcome::parse(token)
            .ok_or_else(|| InboxError::Corrupted(format!("unknown delivery outcome: {token}"))),
    }
}

fn existing_column_names(tx: &Transaction<'_>) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = tx.prepare("PRAGMA table_info(cron_inbox)")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let mut cols = HashSet::new();
    for col in rows {
        cols.insert(col?);
    }
    Ok(cols)
}

/// Idempotently add `delivery_outcome` and `delivery_detail` columns to legacy
/// `cron_inbox` tables inside the initialization transaction.
pub(super) fn ensure_outcome_columns(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    let cols = existing_column_names(tx)?;
    if !cols.contains("delivery_outcome") {
        tx.execute(
            "ALTER TABLE cron_inbox ADD COLUMN delivery_outcome TEXT",
            [],
        )?;
    }
    if !cols.contains("delivery_detail") {
        tx.execute("ALTER TABLE cron_inbox ADD COLUMN delivery_detail TEXT", [])?;
    }
    Ok(())
}

struct RowIdentity {
    id: String,
    profile_id: String,
    owner_key: String,
    job_id: String,
    job_name: Option<String>,
    run_id: String,
    session_id: Option<String>,
}

fn read_row_identity(row: &Row<'_>) -> rusqlite::Result<RowIdentity> {
    Ok(RowIdentity {
        id: row.get(0)?,
        profile_id: row.get(1)?,
        owner_key: row.get(2)?,
        job_id: row.get(3)?,
        job_name: row.get(4)?,
        run_id: row.get(5)?,
        session_id: row.get(6)?,
    })
}

struct RowBody {
    preview: String,
    output: String,
    unread: bool,
    delivered_at: String,
    read_at: Option<String>,
}

fn read_row_body(row: &Row<'_>) -> rusqlite::Result<RowBody> {
    let unread_int: i64 = row.get(11)?;
    Ok(RowBody {
        preview: row.get(8)?,
        output: row.get(9)?,
        unread: unread_int != 0,
        delivered_at: row.get(12)?,
        read_at: row.get(13)?,
    })
}

fn parse_row_enums(
    row: &Row<'_>,
) -> rusqlite::Result<Result<(InboxItemKind, PublicationStatus), InboxError>> {
    let kind_raw: String = row.get(7)?;
    let status_raw: String = row.get(10)?;
    let parsed = InboxItemKind::parse(&kind_raw)
        .and_then(|kind| PublicationStatus::parse(&status_raw).map(|status| (kind, status)));
    Ok(parsed)
}

pub(super) fn decode_inbox_row(row: &Row<'_>) -> rusqlite::Result<Result<InboxItem, InboxError>> {
    let (kind, status) = match parse_row_enums(row)? {
        Ok(pair) => pair,
        Err(err) => return Ok(Err(err)),
    };
    let identity = read_row_identity(row)?;
    let body = read_row_body(row)?;
    Ok(Ok(InboxItem {
        id: identity.id,
        profile_id: identity.profile_id,
        owner_key: identity.owner_key,
        job_id: identity.job_id,
        job_name: identity.job_name,
        run_id: identity.run_id,
        session_id: identity.session_id,
        kind,
        preview: body.preview,
        output: body.output,
        status,
        unread: body.unread,
        delivered_at: body.delivered_at,
        read_at: body.read_at,
    }))
}

fn decode_outcome_row(
    row: &Row<'_>,
) -> rusqlite::Result<Result<InboxDeliveryOutcomeRecord, InboxError>> {
    let item_id: String = row.get(0)?;
    let job_id: String = row.get(1)?;
    let run_id: String = row.get(2)?;
    let status_raw: String = row.get(3)?;
    let outcome_raw: Option<String> = row.get(4)?;
    let detail: Option<String> = row.get(5)?;
    let parsed = PublicationStatus::parse(&status_raw).and_then(|status| {
        let outcome = resolve_stored_outcome(status, outcome_raw.as_deref())?;
        Ok(InboxDeliveryOutcomeRecord {
            item_id,
            job_id,
            run_id,
            status,
            delivery_outcome: Some(outcome),
            detail,
        })
    });
    Ok(parsed)
}

impl CronInboxStore {
    /// Persist an explicit [`DeliveryOutcome`] and optional detail string on a
    /// scoped inbox item ID. Returns `false` when the row does not belong to `scope`.
    pub fn set_delivery_outcome_by_id(
        &mut self,
        scope: &InboxOwnerScope,
        item_id: &str,
        outcome: DeliveryOutcome,
        detail: Option<&str>,
    ) -> Result<bool, InboxError> {
        let tx = self.conn.transaction_with_behavior(Immediate)?;
        let args = params![
            outcome.as_str(),
            detail,
            item_id,
            scope.profile_id(),
            scope.owner_key(),
        ];
        let updated = tx.execute(SQL_SET_OUTCOME_BY_ID, args)?;
        tx.commit()?;
        Ok(updated > 0)
    }

    /// Look up the stored [`InboxDeliveryOutcomeRecord`] for `(scope, job_id, run_id)`.
    pub fn delivery_outcome_for_run(
        &self,
        scope: &InboxOwnerScope,
        job_id: &str,
        run_id: &str,
    ) -> Result<Option<InboxDeliveryOutcomeRecord>, InboxError> {
        let args = params![scope.profile_id(), scope.owner_key(), job_id, run_id];
        let row = self
            .conn
            .query_row(SQL_OUTCOME_FOR_RUN, args, decode_outcome_row);
        row.optional()?.transpose()
    }

    /// List newest delivery outcome records (including pending/unconfirmed runs)
    /// strictly scoped to `scope`.
    pub fn list_delivery_outcomes_for_owner(
        &self,
        scope: &InboxOwnerScope,
        limit: usize,
    ) -> Result<Vec<InboxDeliveryOutcomeRecord>, InboxError> {
        let mut stmt = self.conn.prepare(SQL_OUTCOMES_FOR_OWNER)?;
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let args = params![scope.profile_id(), scope.owner_key(), limit_i64];
        let rows = stmt.query_map(args, decode_outcome_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }
}

#[cfg(test)]
#[path = "store_outcomes_tests.rs"]
mod tests;
