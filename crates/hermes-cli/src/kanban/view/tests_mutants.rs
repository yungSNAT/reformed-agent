//! Mutation-hardening unit tests for the Kanban terminal viewer.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use ratatui::Terminal;
use rusqlite::{Connection, ErrorCode};
use tempfile::tempdir;

use super::live::{apply_key_event, KeyAction, LiveState};
use super::render::{
    build_column_lines, column_palette, draw_board, format_card_meta, format_header_text,
};
use super::snapshot::{
    append_extra_columns, estimate_snapshot_height, render_snapshot_text, wrapped_line_count,
    VisibleColumn,
};
use super::source::{load_view, read_json_store_readonly_bounded, MAX_JSON_STORE_BYTES};
use super::sqlite::{
    board_slug_from_db_path, is_retryable_sqlite_err, read_sqlite_board_readonly,
    sqlite_readonly_uri_from_str,
};
use super::{
    parse_view_options, BoardSnapshot, LoadedView, SourceKind, ViewCard, ViewColumnFilter,
    ViewOptions,
};
use crate::kanban::kanban_store_path_in;

fn card(id: &str, title: &str, col: &str) -> ViewCard {
    ViewCard {
        id: id.to_string(),
        title: title.to_string(),
        column: col.to_string(),
        priority: None,
        assignee: None,
        tenant: None,
        depends_count: 0,
        blocked_reason: None,
        has_active_run: false,
        board_label: None,
    }
}

fn loaded_with_boards(count: usize, current_index: usize, warnings: Vec<String>) -> LoadedView {
    let boards = (0..count)
        .map(|i| BoardSnapshot {
            id: format!("b{i}"),
            name: format!("Board {i}"),
            source_label: format!("src/{i}"),
            source_kind: SourceKind::Json,
            is_current: i == current_index,
            immutable_fallback: false,
            cards: vec![card(&format!("K-{i}"), "Task", "todo")],
        })
        .collect();
    LoadedView {
        boards,
        current_index,
        all_boards_mode: false,
        warnings,
    }
}

#[test]
fn wrapped_line_count_and_snapshot_height_cover_all_arithmetic_boundaries() {
    assert_eq!(wrapped_line_count("", 10), 1);
    assert_eq!(wrapped_line_count("abcd", 4), 1);
    assert_eq!(wrapped_line_count("abcde", 4), 2);
    assert_eq!(wrapped_line_count("abcdefghi", 4), 3);
    assert_eq!(wrapped_line_count("aa bb", 5), 1);
    assert_eq!(wrapped_line_count("aa bb", 4), 2);
    assert_eq!(wrapped_line_count("aa bbbbbbbbb", 4), 4);
    assert_eq!(wrapped_line_count("aa bbbbb c", 4), 3);
    assert_eq!(wrapped_line_count("aa bbbbb cc", 4), 3);
    assert_eq!(wrapped_line_count("aa bbbbb ccc", 4), 4);
    assert_eq!(wrapped_line_count("aa bbbbbbbb c", 4), 4);
    assert_eq!(wrapped_line_count("aa bbbbbbbb cc", 4), 4);
    assert_eq!(wrapped_line_count("aa bbbbbbbb ccc", 4), 4);
    assert_eq!(wrapped_line_count("aa bbbbbbbb cccc d", 4), 5);
    assert_eq!(wrapped_line_count("abcd e", 4), 2);
    assert_eq!(wrapped_line_count("ab c", 4), 1);
    assert_eq!(wrapped_line_count("abc d", 4), 2);
    assert_eq!(wrapped_line_count("a b c", 4), 2);
    assert_eq!(wrapped_line_count("aa bbbb c", 4), 3);
    assert_eq!(wrapped_line_count("aa bb c", 4), 2);
    assert_eq!(wrapped_line_count("aa bbb c", 4), 3);
}

#[test]
fn estimate_snapshot_height_accounts_for_visible_slots_and_padding() {
    let cols = vec![
        VisibleColumn {
            name: "todo".to_string(),
            cards: vec![
                card("K-1", "alpha beta gamma delta", "todo"),
                card("K-2", "epsilon zeta eta theta", "todo"),
            ],
        },
        VisibleColumn {
            name: "done".to_string(),
            cards: vec![card("K-3", "short", "done")],
        },
    ];
    let three_cols = vec![
        VisibleColumn {
            name: "todo".to_string(),
            cards: vec![card("K-1", "alpha beta gamma", "todo")],
        },
        VisibleColumn {
            name: "doing".to_string(),
            cards: vec![card("K-2", "short", "doing")],
        },
        VisibleColumn {
            name: "done".to_string(),
            cards: vec![card("K-3", "short", "done")],
        },
    ];
    assert_eq!(estimate_snapshot_height(&cols, 80), 8);
    assert_eq!(estimate_snapshot_height(&cols, 40), 10);
    assert_eq!(estimate_snapshot_height(&three_cols, 40), 6);
}

#[test]
fn live_key_reducer_guards_repeats_modifiers_bounds_and_reload() {
    let mut state = LiveState::new(
        ViewOptions::default(),
        loaded_with_boards(3, 0, vec![]),
        true,
    );
    state.max_row_offset = 3;
    state.max_col_offset = 2;

    let ctrl_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    let plain_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE);
    assert_eq!(apply_key_event(&mut state, ctrl_x), KeyAction::Continue);
    assert_eq!(apply_key_event(&mut state, plain_c), KeyAction::Continue);

    for (code, expected) in [
        (KeyCode::Char('j'), 1usize),
        (KeyCode::Char('j'), 2),
        (KeyCode::Char('j'), 3),
        (KeyCode::Char('j'), 3),
        (KeyCode::Char('k'), 2),
        (KeyCode::Up, 1),
        (KeyCode::Down, 2),
        (KeyCode::Down, 3),
    ] {
        apply_key_event(&mut state, KeyEvent::new(code, KeyModifiers::NONE));
        assert_eq!(state.row_offset, expected);
    }

    let repeat = |code| KeyEvent {
        code,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Repeat,
        state: crossterm::event::KeyEventState::NONE,
    };
    assert_eq!(
        apply_key_event(&mut state, repeat(KeyCode::Char('r'))),
        KeyAction::Continue
    );
    apply_key_event(&mut state, repeat(KeyCode::Char('g')));
    assert_eq!(state.row_offset, 3);
    apply_key_event(&mut state, repeat(KeyCode::Tab));
    assert_eq!(state.loaded.current_index, 0);
    apply_key_event(&mut state, repeat(KeyCode::BackTab));
    assert_eq!(state.loaded.current_index, 0);
    apply_key_event(&mut state, repeat(KeyCode::Char('a')));
    assert!(!state.options.archived);
    apply_key_event(&mut state, repeat(KeyCode::Char('e')));
    assert_eq!(state.options.filter, ViewColumnFilter::Core);
}

#[test]
fn live_state_apply_reload_updates_and_clears_error() {
    let mut state = LiveState::new(
        ViewOptions::default(),
        loaded_with_boards(3, 0, vec![]),
        true,
    );
    state.apply_reload(Err(hermes_core::AgentError::Io("boom".to_string())));
    assert_eq!(state.last_error.as_deref(), Some("I/O error: boom"));
    state.apply_reload(Ok(Some(loaded_with_boards(2, 1, vec![]))));
    assert_eq!(state.loaded.current_index, 1);
    assert!(state.last_error.is_none());
}

#[test]
fn render_header_footer_palette_and_column_overflow_match_exact_contract() {
    let cols = vec![
        VisibleColumn {
            name: "todo".to_string(),
            cards: vec![card("K-1", "A", "todo")],
        },
        VisibleColumn {
            name: "done".to_string(),
            cards: vec![],
        },
    ];
    let mut clean = LiveState::new(
        ViewOptions::default(),
        loaded_with_boards(1, 0, vec![]),
        true,
    );
    assert!(!format_header_text(120, &clean, &cols, 0, 2).contains("cols "));

    let mut term = Terminal::new(TestBackend::new(80, 10)).unwrap();
    term.draw(|f| draw_board(f, &mut clean)).unwrap();
    assert_eq!(
        term.backend().buffer()[(0, 0)].bg,
        Color::Rgb(0x66, 0x02, 0x3C)
    );
    let footer_row: String = (0..80)
        .map(|x| term.backend().buffer()[(x, 9)].symbol())
        .collect();
    assert!(footer_row.contains("q quit"));

    let mut warn_state = LiveState::new(
        ViewOptions::default(),
        loaded_with_boards(1, 0, vec!["skipped".to_string()]),
        false,
    );
    term.draw(|f| draw_board(f, &mut warn_state)).unwrap();
    assert_eq!(
        term.backend().buffer()[(0, 0)].bg,
        Color::Rgb(0x99, 0x00, 0x24)
    );
    let snap_footer: String = (0..80)
        .map(|x| term.backend().buffer()[(x, 9)].symbol())
        .collect();
    assert!(snap_footer.contains("Snapshot (read-only)"));

    warn_state.loaded.warnings.clear();
    warn_state.last_error = Some("err".to_string());
    term.draw(|f| draw_board(f, &mut warn_state)).unwrap();
    assert_eq!(
        term.backend().buffer()[(0, 0)].bg,
        Color::Rgb(0x99, 0x00, 0x24)
    );
}

#[test]
fn column_palette_and_card_meta_cover_every_status_arm() {
    assert_eq!(column_palette("doing").0, Color::Rgb(0x00, 0x5E, 0xB8));
    assert_eq!(column_palette("blocked").0, Color::Rgb(0xE7, 0x16, 0x2F));
    assert_eq!(column_palette("review").0, Color::Rgb(0x99, 0x00, 0x24));
    assert_eq!(column_palette("done").0, Color::Rgb(0x0F, 0x4B, 0x32));
    assert_eq!(column_palette("archived").0, Color::Rgb(0x5B, 0x5B, 0x63));
    assert_eq!(format_card_meta(&card("K-1", "A", "todo")), "");
}

#[test]
fn build_column_lines_and_append_extra_columns_check_exact_boundaries() {
    let cards: Vec<ViewCard> = (1..=5)
        .map(|i| card(&format!("K-{i}"), &format!("Card {i}"), "todo"))
        .collect();
    let text5: Vec<String> = build_column_lines(&cards, 1, 5, 30)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(text5.first().map(String::as_str), Some("^ 1 above"));
    assert_eq!(text5.last().map(String::as_str), Some("v 3 more"));
    assert_eq!(
        build_column_lines(&cards[..4], 1, 6, 30)
            .last()
            .map(ToString::to_string)
            .as_deref(),
        Some("v 1 more")
    );
    assert_eq!(
        build_column_lines(&cards, 0, 5, 30)
            .last()
            .map(ToString::to_string)
            .as_deref(),
        Some("v 3 more")
    );
    let clamped: Vec<String> = build_column_lines(&cards[..3], 10, 6, 30)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(clamped.first().map(String::as_str), Some("^ 2 above"));
    assert!(clamped.iter().any(|l| l.contains("K-3")));
    assert!(!build_column_lines(&cards[..3], 1, 0, 30)
        .iter()
        .any(|l| l.to_string().contains("above")));
    assert_eq!(
        build_column_lines(&cards[..3], 0, 4, 30)
            .last()
            .map(ToString::to_string)
            .as_deref(),
        Some("v 2 more")
    );
    assert!(!build_column_lines(&cards[..2], 0, 4, 30)
        .iter()
        .any(|l| l.to_string().contains("more")));
}

#[test]
fn append_extra_columns_excludes_archived_unless_requested() {
    let mixed = vec![card("K-1", "Arch", "archived"), card("K-2", "Custom", "qa")];
    assert_eq!(
        append_extra_columns(&["todo"], &mixed, false),
        vec!["todo", "qa"]
    );
    assert_eq!(
        append_extra_columns(&["todo"], &mixed, true),
        vec!["todo", "archived", "qa"]
    );
}

#[test]
fn snapshot_pagination_sizes_first_page_for_all_tall_cards() {
    let mut cards: Vec<ViewCard> = (1..=5)
        .map(|i| card(&format!("T-{i}"), &format!("Tall {i}"), "todo"))
        .collect();
    cards.push(card("X-1", "Extra col", "qa"));
    let loaded = LoadedView {
        boards: vec![BoardSnapshot {
            id: "b".to_string(),
            name: "Board".to_string(),
            source_label: "src".to_string(),
            source_kind: SourceKind::Json,
            is_current: true,
            immutable_fallback: false,
            cards,
        }],
        current_index: 0,
        all_boards_mode: false,
        warnings: vec![],
    };
    let mut state = LiveState::new(ViewOptions::default(), loaded, false);
    let snap = render_snapshot_text(&mut state, 40).unwrap();
    for i in 1..=5 {
        assert!(snap.contains(&format!("T-{i}")), "missing T-{i}: {snap}");
    }
    assert!(snap.contains("X-1"), "missing paginated X-1: {snap}");
    assert!(!snap.contains("more"), "first page truncated: {snap}");
}

#[test]
fn source_bounds_and_positional_equals_preserve_exact_limits() {
    assert_eq!(MAX_JSON_STORE_BYTES, 16_777_216);
    let opts = parse_view_options(&["board=v2"]).unwrap();
    assert_eq!(opts.board.as_deref(), Some("board=v2"));

    let dir = tempdir().unwrap();
    let payload = serde_json::json!({
        "schema_version": 1,
        "current_board_id": "b2",
        "boards": [
            {"id": "b0", "name": "Zero", "created_at": "2026-12-26T00:00:00Z", "updated_at": "2026-12-26T00:00:00Z", "next_task_seq": 1, "tasks": [], "archived": []},
            {"id": "b1", "name": "One", "created_at": "2026-12-26T00:00:00Z", "updated_at": "2026-12-26T00:00:00Z", "next_task_seq": 1, "tasks": [], "archived": []},
            {"id": "b2", "name": "Two", "created_at": "2026-12-26T00:00:00Z", "updated_at": "2026-12-26T00:00:00Z", "next_task_seq": 1, "tasks": [], "archived": []}
        ]
    });
    let path = kanban_store_path_in(dir.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let bytes = serde_json::to_vec(&payload).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    assert!(read_json_store_readonly_bounded(&path, bytes.len() as u64).is_ok());
    assert!(read_json_store_readonly_bounded(&path, (bytes.len() - 1) as u64).is_err());
    let loaded = load_view(dir.path(), &ViewOptions::default()).unwrap();
    assert_eq!(loaded.current_index, 2);
}

#[test]
fn sqlite_slug_and_uri_drive_path_guards() {
    assert_eq!(
        board_slug_from_db_path(Path::new("/tmp/alpha/kanban.db")),
        "alpha"
    );
    assert_eq!(board_slug_from_db_path(Path::new("kanban.db")), "board");
    assert_eq!(
        board_slug_from_db_path(Path::new("/tmp/\x1b[31m/kanban.db")),
        "board"
    );
    assert_eq!(
        sqlite_readonly_uri_from_str("relative/path.db", false, true),
        "file:relative/path.db?mode=ro"
    );
    assert_eq!(
        sqlite_readonly_uri_from_str("1:/bad.db", false, true),
        "file:1:/bad.db?mode=ro"
    );
    assert_eq!(
        sqlite_readonly_uri_from_str("C:relative.db", false, true),
        "file:C:relative.db?mode=ro"
    );
}

#[test]
fn sqlite_retryability_required_columns_and_integer_priority() {
    let dir = tempdir().unwrap();
    let retryable = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error {
            code: ErrorCode::CannotOpen,
            extended_code: 14,
        },
        None,
    );
    let corrupt = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error {
            code: ErrorCode::DatabaseCorrupt,
            extended_code: 11,
        },
        None,
    );
    assert!(is_retryable_sqlite_err(&retryable));
    assert!(!is_retryable_sqlite_err(&corrupt));

    for ddl in [
        "CREATE TABLE tasks (title TEXT, status TEXT);",
        "CREATE TABLE tasks (id TEXT, status TEXT);",
        "CREATE TABLE tasks (id TEXT, title TEXT);",
    ] {
        let bad = dir.path().join("bad.db");
        let _ = std::fs::remove_file(&bad);
        let conn = Connection::open(&bad).unwrap();
        conn.execute_batch(ddl).unwrap();
        drop(conn);
        assert!(read_sqlite_board_readonly(&bad, "bad", false).is_err());
    }

    let ok_db = dir.path().join("ok.db");
    let conn = Connection::open(&ok_db).unwrap();
    conn.execute_batch(
        "CREATE TABLE tasks (id TEXT, title TEXT, status TEXT, priority INTEGER);
         INSERT INTO tasks VALUES ('T-1', 'Int prio', 'todo', 2);",
    )
    .unwrap();
    drop(conn);
    let snap = read_sqlite_board_readonly(&ok_db, "ok", false).unwrap();
    assert_eq!(snap.cards[0].priority, Some(2));
}
