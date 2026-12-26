// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::fts::{ensure_fts_schema, is_index_damage, FTS_SCHEMA};
use super::{HolographicMemoryPlugin, SCHEMA};
use crate::memory_manager::MemoryProviderPlugin;
use rusqlite::{ffi, Connection};
use serde_json::{json, Value};
use std::path::Path;

/// The delete and update triggers of older releases, which damaged the index.
const OLD_TRIGGERS: &str = "
DROP TRIGGER facts_ad;
CREATE TRIGGER facts_ad AFTER DELETE ON facts BEGIN
    DELETE FROM facts_fts WHERE rowid = old.fact_id;
END;
DROP TRIGGER facts_au;
CREATE TRIGGER facts_au AFTER UPDATE ON facts BEGIN
    DELETE FROM facts_fts WHERE rowid = old.fact_id;
    INSERT INTO facts_fts(rowid, content, tags)
    VALUES (new.fact_id, new.content, new.tags);
END;
";

const DAMAGE: [&str; 2] = [
    "DELETE FROM facts_fts_data",
    "UPDATE facts_fts_data SET block = x'00ff'",
];

fn open_plugin(home: &Path) -> HolographicMemoryPlugin {
    let plugin = HolographicMemoryPlugin::new();
    plugin.initialize("fts-test-session", home.to_str().expect("UTF-8 path"));
    plugin
}

/// Creates a store, runs `sql` on it with no plugin attached and then opens it again.
fn reopen_after(home: &Path, contents: &[&str], sql: &str) -> HolographicMemoryPlugin {
    let plugin = open_plugin(home);
    for content in contents {
        plugin.add_fact(content, "general", "").expect("add fact");
    }
    drop(plugin);
    Connection::open(home.join("memory_store.db"))
        .and_then(|conn| conn.execute_batch(sql))
        .expect("change the store");
    open_plugin(home)
}

fn fact_store(plugin: &HolographicMemoryPlugin, args: Value) -> Value {
    serde_json::from_str(&plugin.handle_tool_call("fact_store", &args)).expect("JSON result")
}

fn found(plugin: &HolographicMemoryPlugin, query: &str) -> usize {
    plugin.search_facts(query, None, 0.0, 10).len()
}

fn assert_index_matches_facts(plugin: &HolographicMemoryPlugin) {
    plugin
        .with_conn(|conn| {
            conn.execute(
                "INSERT INTO facts_fts(facts_fts, rank) VALUES('integrity-check', 1)",
                [],
            )
        })
        .expect("open store")
        .expect("the index matches the facts");
}

fn schema_version(plugin: &HolographicMemoryPlugin) -> i64 {
    plugin
        .with_conn(|conn| conn.query_row("PRAGMA schema_version", [], |row| row.get(0)))
        .expect("open store")
        .expect("read schema version")
}

#[test]
fn fact_writes_repair_a_damaged_index() {
    let writes = [
        json!({"action": "add", "content": "third fern note"}),
        json!({"action": "update", "fact_id": 1, "content": "changed fern note"}),
        json!({"action": "remove", "fact_id": 1}),
    ];
    for damage in DAMAGE {
        for (write, expected) in writes.iter().zip([3, 2, 1]) {
            let tmp = tempfile::tempdir().expect("create temp dir");
            let facts = ["first fern note", "second fern note"];
            let plugin = reopen_after(tmp.path(), &facts, damage);

            let result = fact_store(&plugin, write.clone());
            assert!(result["error"].is_null(), "{damage}: {write}: {result}");
            assert_index_matches_facts(&plugin);
            assert_eq!(found(&plugin, "fern"), expected, "{damage}: {write}");
        }

        let tmp = tempfile::tempdir().expect("create temp dir");
        let plugin = reopen_after(tmp.path(), &["first fern note"], damage);
        plugin.record_feedback(1, true).expect("record feedback");
        assert_index_matches_facts(&plugin);
    }
}

#[test]
fn index_damage_is_told_apart_from_a_duplicate_key_with_the_same_code() {
    let conn = Connection::open_in_memory().expect("open store");
    conn.execute_batch(SCHEMA).expect("create tables");
    conn.execute_batch(FTS_SCHEMA).expect("create index");
    conn.execute_batch("INSERT INTO facts (content) VALUES ('first fern note')")
        .expect("add fact");
    conn.execute_batch(DAMAGE[1]).expect("damage the index");

    for (sql, damaged) in [
        ("INSERT INTO facts (content) VALUES ('fern')", true),
        (
            "INSERT INTO facts (fact_id, content) VALUES (1, 'moss')",
            false,
        ),
    ] {
        let err = conn.execute(sql, []).expect_err("the write fails");
        assert_eq!(
            err.sqlite_extended_error_code(),
            Some(ffi::SQLITE_CONSTRAINT_PRIMARYKEY),
            "{err}"
        );
        assert_eq!(is_index_damage(&err), damaged, "{err}");
    }
}

#[test]
fn search_repairs_a_damaged_index() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let plugin = reopen_after(tmp.path(), &["fern note"], DAMAGE[0]);

    let results = plugin.search_facts("fern", None, 0.0, 10);
    assert_eq!(results.len(), 1);
    // The fallback search gives every match a rank of 0.25.
    assert!(results[0]["fts_rank"].as_f64().expect("rank") > 0.5);
    assert_index_matches_facts(&plugin);
}

#[test]
fn search_scores_3_candidates_for_each_result() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let trusted = "fern grows well beside the shaded creek";
    let plugin = reopen_after(
        tmp.path(),
        &[
            "fern moss",
            "fern clay",
            "fern bark",
            "fern silt",
            "fern peat",
            trusted,
        ],
        "UPDATE facts SET trust_score = 1.0 WHERE content LIKE '%creek'",
    );

    // The index ranks the longest fact 6th, and its trust then puts it first.
    let results = plugin.search_facts("fern", None, 0.0, 2);
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["content"], trusted);
}

#[test]
fn an_index_that_was_never_filled_is_filled_on_open() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let conn = Connection::open(tmp.path().join("memory_store.db")).expect("create store");
    conn.execute_batch(SCHEMA).expect("create tables");
    conn.execute_batch("INSERT INTO facts (content) VALUES ('first fern note')")
        .expect("add fact");
    conn.execute_batch(FTS_SCHEMA).expect("create empty index");
    drop(conn);

    let plugin = open_plugin(tmp.path());
    plugin
        .add_fact("second fern note", "general", "")
        .expect("add fact");
    assert_eq!(found(&plugin, "fern"), 2);
}

#[test]
fn a_failed_fill_leaves_no_triggers() {
    let conn = Connection::open_in_memory().expect("open in-memory store");
    conn.execute_batch(SCHEMA).expect("create tables");
    conn.execute_batch("CREATE TABLE facts_fts(content, tags)")
        .expect("create a table that cannot be filled");

    ensure_fts_schema(&conn).expect_err("the fill fails");
    let triggers: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'",
            [],
            |row| row.get(0),
        )
        .expect("count triggers");
    assert_eq!(triggers, 0);
}

#[test]
fn older_triggers_are_replaced_on_open() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let facts = ["first fern note", "second fern note"];
    let plugin = reopen_after(tmp.path(), &facts, OLD_TRIGGERS);

    let old_triggers: i64 = plugin
        .with_conn(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master \
                 WHERE type = 'trigger' AND sql LIKE '%DELETE FROM facts_fts%'",
                [],
                |row| row.get(0),
            )
        })
        .expect("open store")
        .expect("count older triggers");
    assert_eq!(old_triggers, 0);

    let update = json!({"action": "update", "fact_id": 1, "content": "moss note"});
    assert_eq!(fact_store(&plugin, update)["updated"], json!(true));
    let remove = json!({"action": "remove", "fact_id": 2});
    assert_eq!(fact_store(&plugin, remove)["removed"], json!(true));
    assert_index_matches_facts(&plugin);
    assert_eq!(found(&plugin, "moss"), 1);
    assert_eq!(found(&plugin, "fern"), 0);
}

#[test]
fn a_duplicate_fact_does_not_rebuild_the_index() {
    let tmp = tempfile::tempdir().expect("create temp dir");
    let plugin = reopen_after(tmp.path(), &["fern note", "moss note"], "");
    let before = schema_version(&plugin);

    let update = json!({"action": "update", "fact_id": 1, "content": "moss note"});
    let result = fact_store(&plugin, update);
    let error = result["error"].as_str().expect("the update fails");
    assert!(error.contains("UNIQUE constraint failed"), "{error}");
    assert_eq!(schema_version(&plugin), before);
}
