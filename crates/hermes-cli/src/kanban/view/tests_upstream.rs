// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Boards built from upstream's own schema: cell types, priority order, crash recovery
//! and the rule that the viewer never writes to a board.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode};
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use rusqlite::ffi;

use super::live::{reload_if_changed, run_loop_with, LiveState};
use super::snapshot::visible_columns;
use super::source::{compute_source_fingerprint, load_view, sqlite_readonly_uri};
use super::sqlite::{is_retryable_sqlite_err, open_readonly_snapshot, read_sqlite_board_readonly};
use super::tests::{
    create_upstream_board, key, sample_task, write_full_sqlite_db, write_json_store,
};
use super::{parse_view_options, render_kanban_view_once_in, ViewOptions};
use crate::kanban::{kanban_store_path_in, KanbanBoard, KanbanLane, KanbanStore, KanbanTask};

fn todo_ids(home: &Path, args: &[&str]) -> Vec<String> {
    let opts = parse_view_options(args).unwrap();
    let loaded = load_view(home, &opts).unwrap();
    visible_columns(&LiveState::new(opts, loaded, false))
        .into_iter()
        .filter(|column| column.name == "todo")
        .flat_map(|column| column.cards)
        .map(|card| card.id)
        .collect()
}

fn json_board(id: &str, tasks: Vec<KanbanTask>) -> KanbanBoard {
    KanbanBoard {
        id: id.to_string(),
        name: id.to_string(),
        project_path: None,
        created_at: "2026-12-26T00:00:00Z".to_string(),
        updated_at: "2026-12-26T00:00:00Z".to_string(),
        next_task_seq: 10,
        tasks,
        archived: Vec::new(),
    }
}

/// Copy a board and 1 sidecar while its writer is still open, as a crash would leave them.
fn copy_crashed_board(src: &Path, dst: &Path, sidecar: &str) {
    std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
    for suffix in ["", sidecar] {
        let bytes = std::fs::read(format!("{}{suffix}", src.display())).unwrap();
        assert!(!bytes.is_empty());
        std::fs::write(format!("{}{suffix}", dst.display()), bytes).unwrap();
    }
}

/// Every file below `dir` except SQLite's transient `-shm` index, with its bytes.
fn board_files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(board_files(&path));
        } else if !path.to_string_lossy().ends_with("-shm") {
            let bytes = std::fs::read(&path).unwrap();
            files.insert(path, bytes);
        }
    }
    files
}

#[test]
fn upstream_board_with_a_running_task_loads_completely() {
    let home = tempfile::tempdir().unwrap();
    drop(create_upstream_board(
        &home.path().join("kanban.db"),
        "INSERT INTO tasks (id, title, status, current_run_id, created_at) VALUES
            ('t_1', 'Queued', 'ready', NULL, 10),
            ('t_2', 'In flight', 'running', 7, 20),
            ('t_3', 'Finished', 'done', NULL, 30);
         INSERT INTO task_runs (id, task_id, status, started_at)
         VALUES (7, 't_2', 'running', 20);",
    ));

    let loaded = load_view(home.path(), &ViewOptions::default()).unwrap();
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let cards: Vec<_> = loaded.boards[0]
        .cards
        .iter()
        .map(|card| (card.id.as_str(), card.priority, card.has_active_run))
        .collect();
    assert_eq!(
        cards,
        [
            ("t_1", Some(0), false),
            ("t_2", Some(0), true),
            ("t_3", Some(0), false),
        ]
    );
    let snap = render_kanban_view_once_in(home.path(), &["--once"]).unwrap();
    assert!(snap.contains("In flight") && snap.contains("[RUN]"));
}

#[test]
fn cells_of_an_undeclared_type_do_not_stop_the_board_loading() {
    let home = tempfile::tempdir().unwrap();
    let db = home.path().join("kanban.db");
    drop(create_upstream_board(
        &db,
        "INSERT INTO tasks (id, title, status, assignee, current_run_id, created_at)
         VALUES ('t_1', CAST(X'46FF6F' AS TEXT), 'todo', X'616C696365', 1.5, 1);",
    ));

    let board = read_sqlite_board_readonly(&db, "default", true).unwrap();
    assert_eq!(board.cards[0].title, "F\u{fffd}o");
    assert_eq!(board.cards[0].assignee.as_deref(), Some("alice"));
    assert_eq!(board.cards[0].tenant, None);
    assert!(board.cards[0].has_active_run);
}

#[test]
fn sqlite_cards_sort_by_highest_priority_then_oldest() {
    let home = tempfile::tempdir().unwrap();
    drop(create_upstream_board(
        &home.path().join("kanban.db"),
        "INSERT INTO tasks (id, title, status, created_at) VALUES
            ('t_default_new', 'A', 'todo', 30),
            ('t_default_old', 'B', 'todo', 10);
         INSERT INTO tasks (id, title, status, priority, created_at) VALUES
            ('t_null', 'C', 'todo', NULL, 1),
            ('t_negative', 'D', 'todo', -3, 1),
            ('t_five_late', 'E', 'todo', 5, 50),
            ('t_five_b', 'F', 'todo', 5, 40),
            ('t_five_a', 'G', 'todo', 5, 40),
            ('t_thousand', 'H', 'todo', 1000, 60);",
    ));

    assert_eq!(
        todo_ids(home.path(), &["--once"]),
        [
            "t_thousand",
            "t_five_a",
            "t_five_b",
            "t_five_late",
            "t_default_old",
            "t_default_new",
            "t_negative",
            "t_null",
        ]
    );
}

#[test]
fn json_cards_sort_from_priority_1_and_precede_sqlite_cards_when_merged() {
    let home = tempfile::tempdir().unwrap();
    let todo = |id: &str, priority| sample_task(id, "Card", KanbanLane::Todo, priority);
    let store = KanbanStore {
        schema_version: 1,
        current_board_id: "main".to_string(),
        boards: vec![
            json_board("main", vec![todo("K-4", 3), todo("K-9", 1), todo("K-1", 1)]),
            json_board("ops", vec![todo("K-3", 2)]),
        ],
    };
    let path = kanban_store_path_in(home.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
    drop(create_upstream_board(
        &home.path().join("kanban.db"),
        "INSERT INTO tasks (id, title, status, priority, created_at) VALUES
            ('t_low', 'Low', 'todo', 0, 1),
            ('t_high', 'High', 'todo', 5, 2);",
    ));

    assert_eq!(todo_ids(home.path(), &["main"]), ["K-1", "K-9", "K-4"]);
    assert_eq!(todo_ids(home.path(), &["default"]), ["t_high", "t_low"]);
    assert_eq!(
        todo_ids(home.path(), &["--all-boards"]),
        ["K-1", "K-9", "K-3", "K-4", "t_high", "t_low"]
    );
}

#[test]
fn only_open_and_shm_failures_retry_as_immutable() {
    let retries = |code| {
        is_retryable_sqlite_err(&rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))
    };
    for code in [
        ffi::SQLITE_CANTOPEN,
        ffi::SQLITE_READONLY_RECOVERY,
        ffi::SQLITE_READONLY_CANTLOCK,
        ffi::SQLITE_READONLY_CANTINIT,
        ffi::SQLITE_READONLY_DIRECTORY,
    ] {
        assert!(retries(code), "{code} must retry");
    }
    for code in [
        ffi::SQLITE_READONLY,
        ffi::SQLITE_READONLY_ROLLBACK,
        ffi::SQLITE_READONLY_DBMOVED,
        ffi::SQLITE_IOERR,
        ffi::SQLITE_IOERR_READ,
        ffi::SQLITE_IOERR_SHMOPEN,
        ffi::SQLITE_BUSY,
        ffi::SQLITE_CORRUPT,
        ffi::SQLITE_NOTADB,
    ] {
        assert!(!retries(code), "{code} must be reported");
    }
    assert!(!is_retryable_sqlite_err(&rusqlite::Error::InvalidQuery));
}

#[test]
fn half_committed_board_is_reported_and_left_for_its_writer_to_recover() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live/kanban.db");
    // The 1-page cache makes SQLite write changed pages to the database before the commit.
    let writer = create_upstream_board(
        &live,
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 200)
         INSERT INTO tasks (id, title, body, status, created_at)
         SELECT 't_' || i, 'whole', printf('%1000s', ''), 'todo', i FROM n;
         PRAGMA cache_size = 1;
         BEGIN;
         UPDATE tasks SET title = 'half!';",
    );
    let crashed = dir.path().join("crashed/kanban.db");
    copy_crashed_board(&live, &crashed, "-journal");
    drop(writer);
    let before = board_files(dir.path());

    let count_half = |immutable| {
        let uri = sqlite_readonly_uri(&crashed, immutable).unwrap();
        open_readonly_snapshot(&uri).unwrap().query_row(
            "SELECT COUNT(*) FROM tasks WHERE title = 'half!'",
            [],
            |row| row.get::<_, i64>(0),
        )
    };
    assert!(count_half(true).unwrap() > 0, "the copy is half-committed");
    let err = count_half(false).unwrap_err();
    assert_eq!(
        err.sqlite_error().map(|failure| failure.extended_code),
        Some(ffi::SQLITE_READONLY_ROLLBACK)
    );

    assert!(read_sqlite_board_readonly(&crashed, "crashed", true).is_err());
    assert_eq!(board_files(dir.path()), before);
}

#[test]
fn sqlite_connections_refuse_writes_with_and_without_query_only() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("kanban.db");
    write_full_sqlite_db(&db);
    for immutable in [false, true] {
        let conn = open_readonly_snapshot(&sqlite_readonly_uri(&db, immutable).unwrap()).unwrap();
        assert!(conn.is_readonly(rusqlite::MAIN_DB).unwrap());
        let query_only: i64 = conn
            .query_row("PRAGMA query_only", [], |row| row.get(0))
            .unwrap();
        assert_eq!(query_only, 1);
        assert!(conn.execute("DELETE FROM tasks", []).is_err());
        conn.execute_batch("PRAGMA query_only = OFF;").unwrap();
        assert!(conn.execute("DELETE FROM tasks", []).is_err());
    }
}

#[test]
fn viewer_never_writes_to_json_or_sqlite_boards() {
    let scratch = tempfile::tempdir().unwrap();
    let live = scratch.path().join("kanban.db");
    let writer = create_upstream_board(
        &live,
        "PRAGMA journal_mode = WAL;
         INSERT INTO tasks (id, title, status, created_at)
         VALUES ('t_wal', 'Only in the WAL', 'ready', 1);",
    );

    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let json = write_json_store(home);
    write_full_sqlite_db(&home.join("kanban.db"));
    let wal = home.join("kanban/boards/wal/kanban.db");
    copy_crashed_board(&live, &wal, "-wal");
    drop(writer);
    let before = board_files(home);

    let snap = render_kanban_view_once_in(home, &["wal", "--once"]).unwrap();
    assert!(snap.contains("Only in the WAL") && !snap.contains("[immutable]"));
    for args in [
        &["--once"][..],
        &["--list"][..],
        &["--all-boards", "--all-columns", "--once"][..],
        &["--db", json.to_str().unwrap(), "--once"][..],
        &["--db", wal.to_str().unwrap(), "--once"][..],
    ] {
        render_kanban_view_once_in(home, args).unwrap();
        assert_eq!(board_files(home), before, "{args:?}");
    }

    let opts = ViewOptions::default();
    let mut fingerprint = compute_source_fingerprint(home, &opts);
    let mut state = LiveState::new(opts.clone(), load_view(home, &opts).unwrap(), true);
    let mut codes = "rjkghlae][r".chars().map(KeyCode::Char);
    let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
    run_loop_with(
        &mut terminal,
        &mut state,
        |_| Ok(Some(Event::Key(key(codes.next().unwrap_or(KeyCode::Esc))))),
        |opts, force, had_error| reload_if_changed(home, opts, &mut fingerprint, force, had_error),
    )
    .unwrap();
    assert!(state.last_error.is_none());
    assert_eq!(board_files(home), before);
}
