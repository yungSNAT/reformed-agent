// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::SessionPersistence;

fn insert(store: &SessionPersistence, id: &str, platform: Option<&str>, created: &str, count: i64) {
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "INSERT INTO sessions (id, platform, created_at, updated_at, message_count)
             VALUES (?1, ?2, ?3, ?3, ?4)",
            rusqlite::params![id, platform, created, count],
        )
        .unwrap();
}

fn ids(page: &super::SessionPage) -> Vec<&str> {
    page.sessions.iter().map(|s| s.id.as_str()).collect()
}

#[test]
fn a_page_is_newest_first_without_tool_runs_and_names_where_the_next_starts() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("seed", &[], None, None, None, None)
        .unwrap();
    insert(&store, "a", Some("cli"), "2030-12-01T10:00:01+00:00", 4);
    insert(&store, "b", None, "2030-12-01T10:00:02+00:00", -3);
    insert(&store, "c", Some("tool"), "2030-12-01T10:00:03+00:00", 1);
    insert(&store, "d", Some("cli"), "2030-12-01T10:00:02+00:00", 1);

    let first = store.list_session_page(2, 0).unwrap();
    assert_eq!(ids(&first), ["d", "b"]);
    assert_eq!(first.next_offset, Some(2));
    // A count that is not a count reads as none.
    assert_eq!(first.sessions[1].message_count, 0);
    assert_eq!(first.sessions[1].platform, None);
    let rest = store.list_session_page(2, 2).unwrap();
    assert_eq!(ids(&rest), ["a", "seed"]);
    assert_eq!(rest.next_offset, None);
    assert_eq!(rest.sessions[0].message_count, 4);
    assert_eq!(rest.sessions[0].platform.as_deref(), Some("cli"));
    // A limit that no count can follow still answers.
    let all = store.list_session_page(usize::MAX, usize::MAX).unwrap();
    assert!(all.sessions.is_empty() && all.next_offset.is_none());
}

/// Each compression stores the replaced turns as a row ended by compression that copies the
/// session's platform, title and start; the conversation is still one entry, the live one.
#[test]
fn a_compressed_session_is_listed_once_as_its_live_conversation() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let old = vec![hermes_core::Message::user("OLD-TURN")];
    store
        .persist_session_after_compression(
            "live",
            &[old.clone(), old],
            &[hermes_core::Message::user("NEW-TURN")],
            None,
            Some("desktop"),
            None,
        )
        .unwrap();
    let page = store.list_session_page(5, 0).unwrap();
    assert_eq!(ids(&page), ["live"]);
    assert_eq!(page.sessions[0].preview, "NEW-TURN");
    assert_eq!(page.next_offset, None);
}

/// Paging is by offset, as documented: a session started between 2 page reads repeats the last
/// entry of the first page, and one deleted between them skips an entry.
#[test]
fn offsets_drift_when_sessions_are_added_or_deleted_between_pages() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("seed", &[], None, None, None, None)
        .unwrap();
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute("DELETE FROM sessions", [])
        .unwrap();
    for (id, second) in [("a", 1), ("b", 2), ("c", 3), ("d", 4)] {
        insert(
            &store,
            id,
            Some("cli"),
            &format!("2030-12-01T10:00:0{second}+00:00"),
            1,
        );
    }
    assert_eq!(ids(&store.list_session_page(2, 0).unwrap()), ["d", "c"]);
    insert(&store, "e", Some("cli"), "2030-12-01T10:00:05+00:00", 1);
    assert_eq!(ids(&store.list_session_page(2, 2).unwrap()), ["c", "b"]);

    assert_eq!(ids(&store.list_session_page(2, 0).unwrap()), ["e", "d"]);
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute("DELETE FROM sessions WHERE id = 'e'", [])
        .unwrap();
    assert_eq!(ids(&store.list_session_page(2, 2).unwrap()), ["b", "a"]);
}

#[test]
fn no_database_is_an_empty_page_and_makes_none_and_no_table_is_an_empty_page() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let empty = store.list_session_page(5, 0).unwrap();
    assert!(empty.sessions.is_empty() && empty.next_offset.is_none());
    assert!(!store.db_path().exists());

    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute_batch("CREATE TABLE other (id TEXT)")
        .unwrap();
    let empty = store.list_session_page(5, 0).unwrap();
    assert!(empty.sessions.is_empty() && empty.next_offset.is_none());
}

#[test]
fn a_file_that_is_not_a_database_is_an_error() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    std::fs::write(
        store.db_path(),
        "this is not a database file at all, just text",
    )
    .unwrap();
    let error = store.list_session_page(5, 0).unwrap_err().to_string();
    assert!(error.contains("not a database"), "{error}");
}

#[test]
fn a_directory_in_the_databases_place_is_an_error() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    std::fs::create_dir(store.db_path()).unwrap();
    let error = store.list_session_page(5, 0).unwrap_err().to_string();
    assert!(error.contains("Failed to"), "{error}");
}

fn user_message(store: &SessionPersistence, session: &str, content: &str) {
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "INSERT INTO messages (session_id, role, content, created_at)
             VALUES (?1, 'user', ?2, '2030-12-01T10:00:00+00:00')",
            rusqlite::params![session, content],
        )
        .unwrap();
}

#[test]
fn a_store_that_fails_whilst_being_read_is_an_error_not_an_empty_page() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("seed", &[], None, None, None, None)
        .unwrap();
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    for n in 0..400 {
        db.execute(
            "INSERT INTO sessions (id, platform, created_at, updated_at, system_prompt)
             VALUES (?1, 'cli', ?2, ?2, ?3)",
            rusqlite::params![
                format!("s{n:03}"),
                format!("2030-12-01T10:{:02}:{:02}+00:00", n / 60, n % 60),
                "p".repeat(2000)
            ],
        )
        .unwrap();
    }
    drop(db);
    // The schema page stays whole, so the query prepares and the read fails at its first step.
    let mut bytes = std::fs::read(store.db_path()).unwrap();
    let from = (bytes.len() / 4096 / 2).max(8) * 4096;
    bytes[from..].fill(0xAA);
    std::fs::write(store.db_path(), bytes).unwrap();
    store.ensure_db().unwrap();
    let error = store.list_session_page(200, 0).unwrap_err().to_string();
    assert!(error.contains("Failed to list sessions"), "{error}");
    // Whose conversation it is cannot be told, so its messages are not handed out.
    let error = store.load_local_session("s399").unwrap_err().to_string();
    assert!(error.contains("Failed to look up the session"), "{error}");
}

#[test]
fn a_store_an_older_build_made_is_listed_and_not_refused() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, platform TEXT DEFAULT 'cli',
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL, title TEXT,
                 message_count INTEGER DEFAULT 0);
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT,
                 created_at TEXT NOT NULL);
             INSERT INTO sessions (id, created_at, updated_at)
                 VALUES ('old', '2030-12-01T10:00:00+00:00', '2030-12-01T10:00:00+00:00');",
        )
        .unwrap();
    user_message(&store, "old", "from an older build");
    let page = store.list_session_page(5, 0).unwrap();
    assert_eq!(ids(&page), ["old"]);
    assert_eq!(page.sessions[0].preview, "from an older build");
}

#[test]
fn only_the_preview_is_lost_when_the_first_message_cannot_be_read_or_starts_with_blanks() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("seed", &[], None, None, None, None)
        .unwrap();
    insert(&store, "bytes", Some("cli"), "2030-12-01T10:00:02+00:00", 1);
    insert(
        &store,
        "blanks",
        Some("cli"),
        "2030-12-01T10:00:01+00:00",
        1,
    );
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "INSERT INTO messages (session_id, role, content, created_at)
             VALUES ('bytes', 'user', x'ff00', '2030-12-01T10:00:00+00:00')",
            [],
        )
        .unwrap();
    user_message(&store, "blanks", &format!("{}hello", " \n\t".repeat(100)));
    let page = store.list_session_page(5, 0).unwrap();
    assert_eq!(ids(&page), ["bytes", "blanks", "seed"]);
    assert_eq!(page.sessions[0].preview, "");
    assert_eq!(page.sessions[1].preview, "hello");
}

fn run(text: &str) -> hermes_core::AgentResult {
    hermes_core::AgentResult {
        messages: vec![hermes_core::Message::user(text)],
        ..Default::default()
    }
}

/// Saves session `id` as a chat's, as v0.25.4 and later 0.25 releases store it: the save names its
/// `conversation`, and a reset leaves an end reason. A row an older version saved names none.
fn save_chat(
    store: &SessionPersistence,
    id: &str,
    conversation: Option<&str>,
    reason: Option<&str>,
    result: &hermes_core::AgentResult,
) {
    store
        .persist_agent_result(id, result, None, Some("telegram"))
        .unwrap();
    let settings = conversation.map(|name| format!("{{\"_conversation\": \"{name}\"}}"));
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "UPDATE sessions SET model_config = ?2, end_reason = ?3 WHERE id = ?1",
            rusqlite::params![id, settings, reason],
        )
        .unwrap();
}

#[test]
fn recovering_a_prompt_preserves_changed_history_and_chat_platforms() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let prior = run("old");
    let current = run("new");
    store
        .persist_agent_result("local", &current, None, Some("desktop"))
        .unwrap();
    save_chat(&store, "telegram:1", Some("live"), None, &prior);
    for id in ["local", "telegram:1"] {
        store
            .recover_local_prompt(id, prior.messages.clone(), "pending".into(), None)
            .unwrap();
    }
    assert_eq!(store.load_session("local").unwrap(), current.messages);
    assert_eq!(store.load_session("telegram:1").unwrap(), prior.messages);
    assert_eq!(store.load_local_session("telegram:1").unwrap(), None);
}

/// Saves session `id` as a desktop turn that compressed it twice and left it holding `text`.
fn continue_on_the_desktop(store: &SessionPersistence, id: &str, text: &str) {
    let turn = hermes_core::AgentResult {
        compressed_transcripts: vec![run("old").messages; 2],
        ..run(text)
    };
    store
        .persist_agent_result(id, &turn, None, Some("desktop"))
        .unwrap();
}

/// The one session whose messages hold `word`, as a search finds it.
fn found(store: &SessionPersistence, word: &str) -> String {
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .query_row(
            "SELECT session_id FROM messages_fts WHERE messages_fts MATCH ?1",
            [word],
            |row| row.get(0),
        )
        .unwrap()
}

/// A chat's conversations stay out of what a client lists and opens: the live one, one that an
/// older version saved, one that names itself, a background run, and a moved one that a client
/// continued. Search and deletion still reach them.
#[test]
fn a_chat_platforms_conversations_are_neither_listed_nor_opened() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let reset = Some("session_reset");
    let named = uuid::Uuid::new_v4().to_string();
    let unnamed = uuid::Uuid::new_v4().to_string();
    save_chat(&store, &unnamed, None, reset, &run("heron"));
    save_chat(&store, &named, Some(&named), reset, &run("otter"));
    save_chat(&store, "telegram:1", Some("live"), None, &run("badger"));
    save_chat(&store, "bg_1", Some("run"), None, &run("falcon"));
    let chats = ["telegram:1", "bg_1", named.as_str(), unnamed.as_str()];
    let own = [hermes_core::Message::user("mine")];
    store
        .persist_session("own", &own, None, Some("desktop"), None, None)
        .unwrap();

    let assert_hidden = || {
        let page = store.list_session_page(1, 0).unwrap();
        assert_eq!(ids(&page), ["own"]);
        assert_eq!(page.next_offset, None);
        let recent = store.most_recent_interactive_session(|_| true).unwrap();
        assert_eq!(recent.as_deref(), Some("own"));
        for id in chats {
            assert_eq!(store.load_local_session(id).unwrap(), None, "{id}");
        }
    };
    assert_hidden();
    // A client of an earlier version continued all but the live one, and 2 compressions moved the
    // name away from the row that had one.
    for (id, text) in [
        (&unnamed, "heron"),
        (&named, "otter"),
        (&"bg_1".into(), "falcon"),
    ] {
        continue_on_the_desktop(&store, id, text);
    }
    assert_hidden();

    assert_eq!(
        store.load_local_session("own").unwrap().as_deref(),
        Some(&own[..])
    );
    assert_eq!(store.load_local_session("none").unwrap(), Some(Vec::new()));
    assert_eq!(found(&store, "falcon"), "bg_1");
    for id in chats {
        assert!(store.delete_session(id).unwrap(), "{id}");
    }
}

/// The rows that hold the turns a chat's compressions replaced do not open; the person's own do.
#[test]
fn a_chats_compressed_turns_do_not_open() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let turn = hermes_core::AgentResult {
        compressed_transcripts: vec![run("old").messages; 2],
        ..run("new")
    };
    let compressed = || -> Vec<String> {
        rusqlite::Connection::open(store.db_path())
            .unwrap()
            .prepare("SELECT id FROM sessions WHERE end_reason = 'compression'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    for count in [2, 4] {
        save_chat(&store, "telegram:1", Some("live"), None, &turn);
        let rows = compressed();
        assert_eq!(rows.len(), count);
        for id in rows {
            assert_eq!(store.load_local_session(&id).unwrap(), None, "{id}");
        }
    }
    let chats = compressed();
    for platform in ["cli", "desktop"] {
        store
            .persist_agent_result(platform, &turn, None, Some(platform))
            .unwrap();
    }
    let own: Vec<_> = compressed();
    assert_eq!(own.len(), chats.len() + 4);
    for id in own.iter().filter(|id| !chats.contains(id)) {
        let messages = store.load_local_session(id).unwrap();
        assert_eq!(messages, Some(run("old").messages), "{id}");
    }
}

/// An imported session can have ended by a reset, and any settings text, and is the person's own.
/// It stays so once continued on the desktop, also after compressions.
#[test]
fn a_persons_own_session_is_listed_whatever_it_ended_with() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let uuid = || uuid::Uuid::new_v4().to_string();
    let editor = uuid();
    let own = [
        (uuid(), "telegram", "user_exit", None),
        (
            uuid(),
            "cli",
            "user_exit",
            Some("{\"_conversation\": null}"),
        ),
        (uuid().replace('-', ""), "desktop", "session_reset", None),
        (
            "20261127_080000_a1b2c3".into(),
            "desktop",
            "session_reset",
            None,
        ),
        (uuid(), "acp", "session_reset", None),
        (uuid(), "cli", "session_reset", None),
        (uuid(), "tui", "session_reset", None),
        (uuid(), "desktop", "session_reset", Some("not JSON")),
        (
            editor.clone(),
            "acp",
            "session_reset",
            Some("{\"cwd\": \".\"}"),
        ),
    ];
    for (id, platform, reason, settings) in &own {
        store
            .persist_session(id, &run("mine").messages, None, Some(platform), None, None)
            .unwrap();
        rusqlite::Connection::open(store.db_path())
            .unwrap()
            .execute(
                "UPDATE sessions SET end_reason = ?2, model_config = ?3 WHERE id = ?1",
                rusqlite::params![id, reason, settings],
            )
            .unwrap();
    }
    continue_on_the_desktop(&store, &editor, "mine");
    let page = store.list_session_page(own.len(), 0).unwrap();
    assert_eq!(page.sessions.len(), own.len());
    for (id, ..) in &own {
        assert_eq!(
            store.load_local_session(id).unwrap(),
            Some(run("mine").messages),
            "{id}"
        );
    }
}
