// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Full-text index of the holographic memory provider: creation, readiness check and repair.

use rusqlite::{Connection, ErrorCode, Transaction, TransactionBehavior};

pub(super) const FTS_SCHEMA: &str = "
CREATE VIRTUAL TABLE IF NOT EXISTS facts_fts
    USING fts5(content, tags, content=facts, content_rowid=fact_id);

CREATE TRIGGER IF NOT EXISTS facts_ai AFTER INSERT ON facts BEGIN
    INSERT INTO facts_fts(rowid, content, tags)
    VALUES (new.fact_id, new.content, new.tags);
END;

DROP TRIGGER IF EXISTS facts_ad;
CREATE TRIGGER facts_ad AFTER DELETE ON facts BEGIN
    INSERT INTO facts_fts(facts_fts, rowid, content, tags)
    VALUES ('delete', old.fact_id, old.content, old.tags);
END;

DROP TRIGGER IF EXISTS facts_au;
CREATE TRIGGER facts_au AFTER UPDATE ON facts BEGIN
    INSERT INTO facts_fts(facts_fts, rowid, content, tags)
    VALUES ('delete', old.fact_id, old.content, old.tags);
    INSERT INTO facts_fts(rowid, content, tags)
    VALUES (new.fact_id, new.content, new.tags);
END;
";

/// Whether the index, its current triggers and an entry for every fact are in place. Counting the
/// entries finds an index that was created but never filled, without reading any fact.
fn fts_schema_ready(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT (SELECT COUNT(*) FROM sqlite_master WHERE \
                 (type = 'table' AND name = 'facts_fts') \
                 OR (type = 'trigger' AND name = 'facts_ai') \
                 OR (type = 'trigger' AND name IN ('facts_ad', 'facts_au') \
                     AND sql LIKE '%''delete''%')) = 4 \
             AND (SELECT COUNT(*) FROM facts) = (SELECT COUNT(*) FROM facts_fts_docsize)",
        [],
        |row| row.get(0),
    )
    .unwrap_or(false)
}

/// Creates whatever is missing and fills the index in 1 transaction, so that an interrupted or
/// failed fill leaves no index that looks complete.
fn build_fts(conn: &Connection) -> rusqlite::Result<()> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    tx.execute_batch(FTS_SCHEMA)?;
    tx.execute("INSERT INTO facts_fts(facts_fts) VALUES('rebuild')", [])?;
    tx.commit()
}

pub(super) fn classify_fts_init_result(res: rusqlite::Result<()>) -> Result<bool, String> {
    match res {
        Ok(()) => Ok(true),
        Err(err) if hermes_core::is_fts5_unavailable_message(&err.to_string()) => {
            tracing::warn!(
                "SQLite FTS5 unavailable for holographic memory; falling back to LIKE search: {}",
                err
            );
            Ok(false)
        }
        Err(err) => Err(err.to_string()),
    }
}

pub(super) fn ensure_fts_schema(conn: &Connection) -> Result<bool, String> {
    if fts_schema_ready(conn) {
        return Ok(true);
    }
    classify_fts_init_result(build_fts(conn))
}

/// A damaged index fails as a corrupt database or as a constraint error inside the index. The
/// extended code of the latter also covers duplicate keys in the store's own tables, but only
/// those errors name a table and column in the message.
pub(super) fn is_index_damage(err: &rusqlite::Error) -> bool {
    let rusqlite::Error::SqliteFailure(error, message) = err else {
        return false;
    };
    match error.code {
        ErrorCode::DatabaseCorrupt => true,
        ErrorCode::ConstraintViolation => message.as_deref() == Some("constraint failed"),
        _ => false,
    }
}

/// Runs `op`. If a damaged index makes it fail, rebuilds the index and runs `op` once more.
pub(super) fn with_fts_repair<T>(
    conn: &mut Connection,
    mut op: impl FnMut(&mut Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let err = match op(conn) {
        Err(err) if is_index_damage(&err) => err,
        result => return result,
    };
    tracing::warn!("Holographic memory search index is damaged; rebuilding it: {err}");
    if let Err(rebuild_err) = build_fts(conn) {
        tracing::warn!("Holographic memory search index rebuild failed: {rebuild_err}");
        return Err(err);
    }
    op(conn)
}
