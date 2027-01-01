// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::{persist_gateway_result, SessionPersistence};
use hermes_core::{AgentError, AgentResult, FunctionCall, Message, MessageRole, ToolCall};
use rusqlite::Connection;

const TRIGRAM_AND_AUDIT_SQL: &str = "
    CREATE VIRTUAL TABLE messages_fts_trigram USING fts5(
        content,
        session_id UNINDEXED,
        role UNINDEXED,
        content='messages',
        content_rowid='id',
        tokenize='trigram'
    );
    CREATE TRIGGER messages_trigram_ai AFTER INSERT ON messages BEGIN
        INSERT INTO messages_fts_trigram(rowid, content, session_id, role)
        VALUES (new.id, new.content, new.session_id, new.role);
    END;
    CREATE TRIGGER messages_trigram_ad AFTER DELETE ON messages BEGIN
        INSERT INTO messages_fts_trigram(messages_fts_trigram, rowid, content, session_id, role)
        VALUES ('delete', old.id, old.content, old.session_id, old.role);
    END;
    CREATE TRIGGER messages_trigram_au AFTER UPDATE ON messages BEGIN
        INSERT INTO messages_fts_trigram(messages_fts_trigram, rowid, content, session_id, role)
        VALUES ('delete', old.id, old.content, old.session_id, old.role);
        INSERT INTO messages_fts_trigram(rowid, content, session_id, role)
        VALUES (new.id, new.content, new.session_id, new.role);
    END;
    CREATE TABLE flush_audit (op TEXT NOT NULL);
    CREATE TRIGGER audit_messages_ai AFTER INSERT ON messages BEGIN
        INSERT INTO flush_audit(op) VALUES ('insert');
    END;
    CREATE TRIGGER audit_messages_ad AFTER DELETE ON messages BEGIN
        INSERT INTO flush_audit(op) VALUES ('delete');
    END;";

fn setup_store() -> (tempfile::TempDir, SessionPersistence, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(dir.path());
    store.ensure_db().unwrap();
    let conn = Connection::open(store.db_path()).unwrap();
    conn.execute_batch(TRIGRAM_AND_AUDIT_SQL).unwrap();
    (dir, store, conn)
}

fn save(store: &SessionPersistence, id: &str, messages: &[Message]) -> Result<(), AgentError> {
    store.persist_session(id, messages, None, None, None, None)
}

fn active_ids(conn: &Connection, session_id: &str) -> Vec<i64> {
    let mut stmt = conn
        .prepare("SELECT id FROM messages WHERE session_id = ?1 AND active = 1 ORDER BY id")
        .unwrap();
    stmt.query_map([session_id], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn reset_audit(conn: &Connection) {
    conn.execute("DELETE FROM flush_audit", []).unwrap();
}

fn audit_counts(conn: &Connection) -> (i64, i64) {
    conn.query_row(
        "SELECT COALESCE(SUM(op = 'insert'), 0), COALESCE(SUM(op = 'delete'), 0) FROM flush_audit",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
    .unwrap()
}

fn session_message_count(conn: &Connection, session_id: &str) -> i64 {
    conn.query_row(
        "SELECT message_count FROM sessions WHERE id = ?1",
        [session_id],
        |row| row.get(0),
    )
    .unwrap()
}

fn fts_hits(conn: &Connection, table: &str, query: &str) -> i64 {
    let sql = format!("SELECT COUNT(*) FROM {table} WHERE {table} MATCH ?1");
    conn.query_row(&sql, [query], |row| row.get(0)).unwrap()
}

fn assert_fts_integrity(conn: &Connection) {
    for table in ["messages_fts", "messages_fts_trigram"] {
        let sql = format!("INSERT INTO {table}({table}, rank) VALUES('integrity-check', 1)");
        conn.execute(&sql, []).unwrap();
    }
}

fn rich_transcript() -> Vec<Message> {
    let mut assistant = Message::assistant_with_tool_calls(
        Some("checking weather".into()),
        vec![ToolCall {
            id: "call_1".into(),
            function: FunctionCall {
                name: "lookup".into(),
                arguments: r#"{"city":"Perth"}"#.into(),
            },
            extra_content: None,
        }],
    );
    assistant.reasoning_content = Some("need weather lookup".into());
    let mut tool = Message::tool_result("call_1", "sunny forecast");
    tool.name = Some("lookup".into());
    vec![
        Message::system("be concise"),
        Message::user("weather please"),
        assistant,
        tool,
    ]
}

fn divergence_variants() -> Vec<Message> {
    let mut base = Message {
        role: MessageRole::User,
        content: None,
        tool_calls: None,
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        anthropic_content_blocks: None,
        cache_control: None,
    };
    let mut out = Vec::new();
    base.content = Some(String::new());
    out.push(base.clone());
    base.role = MessageRole::Assistant;
    out.push(base.clone());
    base.tool_call_id = Some("tc_1".into());
    out.push(base.clone());
    base.name = Some("calc".into());
    out.push(base.clone());
    base.tool_calls = Some(Vec::new());
    out.push(base.clone());
    base.tool_calls = Some(vec![ToolCall {
        id: "c1".into(),
        function: FunctionCall {
            name: "calc".into(),
            arguments: "{}".into(),
        },
        extra_content: None,
    }]);
    out.push(base.clone());
    base.reasoning_content = Some("step one".into());
    out.push(base);
    out
}

#[test]
fn incremental_flush_exact_match_performs_zero_writes() {
    let (_dir, store, conn) = setup_store();
    let transcript = rich_transcript();
    save(&store, "exact", &transcript).unwrap();
    let ids_before = active_ids(&conn, "exact");
    reset_audit(&conn);

    save(&store, "exact", &transcript).unwrap();

    assert_eq!(audit_counts(&conn), (0, 0));
    assert_eq!(active_ids(&conn, "exact"), ids_before);
    assert_eq!(session_message_count(&conn, "exact"), 4);
    assert_eq!(store.load_session("exact").unwrap(), transcript);
    assert_fts_integrity(&conn);
}

#[test]
fn incremental_flush_pure_append_preserves_prefix_and_indexes_both() {
    let (_dir, store, conn) = setup_store();
    let mut transcript = vec![
        Message::user("cobalt lantern"),
        Message::assistant("amber compass"),
    ];
    save(&store, "append", &transcript).unwrap();
    let ids_before = active_ids(&conn, "append");
    reset_audit(&conn);

    transcript.push(Message::user("velvet prism"));
    transcript.push(Message::assistant("quartz beacon"));
    save(&store, "append", &transcript).unwrap();

    let ids_after = active_ids(&conn, "append");
    assert_eq!(audit_counts(&conn), (2, 0));
    assert_eq!(ids_after.len(), 4);
    assert_eq!(&ids_after[..2], ids_before.as_slice());
    assert!(ids_after[2] > ids_after[1]);
    assert_eq!(session_message_count(&conn, "append"), 4);
    assert_eq!(fts_hits(&conn, "messages_fts", "lantern"), 1);
    assert_eq!(fts_hits(&conn, "messages_fts", "prism"), 1);
    assert_eq!(fts_hits(&conn, "messages_fts_trigram", "lante"), 1);
    assert_eq!(fts_hits(&conn, "messages_fts_trigram", "beaco"), 1);
    assert_fts_integrity(&conn);
}

#[test]
fn incremental_flush_prompt_edit_preserves_prior_messages_and_times() {
    let (_dir, store, conn) = setup_store();
    let mut result = AgentResult {
        messages: rich_transcript(),
        ..AgentResult::default()
    };
    let persist = |run: &AgentResult| store.persist_desktop_result("desk", run, "m".into());
    persist(&result).unwrap();
    conn.execute(
        "UPDATE messages SET created_at = printf('2000-01-01T00:00:%02dZ', id)",
        [],
    )
    .unwrap();
    let times = || {
        conn.prepare("SELECT created_at FROM messages WHERE session_id = 'desk' ORDER BY id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<String>>>()
            .unwrap()
    };
    let before = times();
    let ids = active_ids(&conn, "desk");
    result.messages[0] = Message::system("answer briefly");
    {
        let tx = conn.unchecked_transaction().unwrap();
        assert!(
            !SessionPersistence::active_history_matches(&tx, "desk", &result.messages).unwrap()
        );
    }
    result.messages.push(Message::assistant("sunny in Perth"));
    reset_audit(&conn);
    persist(&result).unwrap();

    assert_eq!(&times()[1..4], &before[1..]);
    assert_eq!(&active_ids(&conn, "desk")[..4], ids.as_slice());
    assert_eq!(audit_counts(&conn), (1, 0));
    assert_eq!(store.load_session("desk").unwrap(), result.messages);
    for table in ["messages_fts", "messages_fts_trigram"] {
        assert_eq!(fts_hits(&conn, table, "concise"), 0);
        assert_eq!(fts_hits(&conn, table, "briefly"), 1);
    }
    assert_fts_integrity(&conn);
}

#[test]
fn incremental_flush_prompt_edit_replaces_only_the_changed_active_tail() {
    let (_dir, store, conn) = setup_store();
    let mut messages = vec![
        Message::system("original"),
        Message::user("retained"),
        Message::assistant("obsolete"),
        Message::user("rewound"),
    ];
    save(&store, "edit", &messages).unwrap();
    let before = active_ids(&conn, "edit");
    store.rewind_active_user_turns("edit", 1).unwrap();
    messages.truncate(3);
    messages[0] = Message::system("replacement");
    messages[2] = Message::assistant("corrected");
    reset_audit(&conn);

    save(&store, "edit", &messages).unwrap();
    assert_eq!(audit_counts(&conn), (1, 1));
    let after = active_ids(&conn, "edit");
    assert_eq!(&after[..2], &before[..2]);
    assert!(after[2] > before[3]);
    assert_eq!(store.load_session("edit").unwrap(), messages);
    let inactive: String = conn
        .query_row(
            "SELECT content FROM messages WHERE id = ?1 AND active = 0",
            [before[3]],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(inactive, "rewound");
    assert_fts_integrity(&conn);
}

#[test]
fn incremental_flush_prompt_edit_rolls_back_with_the_turn() {
    let (_dir, store, conn) = setup_store();
    let original = [Message::system("plain"), Message::user("question")];
    save(&store, "atomic", &original).unwrap();
    let before = active_ids(&conn, "atomic");
    conn.execute_batch(
        "CREATE TRIGGER refuse_prompt BEFORE UPDATE OF content ON messages
         BEGIN SELECT RAISE(ABORT, 'prompt blocked'); END;
         CREATE TRIGGER refuse_append BEFORE INSERT ON messages
         BEGIN SELECT RAISE(ABORT, 'append blocked'); END;",
    )
    .unwrap();
    let changed = [
        Message::system("formal"),
        original[1].clone(),
        Message::assistant("answer"),
    ];
    let check_rollback = |reason: &str| {
        let error = save(&store, "atomic", &changed).unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
        assert_eq!(store.load_session("atomic").unwrap(), original);
        assert_eq!(active_ids(&conn, "atomic"), before);
        assert_eq!(session_message_count(&conn, "atomic"), 2);
        assert_eq!(fts_hits(&conn, "messages_fts", "plain"), 1);
        assert_eq!(fts_hits(&conn, "messages_fts", "formal"), 0);
        assert_fts_integrity(&conn);
    };
    check_rollback("prompt blocked");
    conn.execute_batch("DROP TRIGGER refuse_prompt").unwrap();
    check_rollback("append blocked");
}

#[test]
fn incremental_flush_middle_divergence_replaces_only_tail() {
    let (_dir, store, conn) = setup_store();
    let initial = vec![
        Message::user("cedar"),
        Message::assistant("birch"),
        Message::user("maple"),
        Message::assistant("spruce"),
    ];
    save(&store, "s1", &initial).unwrap();
    save(&store, "other", &[Message::user("untouched")]).unwrap();
    let s1_before = active_ids(&conn, "s1");
    let other_before = active_ids(&conn, "other");
    reset_audit(&conn);

    let edited = vec![
        Message::user("cedar"),
        Message::assistant("birch"),
        Message::user("willow"),
        Message::assistant("alder"),
    ];
    save(&store, "s1", &edited).unwrap();

    let s1_after = active_ids(&conn, "s1");
    assert_eq!(audit_counts(&conn), (2, 2));
    assert_eq!(&s1_after[..2], &s1_before[..2]);
    assert!(s1_after[2] > s1_before[3]);
    assert_eq!(active_ids(&conn, "other"), other_before);
    assert_eq!(store.load_session("s1").unwrap(), edited);
    assert_eq!(fts_hits(&conn, "messages_fts", "maple"), 0);
    assert_eq!(fts_hits(&conn, "messages_fts_trigram", "spruc"), 0);
    assert_eq!(fts_hits(&conn, "messages_fts", "cedar"), 1);
    assert_eq!(fts_hits(&conn, "messages_fts_trigram", "willo"), 1);
    reset_audit(&conn);
    save(&store, "other", &[Message::user("untouched")]).unwrap();
    assert_eq!(audit_counts(&conn), (0, 0));
    assert_eq!(active_ids(&conn, "other"), other_before);
    assert_eq!(store.load_session("s1").unwrap(), edited);
    assert_fts_integrity(&conn);
}

#[test]
fn incremental_flush_truncation_deletes_only_tail() {
    let (_dir, store, conn) = setup_store();
    let full = vec![
        Message::user("one"),
        Message::assistant("two"),
        Message::user("three"),
        Message::assistant("four"),
    ];
    save(&store, "trunc", &full).unwrap();
    let ids_before = active_ids(&conn, "trunc");
    reset_audit(&conn);

    save(&store, "trunc", &full[..2]).unwrap();

    assert_eq!(audit_counts(&conn), (0, 2));
    assert_eq!(active_ids(&conn, "trunc").as_slice(), &ids_before[..2]);
    assert_eq!(session_message_count(&conn, "trunc"), 2);
    assert_eq!(fts_hits(&conn, "messages_fts", "one"), 1);
    assert_eq!(fts_hits(&conn, "messages_fts", "three"), 0);
    assert_eq!(fts_hits(&conn, "messages_fts_trigram", "fou"), 0);
    assert_fts_integrity(&conn);
}

#[test]
fn incremental_flush_empty_reset_clears_active_only() {
    let (_dir, store, conn) = setup_store();
    let turns = vec![
        Message::user("keptone"),
        Message::assistant("kepttwo"),
        Message::user("rewoundone"),
        Message::assistant("rewoundtwo"),
    ];
    save(&store, "reset", &turns).unwrap();
    store.rewind_active_user_turns("reset", 1).unwrap();
    reset_audit(&conn);

    save(&store, "reset", &turns[..3]).unwrap();
    assert_eq!(audit_counts(&conn), (1, 0));
    assert_eq!(store.load_session("reset").unwrap().as_slice(), &turns[..3]);

    reset_audit(&conn);
    save(&store, "reset", &[]).unwrap();

    let inactive: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id = 'reset' AND active = 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(audit_counts(&conn), (0, 3));
    assert!(active_ids(&conn, "reset").is_empty());
    assert_eq!(session_message_count(&conn, "reset"), 0);
    assert_eq!(inactive, 2);

    reset_audit(&conn);
    save(&store, "reset", &[]).unwrap();
    assert_eq!(audit_counts(&conn), (0, 0));
    assert_fts_integrity(&conn);
}

#[test]
fn incremental_flush_detects_null_vs_empty_and_metadata_divergence() {
    let (_dir, store, conn) = setup_store();
    let initial = Message {
        role: MessageRole::User,
        content: None,
        tool_calls: None,
        tool_call_id: None,
        name: None,
        reasoning_content: None,
        anthropic_content_blocks: None,
        cache_control: None,
    };
    save(&store, "meta", &[initial]).unwrap();
    let mut prev_id = active_ids(&conn, "meta")[0];

    for variant in divergence_variants() {
        reset_audit(&conn);
        save(&store, "meta", std::slice::from_ref(&variant)).unwrap();
        let next_id = active_ids(&conn, "meta")[0];
        assert_eq!(audit_counts(&conn), (1, 1));
        assert!(next_id > prev_id);
        assert_eq!(
            store.load_session("meta").unwrap().as_slice(),
            std::slice::from_ref(&variant)
        );
        prev_id = next_id;

        reset_audit(&conn);
        save(&store, "meta", &[variant]).unwrap();
        assert_eq!(audit_counts(&conn), (0, 0));
    }
    assert_fts_integrity(&conn);
}

#[test]
fn incremental_flush_reports_a_missing_message_table() {
    let conn = Connection::open_in_memory().unwrap();
    let error = SessionPersistence::active_message_prefix(&conn, "missing", &[]).unwrap_err();
    assert!(error.to_string().contains("no such table: messages"));
}

#[test]
fn incremental_flush_validates_the_entire_active_tail_before_deleting() {
    let initial = [
        Message::user("first"),
        Message::assistant("middle"),
        Message::user("last"),
    ];
    let (_dir, store, conn) = setup_store();
    save(&store, "damaged", &initial).unwrap();
    let ids = active_ids(&conn, "damaged");
    let id = ids[2];
    conn.execute(
        "UPDATE messages SET reasoning_content = CAST(x'ff' AS TEXT) WHERE id = ?1",
        [id],
    )
    .unwrap();
    reset_audit(&conn);
    let mut edited = initial.to_vec();
    edited[2] = Message::assistant("different role");
    for replacement in [
        edited,
        vec![Message::user("different")],
        initial[..1].to_vec(),
        initial[..2].to_vec(),
        Vec::new(),
    ] {
        let error = save(&store, "damaged", &replacement)
            .unwrap_err()
            .to_string();
        assert!(error.contains(&format!("message {id}, column reasoning_content")));
        assert_eq!(active_ids(&conn, "damaged"), ids);
        assert_eq!(audit_counts(&conn), (0, 0));
        assert_eq!(session_message_count(&conn, "damaged"), 3);
    }
    conn.execute(
        "UPDATE messages SET reasoning_content = NULL WHERE id = ?1",
        [id],
    )
    .unwrap();
    save(&store, "damaged", &initial[..1]).unwrap();
    assert_eq!(active_ids(&conn, "damaged"), &ids[..1]);
    assert_eq!(audit_counts(&conn), (0, 2));
    assert_fts_integrity(&conn);
}

#[test]
fn incremental_flush_rejects_unreadable_timestamps_before_retaining_rows() {
    let (_dir, store, conn) = setup_store();
    let messages = [Message::user("original")];
    save(&store, "time", &messages).unwrap();
    let page = || store.load_transcript_page_backward("time", None, 1);
    let time = page().unwrap().messages.remove(0).created_at;
    let ids = active_ids(&conn, "time");
    let id = ids[0];
    for bad in ["x'ff'", "CAST(x'ff' AS TEXT)"] {
        let sql = format!("UPDATE messages SET created_at = {bad} WHERE id = ?1");
        assert_eq!(conn.execute(&sql, [id]).unwrap(), 1);
        assert!(page().is_err());
        reset_audit(&conn);
        let error = save(&store, "time", &messages).unwrap_err().to_string();
        assert!(error.contains(&format!("message {id}, column created_at")));
        assert_eq!(audit_counts(&conn), (0, 0));
        assert_eq!(active_ids(&conn, "time"), ids);
    }
    conn.execute(
        "UPDATE messages SET created_at = ?1 WHERE id = ?2",
        rusqlite::params![time, id],
    )
    .unwrap();
    save(&store, "time", &messages).unwrap();
    assert_eq!(page().unwrap().messages[0].created_at, time);
    assert_eq!(audit_counts(&conn), (0, 0));
    assert_fts_integrity(&conn);
}

#[test]
fn incremental_flush_propagates_read_and_delete_errors() {
    let (_dir, store, conn) = setup_store();
    let initial = vec![Message::user("alpha"), Message::assistant("bravo")];
    save(&store, "err", &initial).unwrap();

    conn.execute(
        "UPDATE messages SET content = X'ff' WHERE session_id = 'err' AND role = 'user'",
        [],
    )
    .unwrap();
    let read_err = save(&store, "err", &initial).unwrap_err().to_string();
    assert!(read_err.contains("Failed to sync session messages:"));

    conn.execute(
        "UPDATE messages SET content = 'alpha' WHERE session_id = 'err' AND role = 'user'",
        [],
    )
    .unwrap();
    conn.execute_batch(
        "CREATE TRIGGER block_delete BEFORE DELETE ON messages
         BEGIN SELECT RAISE(ABORT, 'delete blocked'); END;",
    )
    .unwrap();
    let delete_err = save(&store, "err", &initial[..1]).unwrap_err().to_string();
    assert!(delete_err.contains("Failed to sync session messages:"));

    conn.execute_batch("DROP TRIGGER block_delete").unwrap();
    assert_eq!(store.load_session("err").unwrap(), initial);
    assert_eq!(session_message_count(&conn, "err"), 2);
}

/// A chat's turns reuse its stored rows. After a reset the earlier conversation keeps those rows
/// in a session of its own, even when the next one starts with the same message.
#[test]
fn incremental_flush_keeps_each_conversation_of_a_chat() {
    let (dir, store, conn) = setup_store();
    let save_turn = |conversation: &str, messages: &[Message]| {
        let result = AgentResult {
            messages: messages.to_vec(),
            ..AgentResult::default()
        };
        let home = dir.path().to_str();
        persist_gateway_result(home, "chat", Some(conversation), &result, "m", "telegram");
    };
    let mut first = vec![
        Message::user("hello"),
        Message::assistant("alpha"),
        Message::user("again"),
        Message::assistant("bravo"),
    ];
    save_turn("c1", &first[..2]);
    let opening_ids = active_ids(&conn, "chat");
    reset_audit(&conn);
    save_turn("c1", &first);
    assert_eq!(audit_counts(&conn), (2, 0));
    let first_ids = active_ids(&conn, "chat");
    assert_eq!(&first_ids[..2], opening_ids.as_slice());

    reset_audit(&conn);
    let second = vec![Message::user("hello"), Message::assistant("charlie")];
    save_turn("c2", &second);
    assert_eq!(audit_counts(&conn), (2, 0));
    assert_eq!(active_ids(&conn, "c1"), first_ids);
    assert_eq!(store.load_session("c1").unwrap(), first);
    assert_eq!(store.load_session("chat").unwrap(), second);

    // A turn that finishes after the reset adds to its own conversation.
    reset_audit(&conn);
    first.push(Message::user("late"));
    save_turn("c1", &first);
    assert_eq!(audit_counts(&conn), (1, 0));
    assert_eq!(store.load_session("c1").unwrap(), first);
    assert_eq!(store.load_session("chat").unwrap(), second);
    assert_fts_integrity(&conn);
}
