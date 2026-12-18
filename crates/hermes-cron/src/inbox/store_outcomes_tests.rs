use rusqlite::Connection;
use tempfile::tempdir;

use super::*;
use crate::inbox::store_tests::{req, tg_owner};
use crate::inbox::InboxLimits;

const LEGACY_SCHEMA_SQL: &str = "CREATE TABLE cron_inbox (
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
);";

#[test]
fn migrates_legacy_sqlite_schema_and_infers_null_delivery_outcomes() {
    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("legacy-inbox.db");
    let owner = tg_owner("chat-leg", "alice");
    let scope = InboxOwnerScope::from_validated_owner("prof-leg", &owner).expect("scope");

    {
        let raw = Connection::open(&db_path).expect("open legacy sqlite");
        raw.execute_batch(LEGACY_SCHEMA_SQL)
            .expect("create legacy schema");
        for (id, run_id, status) in [
            ("id-pub", "run-pub", "published"),
            ("id-pend", "run-pend", "pending"),
        ] {
            raw.execute(
                "INSERT INTO cron_inbox (id, profile_id, owner_key, job_id, job_name, run_id, session_id, kind, preview, output, payload_bytes, status, unread, delivered_at, read_at)
                 VALUES (?1, ?2, ?3, 'job-1', NULL, ?4, NULL, 'result', 'ok', 'ok', 4, ?5, 1, '2026-12-18T00:00:00Z', NULL)",
                params![id, scope.profile_id(), scope.owner_key(), run_id, status],
            )
            .expect("insert legacy row");
        }
    }

    let store = CronInboxStore::open(&db_path, InboxLimits::default()).expect("open migrated");
    let pub_rec = store
        .delivery_outcome_for_run(&scope, "job-1", "run-pub")
        .expect("query published")
        .expect("published row present");
    assert_eq!(pub_rec.effective_outcome(), DeliveryOutcome::Delivered);

    let pend_rec = store
        .delivery_outcome_for_run(&scope, "job-1", "run-pend")
        .expect("query pending")
        .expect("pending row present");
    assert_eq!(pend_rec.effective_outcome(), DeliveryOutcome::Queued);
}

#[test]
fn outcome_updates_enforce_owner_isolation() {
    let mut store =
        CronInboxStore::open_in_memory(InboxLimits::default()).expect("open in-memory store");
    let alice =
        InboxOwnerScope::from_validated_owner("p1", &tg_owner("c1", "alice")).expect("alice scope");
    let bob =
        InboxOwnerScope::from_validated_owner("p1", &tg_owner("c2", "bob")).expect("bob scope");

    let pending = store
        .begin_pending_publication(&alice, &req("job-a", "run-1", "alert"))
        .expect("begin pending");
    assert_eq!(
        store
            .delivery_outcome_for_run(&alice, "job-a", "run-1")
            .expect("initial outcome")
            .expect("record exists")
            .effective_outcome(),
        DeliveryOutcome::Queued
    );
    assert!(!store
        .set_delivery_outcome_by_id(&bob, &pending.id, DeliveryOutcome::UnknownUnconfirmed, None)
        .expect("cross-owner set returns false"));
    assert_eq!(
        store
            .delivery_outcome_for_run(&bob, "job-a", "run-1")
            .expect("cross-owner lookup"),
        None
    );
}

#[test]
fn set_list_and_commit_transition_outcome_and_clear_detail() {
    let mut store =
        CronInboxStore::open_in_memory(InboxLimits::default()).expect("open in-memory store");
    let alice =
        InboxOwnerScope::from_validated_owner("p1", &tg_owner("c1", "alice")).expect("alice scope");
    let pending = store
        .begin_pending_publication(&alice, &req("job-a", "run-2", "alert"))
        .expect("begin pending");

    assert!(store
        .set_delivery_outcome_by_id(
            &alice,
            &pending.id,
            DeliveryOutcome::UnknownUnconfirmed,
            Some("gateway stopped mid-send"),
        )
        .expect("set unknown_unconfirmed"));
    assert!(store
        .list_delivery_outcomes_for_owner(&alice, 0)
        .expect("zero limit")
        .is_empty());
    let listed = store
        .list_delivery_outcomes_for_owner(&alice, usize::MAX)
        .expect("list outcomes with clamped usize::MAX limit");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].effective_outcome(),
        DeliveryOutcome::UnknownUnconfirmed
    );
    assert_eq!(
        listed[0].detail.as_deref(),
        Some("gateway stopped mid-send")
    );

    assert!(store
        .commit_published_by_id(&alice, &pending.id)
        .expect("commit published"));
    let committed = store
        .delivery_outcome_for_run(&alice, "job-a", "run-2")
        .expect("after commit")
        .expect("record present");
    assert_eq!(committed.effective_outcome(), DeliveryOutcome::Delivered);
    assert_eq!(committed.detail, None);
}

#[test]
fn deserializes_legacy_outcome_json_and_rejects_corrupt_token() {
    let legacy_json = r#"{"item_id":"i1","job_id":"j1","run_id":"r1","status":"pending"}"#;
    let parsed: InboxDeliveryOutcomeRecord =
        serde_json::from_str(legacy_json).expect("deserialize legacy outcome record");
    assert_eq!(parsed.delivery_outcome, None);
    assert_eq!(parsed.effective_outcome(), DeliveryOutcome::Queued);

    let dir = tempdir().expect("tempdir");
    let db_path = dir.path().join("corrupt-outcome.db");
    let alice =
        InboxOwnerScope::from_validated_owner("p1", &tg_owner("c1", "alice")).expect("alice scope");
    let mut store = CronInboxStore::open(&db_path, InboxLimits::default()).expect("open store");
    let item = store
        .record_delivery(&alice, &req("job-c", "run-c", "ok"))
        .expect("record delivery");

    let raw = Connection::open(&db_path).expect("raw sqlite");
    raw.execute(
        "UPDATE cron_inbox SET delivery_outcome = 'corrupt_value' WHERE id = ?1",
        params![item.id],
    )
    .expect("corrupt delivery_outcome");
    let err = store
        .delivery_outcome_for_run(&alice, "job-c", "run-c")
        .expect_err("corrupt delivery_outcome must fail");
    assert!(matches!(err, InboxError::Corrupted(_)));
}
