//! Additional adversarial, mutant-killing and edge-case tests for `kanban::view`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use ratatui::Terminal;
use rusqlite::Connection;

use super::live::{apply_key_event, LiveState};
use super::render::{draw_board, render_board_list, render_snapshot_text, visible_columns};
use super::source::{compute_source_fingerprint, load_view, sanitize_text};
use super::{
    apply_env_board_default, build_board_list, parse_view_options, render_kanban_view_once_in,
    BoardSnapshot, LoadedView, SourceKind, ViewCard, ViewColumnFilter, ViewOptions,
};
use crate::kanban::{KanbanBoard, KanbanStore, KanbanTask};

fn make_card(id: &str, title: &str, col: &str, prio: Option<u8>) -> ViewCard {
    ViewCard {
        id: id.into(),
        title: title.into(),
        column: col.into(),
        priority: prio,
        assignee: None,
        tenant: None,
        blocked_reason: None,
        depends_count: 0,
        has_active_run: false,
        board_label: None,
    }
}

#[test]
fn bool_flags_reject_inline_values_and_cli_filters_strip_escapes() {
    for bad in [
        &["--once=false"][..],
        &["--archived=false"][..],
        &["--list=true"][..],
        &["--all-boards=0"][..],
        &["--all-columns=1"][..],
        &["--non-empty=no"][..],
        &["--help=yes"][..],
        &["--assignee", "--once"][..],
        &["--tenant", "--list"][..],
        &["--columns", "--archived"][..],
        &["--tenant", "\x1b[31m\u{202e}"][..],
        &["--assignee", "\x1b[31m@"][..],
    ] {
        assert!(parse_view_options(bad).is_err(), "{bad:?}");
    }
    assert_eq!(
        parse_view_options(&["--assignee=--once"])
            .unwrap()
            .assignee
            .as_deref(),
        Some("--once")
    );
    let opts = parse_view_options(&[
        "--columns",
        "in-progress,\x1b[31mqa\x1b[0m",
        "--assignee",
        "@\x1b[31mdev\x1b[0m",
        "--tenant",
        "acme\u{202e}",
    ])
    .unwrap();
    assert_eq!(
        opts.filter,
        ViewColumnFilter::Custom(vec!["doing".into(), "qa".into()])
    );
    assert_eq!(opts.assignee.as_deref(), Some("dev"));
    assert_eq!(opts.tenant.as_deref(), Some("acme"));
    assert_eq!(sanitize_text("x\x1b]0;osc\u{009c}y"), "xy");
}

fn buf_text(buf: &ratatui::buffer::Buffer) -> String {
    (0..buf.area.height)
        .map(|y| {
            (0..buf.area.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn render_shows_tall_first_card_overflow_badge_red_border_and_sort_order() {
    let mut blocked = make_card("K-0001", "Blocked task", "blocked", Some(2));
    blocked.blocked_reason = Some("awaiting external approval".into());
    let loaded = LoadedView {
        boards: vec![BoardSnapshot {
            id: "s".into(),
            name: "Solo".into(),
            source_label: "s".into(),
            source_kind: SourceKind::Json,
            is_current: true,
            immutable_fallback: false,
            cards: vec![
                make_card("K-0003", "Unranked card", "todo", None),
                make_card(
                    "K-0002",
                    "AlphaBetaGamma DeltaEpsilonZeta EtaThetaIota",
                    "todo",
                    Some(1),
                ),
                make_card("K-0001", "First \u{0301} priority tie", "todo", Some(1)),
                make_card("K-0004", "Fourth card", "todo", Some(3)),
                blocked,
            ],
        }],
        current_index: 0,
        all_boards_mode: false,
        warnings: Vec::new(),
    };

    let mut state = LiveState::new(ViewOptions::default(), loaded, true);
    let cols = visible_columns(&state);
    let todo_ids: Vec<&str> = cols[1].cards.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(todo_ids, vec!["K-0001", "K-0002", "K-0004", "K-0003"]);

    let mut term = Terminal::new(TestBackend::new(110, 8)).unwrap();
    term.draw(|f| draw_board(f, &mut state)).unwrap();
    let buf = term.backend().buffer();
    let text = buf_text(buf);
    assert!(text.contains("K-0001") && text.contains("more"));
    assert!((0..buf.area.height)
        .any(|y| (0..buf.area.width).any(|x| buf[(x, y)].fg == Color::Rgb(0xe7, 0x16, 0x2f))));
    let mut short = Terminal::new(TestBackend::new(110, 6)).unwrap();
    short.draw(|f| draw_board(f, &mut state)).unwrap();
    assert!(buf_text(short.backend().buffer()).contains("Blocked"));
    assert_eq!(
        super::source::sqlite_readonly_uri_from_str(r"\\?\café\kanban.db", false, true),
        "file:café/kanban.db?mode=ro"
    );
}

fn make_json_board(id: &str, name: &str, is_current: bool, cards: Vec<ViewCard>) -> BoardSnapshot {
    BoardSnapshot {
        id: id.into(),
        name: name.into(),
        source_label: id.into(),
        source_kind: SourceKind::Json,
        is_current,
        immutable_fallback: false,
        cards,
    }
}

#[test]
fn snapshot_paginates_all_pages_and_covers_homogeneous_json_columns_and_list() {
    let b1_cards = vec![
        make_card("K-1", "One", "todo", Some(1)),
        make_card("K-2", "Two", "doing", Some(2)),
        make_card("K-3", "Three", "done", Some(3)),
    ];
    let loaded = LoadedView {
        boards: vec![
            make_json_board("b1", "Board One", true, b1_cards),
            make_json_board(
                "b2",
                "Board Two",
                false,
                vec![make_card("K-4", "Four", "archived", Some(1))],
            ),
        ],
        current_index: 0,
        all_boards_mode: true,
        warnings: Vec::new(),
    };

    assert!(render_board_list(&build_board_list(&loaded), &[]).contains("(todo=1 doing=1 done=1)"));
    let mut all_state = LiveState::new(
        ViewOptions {
            filter: ViewColumnFilter::All,
            all_boards: true,
            ..ViewOptions::default()
        },
        loaded,
        false,
    );
    let cols: Vec<String> = visible_columns(&all_state)
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(
        cols,
        ["triage", "todo", "doing", "blocked", "done", "archived"]
    );
    assert_eq!(all_state.options.filter.label(), "all");
    let paged = render_snapshot_text(&mut all_state, 44).unwrap();
    assert!(
        paged.contains("cols 1-2/6")
            && paged.contains("cols 3-4/6")
            && paged.contains("cols 5-6/6")
    );
}

#[test]
fn duplicate_board_ids_across_json_and_sqlite_stay_pinned_on_reload() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join("alpha").join("kanban");
    std::fs::create_dir_all(&dir).unwrap();
    let store = KanbanStore {
        schema_version: 1,
        current_board_id: "ops".into(),
        boards: vec![KanbanBoard {
            id: "ops".into(),
            name: "Ops JSON".into(),
            project_path: None,
            created_at: "2026-12-26T00:00:00Z".into(),
            updated_at: "2026-12-26T00:00:00Z".into(),
            next_task_seq: 1,
            tasks: Vec::<KanbanTask>::new(),
            archived: Vec::new(),
        }],
    };
    std::fs::write(dir.join("boards.json"), serde_json::to_vec(&store).unwrap()).unwrap();

    let sq_dir = home.path().join("kanban/boards/ops");
    std::fs::create_dir_all(&sq_dir).unwrap();
    let conn = Connection::open(sq_dir.join("kanban.db")).unwrap();
    conn.execute_batch(
        "CREATE TABLE tasks (id TEXT, title TEXT, status TEXT, priority TEXT, current_run_id TEXT);
         INSERT INTO tasks VALUES ('s1', 'SQLite ops card', 'in-progress', 'high', '   ');",
    )
    .unwrap();
    drop(conn);

    // Select by case-insensitive display name and via env default.
    let mut env_opts = parse_view_options(&["--once"]).unwrap();
    apply_env_board_default(&mut env_opts, Some("OPS JSON"));
    let loaded = load_view(home.path(), &env_opts).unwrap();
    assert_eq!(loaded.boards.len(), 2);
    assert_eq!(
        loaded.boards[loaded.current_index].source_kind,
        SourceKind::Json
    );

    // Cycling with Tab moves to the SQLite `ops` board and keeps it pinned across reload.
    let mut state = LiveState::new(ViewOptions::default(), loaded, true);
    apply_key_event(&mut state, KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(state.options.board_source, Some(SourceKind::Sqlite));
    let reloaded = load_view(home.path(), &state.options).unwrap();
    let active = &reloaded.boards[reloaded.current_index];
    assert_eq!(active.source_kind, SourceKind::Sqlite);
    assert_eq!(active.cards[0].column, "doing");
    assert_eq!(active.cards[0].priority, None);
    assert!(!active.cards[0].has_active_run);
}

#[test]
fn fingerprint_detects_new_db_in_existing_board_dir_and_sqlite_sidecars() {
    let home = tempfile::tempdir().unwrap();
    let late_dir = home.path().join("kanban/boards/late");
    std::fs::create_dir_all(&late_dir).unwrap();
    let opts = ViewOptions::default();

    let fp_before = compute_source_fingerprint(home.path(), &opts);
    let late_db = late_dir.join("kanban.db");
    Connection::open(&late_db)
        .unwrap()
        .execute_batch("CREATE TABLE tasks (id TEXT, title TEXT, status TEXT);")
        .unwrap();
    let fp_after_late = compute_source_fingerprint(home.path(), &opts);
    assert_ne!(fp_before, fp_after_late);

    // Changes to root kanban.db, its -wal sidecar and kanban/current also invalidate fingerprint.
    std::fs::write(home.path().join("kanban.db-wal"), b"w1").unwrap();
    let fp_wal = compute_source_fingerprint(home.path(), &opts);
    assert_ne!(fp_after_late, fp_wal);
    std::fs::write(home.path().join("kanban/current"), "late").unwrap();
    assert_ne!(fp_wal, compute_source_fingerprint(home.path(), &opts));

    // Missing any individual required column (id, title, status) is rejected.
    for ddl in [
        "CREATE TABLE tasks (title TEXT, status TEXT);",
        "CREATE TABLE tasks (id TEXT, status TEXT);",
        "CREATE TABLE tasks (id TEXT, title TEXT);",
    ] {
        let bad = home.path().join("bad_col.db");
        let _ = std::fs::remove_file(&bad);
        Connection::open(&bad).unwrap().execute_batch(ddl).unwrap();
        assert!(render_kanban_view_once_in(
            home.path(),
            &["--db", bad.to_str().unwrap(), "--once"]
        )
        .is_err());
    }
}

fn done_task_fixture(id: &str, title: &str) -> KanbanTask {
    KanbanTask {
        id: id.into(),
        title: title.into(),
        lane: crate::kanban::KanbanLane::Done,
        priority: 2,
        assignee: Some("@dev".into()),
        tenant: None,
        description: None,
        depends_on: Vec::new(),
        blocked_reason: None,
        background_job_id: Some("job-finished".into()),
        run_summary: None,
        created_at: "2026-12-26T00:00:00Z".into(),
        updated_at: "2026-12-26T00:00:00Z".into(),
        started_at: None,
        completed_at: None,
        attachments: Vec::new(),
        goal_mode: false,
        goal_max_turns: None,
    }
}

#[test]
fn resilient_discovery_assignee_prefix_wide_glyphs_and_done_run_badge() {
    use unicode_width::UnicodeWidthStr;
    let home = tempfile::tempdir().unwrap();
    let json_dir = home.path().join("alpha/kanban");
    std::fs::create_dir_all(&json_dir).unwrap();
    let store = KanbanStore {
        schema_version: 1,
        current_board_id: "ok".into(),
        boards: vec![KanbanBoard {
            id: "ok".into(),
            name: "Healthy".into(),
            project_path: None,
            created_at: "2026-12-26T00:00:00Z".into(),
            updated_at: "2026-12-26T00:00:00Z".into(),
            next_task_seq: 10,
            tasks: vec![done_task_fixture("K-9", "日本語テスト")],
            archived: vec![done_task_fixture("K-8", "Archived done")],
        }],
    };
    std::fs::write(
        json_dir.join("boards.json"),
        serde_json::to_vec(&store).unwrap(),
    )
    .unwrap();
    let broken_dir = home.path().join("kanban/boards/broken");
    std::fs::create_dir_all(&broken_dir).unwrap();
    std::fs::write(broken_dir.join("kanban.db"), b"corrupt").unwrap();

    let snap = render_kanban_view_once_in(
        home.path(),
        &[
            "ok",
            "--once",
            "--assignee",
            "@dev",
            "--archived",
            "--width",
            "120",
        ],
    )
    .unwrap();
    assert!(snap.contains("日本語テスト") && !snap.contains("[RUN]") && snap.contains("warn:"));
    assert!(snap.lines().all(|ln| ln.width() <= 120));
    let listed = render_kanban_view_once_in(home.path(), &["--list"]).unwrap();
    assert!(listed.contains("Healthy (ok)") && listed.contains("Warning:"));
    let err = render_kanban_view_once_in(home.path(), &["broken", "--once"])
        .unwrap_err()
        .to_string();
    assert!(err.contains("skipped sources:"));
}

#[test]
fn corrupt_json_still_shows_healthy_sqlite_and_all_boards_immutable_badge() {
    let home = tempfile::tempdir().unwrap();
    let json_dir = home.path().join("alpha/kanban");
    std::fs::create_dir_all(&json_dir).unwrap();
    std::fs::write(json_dir.join("boards.json"), "{bad").unwrap();
    Connection::open(home.path().join("kanban.db"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE tasks (id TEXT, title TEXT, status TEXT);
             INSERT INTO tasks VALUES ('t1', 'Healthy SQLite', 'todo');",
        )
        .unwrap();
    let snap = render_kanban_view_once_in(home.path(), &["--once"]).unwrap();
    assert!(snap.contains("Healthy SQLite") && snap.contains("warn:"));

    let mut b = make_json_board(
        "b1",
        "Imm",
        true,
        vec![make_card("K-1", "Hi", "todo", Some(1))],
    );
    b.immutable_fallback = true;
    let loaded = LoadedView {
        boards: vec![b],
        current_index: 0,
        all_boards_mode: true,
        warnings: Vec::new(),
    };
    let mut state = LiveState::new(
        ViewOptions {
            all_boards: true,
            ..ViewOptions::default()
        },
        loaded,
        false,
    );
    assert!(render_snapshot_text(&mut state, 100)
        .unwrap()
        .contains("[immutable]"));
}

#[cfg(unix)]
#[test]
fn unreadable_boards_dir_and_current_file_emit_warnings_without_hiding_default_db() {
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    Connection::open(home.path().join("kanban.db"))
        .unwrap()
        .execute_batch("CREATE TABLE tasks (id TEXT, title TEXT, status TEXT);")
        .unwrap();
    let boards_dir = home.path().join("kanban/boards");
    let current = home.path().join("kanban/current");
    std::fs::create_dir_all(&boards_dir).unwrap();
    std::fs::write(&current, "ops").unwrap();
    std::fs::set_permissions(&boards_dir, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::set_permissions(&current, std::fs::Permissions::from_mode(0o000)).unwrap();

    let loaded = load_view(home.path(), &ViewOptions::default()).unwrap();
    assert_eq!(loaded.boards.len(), 1);
    assert!(loaded.warnings.len() >= 2);

    std::fs::set_permissions(&boards_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&current, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::remove_file(&current).unwrap();
    std::fs::create_dir_all(&current).unwrap();
    let dir_loaded = load_view(home.path(), &ViewOptions::default()).unwrap();
    assert!(!dir_loaded.warnings.is_empty());
}
