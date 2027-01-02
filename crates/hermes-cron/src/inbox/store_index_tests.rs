// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::types::Value;
use rusqlite::{params, params_from_iter, Connection};

use super::super::*;
use super::{req, tg_owner};

const EXPECTED_INDEXES: [&str; 4] = [
    "idx_cron_inbox_owner_seq",
    "idx_cron_inbox_pending",
    "idx_cron_inbox_profile_bytes",
    "idx_cron_inbox_unread",
];

const SQL_SEED_ROW: &str = "INSERT INTO cron_inbox (
    id, profile_id, owner_key, job_id, job_name, run_id, session_id, kind,
    preview, output, payload_bytes, status, unread, delivered_at, read_at
) VALUES (?1, ?2, ?3, ?4, 'Report', ?5, NULL, 'result', ?6, ?7, ?8, ?9, ?10,
          '2026-12-31T00:00:00Z', NULL)";

const PLAN_CHECKS: [(&str, &str, usize, &str); 7] = [
    (
        "SQL_PROFILE_USAGE",
        store::SQL_PROFILE_USAGE,
        1,
        "USING COVERING INDEX idx_cron_inbox_profile_bytes",
    ),
    (
        "SQL_OWNER_USAGE",
        store::SQL_OWNER_USAGE,
        2,
        "USING COVERING INDEX idx_cron_inbox_profile_bytes",
    ),
    (
        "SQL_UNREAD_COUNT",
        store::SQL_UNREAD_COUNT,
        2,
        "USING COVERING INDEX idx_cron_inbox_unread",
    ),
    (
        "SQL_PENDING_OWNERS_BY_PROFILE",
        store::SQL_PENDING_OWNERS_BY_PROFILE,
        1,
        "USING COVERING INDEX idx_cron_inbox_pending",
    ),
    (
        "SQL_PENDING_BY_OWNER",
        store::SQL_PENDING_BY_OWNER,
        2,
        "USING INDEX idx_cron_inbox_pending",
    ),
    (
        "SQL_PAGE_ROWS",
        store::SQL_PAGE_ROWS,
        4,
        "USING INDEX idx_cron_inbox_owner_seq",
    ),
    (
        "SQL_DELETE_OLDEST_OWNER",
        store::SQL_DELETE_OLDEST_OWNER,
        2,
        "USING INDEX idx_cron_inbox_owner_seq",
    ),
];

pub(super) fn expected_index_set() -> BTreeSet<String> {
    EXPECTED_INDEXES.iter().map(|s| (*s).to_string()).collect()
}

pub(super) fn list_explicit_indexes(path: &Path) -> BTreeSet<String> {
    let conn = Connection::open(path).expect("open raw connection");
    let mut stmt = conn
        .prepare(
            "SELECT name FROM sqlite_master
             WHERE type = 'index' AND tbl_name = 'cron_inbox'
               AND name NOT LIKE 'sqlite_autoindex_%'",
        )
        .expect("prepare index query");
    stmt.query_map([], |row| row.get::<_, String>(0))
        .expect("query indexes")
        .map(|row| row.expect("decode index name"))
        .collect()
}

pub(super) fn assert_wal_and_integrity(path: &Path) {
    let conn = Connection::open(path).expect("open raw db");
    let mode: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .expect("query journal_mode");
    assert!(mode.eq_ignore_ascii_case("wal"), "expected WAL, got {mode}");
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .expect("query integrity_check");
    assert_eq!(integrity, "ok", "integrity_check must pass");
}

pub(super) struct LegacyRow<'a> {
    pub(super) id: &'a str,
    pub(super) owner: &'a str,
    pub(super) run: &'a str,
    pub(super) status: &'a str,
    pub(super) unread: i64,
}

pub(super) fn insert_legacy_row(conn: &Connection, row: LegacyRow<'_>) {
    let out = "legacy";
    let bytes = (out.len() * 2) as i64;
    conn.execute(
        SQL_SEED_ROW,
        params![row.id, "p1", row.owner, "j1", row.run, out, out, bytes, row.status, row.unread],
    )
    .expect("insert legacy row");
}

pub(super) fn seed_legacy_db(path: &Path) {
    let conn = Connection::open(path).expect("create legacy db");
    conn.pragma_update(None, "journal_mode", "WAL")
        .expect("WAL");
    conn.execute_batch(CronInboxStore::legacy_schema_sql())
        .expect("legacy schema");
    for (id, owner, run, status, unread) in [
        ("leg-1", "telegram:c1:alice", "r1", "published", 1),
        ("leg-2", "telegram:c1:alice", "r2", "published", 0),
        ("leg-3", "telegram:c2:bob", "r1", "pending", 1),
        ("leg-4", "local_cli", "r1", "pending", 1),
    ] {
        insert_legacy_row(
            &conn,
            LegacyRow {
                id,
                owner,
                run,
                status,
                unread,
            },
        );
    }
}

fn seed_huge_default_cap_db(path: &Path) {
    drop(CronInboxStore::open(path, InboxLimits::default()).expect("init huge db"));
    let mut raw = Connection::open(path).expect("raw huge open");
    raw.pragma_update(None, "synchronous", "OFF").expect("sync");
    let output = "log output line ".repeat(950);
    let preview = &output[..280];
    let payload_bytes = (output.len() + preview.len()) as i64;
    let owners = [
        "local_cli",
        "telegram:c1:u1",
        "telegram:c2:u2",
        "telegram:c3:u3",
        "telegram:c4:u4",
    ];
    let tx = raw.transaction().expect("seed tx");
    {
        let mut stmt = tx.prepare(SQL_SEED_ROW).expect("prepare seed");
        for idx in 0..999usize {
            let status = if idx == 996 || idx == 998 {
                "pending"
            } else {
                "published"
            };
            stmt.execute(params![
                format!("item-{idx}"),
                "default",
                owners[idx % owners.len()],
                format!("job-{}", idx % 5),
                format!("run-{idx}"),
                preview,
                &output,
                payload_bytes,
                status,
                i64::from(idx % 20 == 0),
            ])
            .expect("seed row");
        }
    }
    tx.commit().expect("commit huge seed");
}

#[test]
fn legacy_db_upgrade_adds_all_three_indexes_and_preserves_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy.db");
    seed_legacy_db(&db_path);
    assert_eq!(
        list_explicit_indexes(&db_path),
        BTreeSet::from(["idx_cron_inbox_owner_seq".to_string()])
    );

    let mut store = CronInboxStore::open(&db_path, InboxLimits::default()).expect("upgrade");
    assert_eq!(list_explicit_indexes(&db_path), expected_index_set());

    let alice =
        InboxOwnerScope::from_validated_owner("p1", &tg_owner("c1", "alice")).expect("alice scope");
    let bob =
        InboxOwnerScope::from_validated_owner("p1", &tg_owner("c2", "bob")).expect("bob scope");
    let local = InboxOwnerScope::from_validated_owner("p1", &CronJobOwner::local_cli(vec![]))
        .expect("local scope");

    assert_eq!(store.list_for_owner(&alice, 10).expect("list").len(), 2);
    assert_eq!(store.unread_count_for_owner(&alice).expect("unread"), 1);
    let bob_pending = store.pending_publications_for_owner(&bob).expect("pending");
    assert_eq!(bob_pending.len(), 1);
    let pending: Vec<String> = store
        .pending_owner_keys_for_profile("p1")
        .expect("pending owners")
        .into_iter()
        .map(|entry| entry.expect("valid owner key"))
        .collect();
    assert_eq!(pending, vec!["telegram:c2:bob", "local_cli"]);

    store
        .record_delivery(&local, &req("j4", "r2", "post-upgrade"))
        .expect("record after upgrade");
    assert_eq!(store.unread_count_for_owner(&local).expect("unread"), 1);
    drop(store);
    assert_wal_and_integrity(&db_path);
}

#[test]
fn dropping_any_single_index_triggers_automatic_repair_on_reopen() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("repair.db");
    let scope = InboxOwnerScope::from_validated_owner("p1", &CronJobOwner::local_cli(vec![]))
        .expect("scope");
    let mut store = CronInboxStore::open(&db_path, InboxLimits::default()).expect("open");
    store
        .record_delivery(&scope, &req("j1", "r1", "ok"))
        .expect("insert");
    drop(store);

    for index_name in EXPECTED_INDEXES {
        let raw = Connection::open(&db_path).expect("raw open");
        raw.execute(&format!("DROP INDEX {index_name}"), [])
            .expect("drop index");
        drop(raw);

        let reopened = CronInboxStore::open(&db_path, InboxLimits::default()).expect("repair");
        assert_eq!(reopened.unread_count_for_owner(&scope).expect("unread"), 1);
        drop(reopened);
        assert_eq!(
            list_explicit_indexes(&db_path),
            expected_index_set(),
            "missing {index_name} should be recreated"
        );
    }

    let reopened = CronInboxStore::open(&db_path, InboxLimits::default()).expect("fast-path open");
    assert_eq!(reopened.list_for_owner(&scope, 5).expect("list").len(), 1);
    drop(reopened);
    assert_wal_and_integrity(&db_path);
}

fn plan_bind_values(count: usize) -> Vec<Value> {
    (0..count)
        .map(|i| match i {
            0 => Value::Text("p1".to_string()),
            1 => Value::Text("telegram:c1:alice".to_string()),
            2 => Value::Null,
            _ => Value::Integer(20),
        })
        .collect()
}

#[test]
fn explain_query_plan_uses_covering_and_partial_indexes_without_table_scans() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("plans.db");
    let mut store = CronInboxStore::open(&db_path, InboxLimits::default()).expect("open");
    let alice =
        InboxOwnerScope::from_validated_owner("p1", &tg_owner("c1", "alice")).expect("alice scope");
    for idx in 0..10 {
        let item = store
            .record_delivery(&alice, &req("j1", &format!("r-{idx}"), "payload"))
            .expect("insert");
        if idx % 2 == 0 {
            store.mark_read_for_owner(&alice, &item.id).expect("read");
        }
    }
    store
        .begin_pending_publication(&alice, &req("j1", "r-pend", "pending"))
        .expect("pending");
    drop(store);

    let raw = Connection::open(&db_path).expect("raw open");
    for (label, sql, param_count, expected) in PLAN_CHECKS {
        let mut stmt = raw
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .expect("explain");
        let plan: Vec<String> = stmt
            .query_map(params_from_iter(plan_bind_values(param_count)), |row| {
                row.get::<_, String>(3)
            })
            .expect("run explain")
            .map(|row| row.expect("plan detail"))
            .collect();
        let joined = plan.join(" | ");
        assert!(
            !joined.contains("SCAN cron_inbox"),
            "{label} full-scanned: {joined}"
        );
        assert!(
            joined.contains(expected),
            "{label} expected '{expected}', got: {joined}"
        );
    }
}

#[test]
fn huge_inbox_at_default_limits_enforces_quotas_pruning_unread_and_pending() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("huge.db");
    seed_huge_default_cap_db(&db_path);

    let mut store = CronInboxStore::open(&db_path, InboxLimits::default()).expect("open huge");
    let local = InboxOwnerScope::from_validated_owner("default", &CronJobOwner::local_cli(vec![]))
        .expect("local scope");
    let under_cap = InboxOwnerScope::from_validated_owner("default", &tg_owner("c4", "u4"))
        .expect("owner 4 scope");

    // local_cli owns indices 0,5,...,995 (200 rows), with unread set on multiples of 20 (50 rows).
    assert_eq!(store.unread_count_for_owner(&local).expect("unread"), 50);
    let pending: Vec<String> = store
        .pending_owner_keys_for_profile("default")
        .expect("pending owners")
        .into_iter()
        .map(|entry| entry.expect("valid key"))
        .collect();
    assert_eq!(pending, vec!["telegram:c1:u1", "telegram:c3:u3"]);

    // Pruning oldest published row (idx 0, unread) and inserting 1 new unread keeps counts exact.
    let delivered = store
        .record_delivery(&local, &req("job-0", "run-cap-1", &"y".repeat(4_096)))
        .expect("prune and deliver at cap");
    assert_eq!(store.list_for_owner(&local, 250).expect("list").len(), 200);
    assert_eq!(store.unread_count_for_owner(&local).expect("unread"), 50);
    let marked = store
        .mark_read_for_owner(&local, &delivered.id)
        .expect("read");
    assert!(marked);
    assert_eq!(store.unread_count_for_owner(&local).expect("unread"), 49);

    // Reach the 1,000-row profile cap, then confirm another owner fails closed without eviction.
    store
        .record_delivery(&under_cap, &req("job-4", "run-1000", "fill"))
        .expect("reach 1000 profile rows");
    let sixth = InboxOwnerScope::from_validated_owner("default", &tg_owner("c5", "u5"))
        .expect("sixth scope");
    assert!(matches!(
        store.record_delivery(&sixth, &req("job-5", "run-overflow", "overflow")),
        Err(InboxError::ProfileQuotaExceeded)
    ));
    drop(store);
    assert_wal_and_integrity(&db_path);
}

#[test]
fn pending_only_owner_at_quota_stops_without_eviction() {
    let limits = InboxLimits {
        max_rows_per_owner: 2,
        max_rows_per_profile: 4,
        ..InboxLimits::default()
    };
    let mut store = CronInboxStore::open_in_memory(limits).expect("open");
    let scope =
        InboxOwnerScope::from_validated_owner("p1", &tg_owner("c1", "alice")).expect("scope");
    let p1 = store
        .begin_pending_publication(&scope, &req("j1", "r1", "first"))
        .expect("p1");
    let p2 = store
        .begin_pending_publication(&scope, &req("j1", "r2", "second"))
        .expect("p2");

    assert!(matches!(
        store.record_delivery(&scope, &req("j1", "r3", "overflow")),
        Err(InboxError::ProfileQuotaExceeded)
    ));
    let pending = store
        .pending_publications_for_owner(&scope)
        .expect("pending");
    let ids: Vec<&str> = pending.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, vec![p1.id.as_str(), p2.id.as_str()]);
    assert!(store.list_for_owner(&scope, 10).expect("list").is_empty());
}
