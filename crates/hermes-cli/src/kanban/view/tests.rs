// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Unit tests for the strictly read-only terminal Kanban board viewer.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use rusqlite::Connection;

use super::source::read_json_store_readonly_bounded;
use super::{
    normalize_column_name, parse_view_options, render_kanban_view_once_in, BoardSnapshot,
    LoadedView, SourceKind, ViewCard, ViewColumnFilter,
};
use crate::kanban::{KanbanBoard, KanbanLane, KanbanStore, KanbanTask};

pub(super) fn sample_task(id: &str, title: &str, lane: KanbanLane, priority: u8) -> KanbanTask {
    KanbanTask {
        id: id.to_string(),
        title: title.to_string(),
        lane,
        priority,
        assignee: Some("dev".to_string()),
        tenant: Some("acme".to_string()),
        description: None,
        depends_on: vec!["K-0000".to_string()],
        blocked_reason: (lane == KanbanLane::Blocked).then(|| "waiting review".to_string()),
        background_job_id: (lane == KanbanLane::Doing).then(|| "job-9".to_string()),
        run_summary: None,
        created_at: "2026-12-26T00:00:00Z".to_string(),
        updated_at: "2026-12-26T00:00:00Z".to_string(),
        started_at: None,
        completed_at: None,
        attachments: Vec::new(),
        goal_mode: false,
        goal_max_turns: None,
    }
}

pub(super) fn write_json_store(home: &Path) -> std::path::PathBuf {
    let dir = home.join("alpha").join("kanban");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("boards.json");
    let store = KanbanStore {
        schema_version: 1,
        current_board_id: "ops".to_string(),
        boards: vec![
            KanbanBoard {
                id: "main".to_string(),
                name: "Main".to_string(),
                project_path: None,
                created_at: "2026-12-26T00:00:00Z".to_string(),
                updated_at: "2026-12-26T00:00:00Z".to_string(),
                next_task_seq: 3,
                tasks: vec![
                    sample_task("K-0001", "Fix\x1b[31m parser\x1b[0m", KanbanLane::Doing, 1),
                    sample_task("K-0002", "Wait on\u{202e} upstream", KanbanLane::Blocked, 2),
                ],
                archived: vec![sample_task("K-0000", "Old ship", KanbanLane::Done, 3)],
            },
            KanbanBoard {
                id: "ops".to_string(),
                name: "Ops".to_string(),
                project_path: None,
                created_at: "2026-12-26T00:00:00Z".to_string(),
                updated_at: "2026-12-26T00:00:00Z".to_string(),
                next_task_seq: 2,
                tasks: vec![sample_task("K-0010", "Rotate keys", KanbanLane::Todo, 1)],
                archived: Vec::new(),
            },
        ],
    };
    std::fs::write(&path, serde_json::to_vec_pretty(&store).unwrap()).unwrap();
    path
}

/// Create a board with upstream's own schema, then run `sql` to fill it.
pub(super) fn create_upstream_board(path: &Path, sql: &str) -> Connection {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(include_str!(
        "../../../tests/fixtures/kanban_upstream_schema.sql"
    ))
    .unwrap();
    conn.execute_batch(sql).unwrap();
    conn
}

pub(super) fn write_full_sqlite_db(path: &Path) {
    create_upstream_board(
        path,
        "INSERT INTO tasks
            (id, title, status, priority, assignee, tenant, current_run_id, created_at)
         VALUES
            ('t_1', 'Build viewer', 'running', 1, 'alice', 'core', 7, 10),
            ('t_2', 'Await signoff', 'review', 2, 'bob', NULL, NULL, 20),
            ('t_3', 'Old card', 'archived', 3, NULL, NULL, NULL, 30),
            ('t_4', 'Custom stage', 'qa', 4, NULL, NULL, NULL, 40),
            ('t_5', 'Blank status', '   ', NULL, NULL, NULL, NULL, 50);
         INSERT INTO task_links VALUES ('t_0', 't_1');",
    );
}

pub(super) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub(super) fn make_solo_loaded(card_count: usize) -> LoadedView {
    let cards = (0..card_count)
        .map(|i| ViewCard {
            id: format!("K-{i:04}"),
            title: format!("Item {i}"),
            column: "todo".into(),
            priority: Some(1),
            assignee: Some("dev".into()),
            tenant: None,
            blocked_reason: None,
            depends_count: 0,
            has_active_run: false,
            board_label: None,
        })
        .collect();
    LoadedView {
        boards: vec![BoardSnapshot {
            id: "solo".into(),
            name: "Solo".into(),
            source_label: "mem".into(),
            source_kind: SourceKind::Json,
            is_current: true,
            immutable_fallback: false,
            cards,
        }],
        current_index: 0,
        all_boards_mode: false,
        warnings: Vec::new(),
    }
}

#[test]
fn parse_view_options_accepts_valid_flags_inline_values_and_boundaries() {
    let opts = parse_view_options(&[
        "ops",
        "--once",
        "--list",
        "--all-boards",
        "--all-columns",
        "--archived",
        "--db=board.db",
        "--interval=60.0",
        "--width=24",
    ])
    .unwrap();
    assert_eq!(opts.board.as_deref(), Some("ops"));
    assert!(opts.once && opts.list && opts.all_boards && opts.archived);
    assert_eq!(opts.filter, ViewColumnFilter::All);
    assert_eq!(opts.interval_ms, 60_000);
    assert_eq!(opts.width, Some(24));

    assert_eq!(
        parse_view_options(&["--width", "400"]).unwrap().width,
        Some(400)
    );
    assert_eq!(
        parse_view_options(&["--interval", "0.5"])
            .unwrap()
            .interval_ms,
        500
    );
    assert!(parse_view_options(&["--help"]).unwrap().help);
    assert!(parse_view_options(&["-h"]).unwrap().help);

    let custom =
        parse_view_options(&["--columns=to-do,in-progress,stalled,completed,done"]).unwrap();
    assert_eq!(
        custom.filter,
        ViewColumnFilter::Custom(vec![
            "todo".into(),
            "doing".into(),
            "blocked".into(),
            "done".into(),
        ])
    );
    assert_eq!(
        parse_view_options(&["--non-empty"]).unwrap().filter,
        ViewColumnFilter::NonEmpty
    );
    assert_eq!(normalize_column_name("backlog"), "todo");
    assert_eq!(normalize_column_name("inprogress"), "doing");
}

#[test]
fn parse_view_options_rejects_invalid_flags_and_ranges() {
    for bad in [
        &["--unknown"][..],
        &["a", "b"][..],
        &["--columns"][..],
        &["--columns", " , "][..],
        &["--db"][..],
        &["--db", "   "][..],
        &["--interval", "0.49"][..],
        &["--interval", "60.1"][..],
        &["--interval", "nan"][..],
        &["--interval", "abc"][..],
        &["--width", "23"][..],
        &["--width", "401"][..],
        &["--width", "wide"][..],
    ] {
        assert!(parse_view_options(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn missing_store_and_help_are_strictly_read_only_and_create_nothing() {
    let home = tempfile::tempdir().unwrap();
    let help = render_kanban_view_once_in(home.path(), &["--help"]).unwrap();
    assert!(help.contains("Usage: reformed kanban view") && help.contains("--width"));
    let out = render_kanban_view_once_in(home.path(), &["--once"]).unwrap();
    assert!(out.contains("No Kanban boards found"));
    assert_eq!(
        render_kanban_view_once_in(home.path(), &["--list"]).unwrap(),
        "No Kanban boards found."
    );
    assert!(std::fs::read_dir(home.path()).unwrap().next().is_none());
}

#[test]
fn corrupt_and_oversized_json_fail_without_writing_backups_or_locks() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("alpha").join("kanban");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("boards.json");
    std::fs::write(&path, "{bad json").unwrap();

    assert!(render_kanban_view_once_in(home.path(), &["--once"]).is_err());
    let entries: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["boards.json"]);

    let exact_bytes = std::fs::metadata(&path).unwrap().len();
    assert!(read_json_store_readonly_bounded(&path, exact_bytes).is_err());
    let err = read_json_store_readonly_bounded(&path, exact_bytes - 1).unwrap_err();
    assert!(err.to_string().contains("read limit"));

    let missing_json = home.path().join("missing.json");
    assert!(
        render_kanban_view_once_in(home.path(), &["--db", missing_json.to_str().unwrap()]).is_err()
    );
    let missing_db = home.path().join("missing.db");
    assert!(
        render_kanban_view_once_in(home.path(), &["--db", missing_db.to_str().unwrap()]).is_err()
    );
    assert!(
        render_kanban_view_once_in(home.path(), &["--db", home.path().to_str().unwrap()]).is_err()
    );
    assert!(!missing_db.exists());
}

#[test]
fn json_boards_render_snapshots_lists_sanitization_and_explicit_db() {
    let home = tempfile::tempdir().unwrap();
    let json_path = write_json_store(home.path());

    let listed = render_kanban_view_once_in(home.path(), &["--list"]).unwrap();
    assert!(listed.contains("* Ops (ops) [json] active=1 archived=0"));
    assert!(listed.contains("  Main (main) [json] active=2 archived=1"));

    let main_snap = render_kanban_view_once_in(
        home.path(),
        &["main", "--once", "--archived", "--width", "180"],
    )
    .unwrap();
    assert!(main_snap.contains("Main (main)") && main_snap.contains("Fix parser"));
    assert!(main_snap.contains("[RUN]") && main_snap.contains("blocked: waiting review"));
    assert!(main_snap.contains("ARCHIVED (1)") && !main_snap.contains("[31m"));
    assert!(!main_snap.contains('\x1b') && !main_snap.contains('\u{202e}'));

    let merged = render_kanban_view_once_in(home.path(), &["--all-boards", "--once"]).unwrap();
    assert!(
        merged.contains("All boards (2)") && merged.contains("[ops]") && merged.contains("[main]")
    );

    let explicit = render_kanban_view_once_in(
        home.path(),
        &["--db", json_path.to_str().unwrap(), "--non-empty", "--once"],
    )
    .unwrap();
    assert!(explicit.contains("Ops (ops)"));
    assert!(render_kanban_view_once_in(home.path(), &["nope", "--once"]).is_err());
}
