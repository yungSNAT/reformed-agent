// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! SQLite, live loop, fingerprint and Unix permission tests for `kanban::view`.

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
use hermes_core::AgentError;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use ratatui::Terminal;
use rusqlite::Connection;

use super::live::{apply_key_event, reload_if_changed, run_loop_with, KeyAction, LiveState};
use super::render::{draw_board, render_board_list, render_snapshot_text, visible_columns};
use super::source::{
    compute_source_fingerprint, load_view, sanitize_text, sqlite_readonly_uri,
    sqlite_readonly_uri_from_str,
};
#[cfg(unix)]
use super::tests::create_upstream_board;
use super::tests::{key, make_solo_loaded, write_full_sqlite_db, write_json_store};
use super::{
    apply_env_board_default, build_board_list, parse_view_options, render_kanban_view_once_in,
    ViewColumnFilter, ViewOptions,
};

#[test]
fn sqlite_boards_discover_default_fallback_and_all_columns() {
    let home = tempfile::tempdir().unwrap();
    write_full_sqlite_db(&home.path().join("kanban.db"));
    write_full_sqlite_db(&home.path().join("kanban/boards/viewport/kanban.db"));
    write_full_sqlite_db(&home.path().join("kanban/boards/_archived/old/kanban.db"));
    write_full_sqlite_db(&home.path().join("kanban/boards/.hidden/kanban.db"));

    // Without `kanban/current`, `default` is selected.
    let listed_default = render_kanban_view_once_in(home.path(), &["--list"]).unwrap();
    assert!(listed_default.contains("* default (default) [sqlite]"));
    assert!(!listed_default.contains("_archived") && !listed_default.contains(".hidden"));

    std::fs::write(home.path().join("kanban/current"), "viewport\n").unwrap();
    let listed = render_kanban_view_once_in(home.path(), &["--list"]).unwrap();
    assert!(listed.contains("* viewport (viewport) [sqlite]"));

    let all_cols = render_kanban_view_once_in(
        home.path(),
        &["--all-columns", "--archived", "--width", "200", "--once"],
    )
    .unwrap();
    assert!(all_cols.contains("REVIEW (1)") && all_cols.contains("ARCHIVED (1)"));
    assert!(all_cols.contains("QA (1)") && all_cols.contains("Blank status"));
    assert!(all_cols.contains("deps:1"));
    assert_eq!(all_cols.matches("ARCHIVED (1)").count(), 1);
}

#[test]
fn sqlite_handles_minimal_schema_and_invalid_tables() {
    let home = tempfile::tempdir().unwrap();
    let min_db = home.path().join("minimal.db");
    Connection::open(&min_db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE tasks (id TEXT, title TEXT, status TEXT);
             INSERT INTO tasks VALUES ('m1', 'Minimal', 'todo'), (NULL, 'NullId', NULL);",
        )
        .unwrap();
    let min_out =
        render_kanban_view_once_in(home.path(), &["--db", min_db.to_str().unwrap(), "--once"])
            .unwrap();
    assert!(min_out.contains("Minimal") && min_out.contains("NullId"));
    assert!(sqlite_readonly_uri(&min_db, false)
        .unwrap()
        .ends_with("?mode=ro"));

    let bad_db = home.path().join("bad.db");
    Connection::open(&bad_db)
        .unwrap()
        .execute_batch("CREATE TABLE other (x INT);")
        .unwrap();
    assert!(
        render_kanban_view_once_in(home.path(), &["--db", bad_db.to_str().unwrap(), "--once"])
            .is_err()
    );
}

#[test]
fn sqlite_readonly_uri_formats_unix_windows_and_unc_paths() {
    let unix_cases = [
        (
            "/tmp/a b%?#c/kanban.db",
            false,
            "file:/tmp/a%20b%25%3F%23c/kanban.db?mode=ro",
        ),
        (
            r"/tmp/a\b/kanban.db",
            false,
            r"file:/tmp/a\b/kanban.db?mode=ro",
        ),
        ("//tmp/kanban.db", false, "file:/tmp/kanban.db?mode=ro"),
    ];
    for (raw, imm, exp) in unix_cases {
        assert_eq!(sqlite_readonly_uri_from_str(raw, imm, false), exp, "{raw}");
    }
    let win_cases = [
        (
            r"C:\work\a b\kanban.db",
            true,
            "file:///C:/work/a%20b/kanban.db?mode=ro&immutable=1",
        ),
        (
            r"\\?\C:\work\kanban.db",
            false,
            "file:///C:/work/kanban.db?mode=ro",
        ),
        (
            r"\\server\share\kanban.db",
            false,
            "file:////server/share/kanban.db?mode=ro",
        ),
        (
            r"\\?\UNC\server\share\kanban.db",
            true,
            "file:////server/share/kanban.db?mode=ro&immutable=1",
        ),
        (
            "//?/UNC/server/share/kanban.db",
            false,
            "file:////server/share/kanban.db?mode=ro",
        ),
        (r"rel\kanban.db", false, "file:rel/kanban.db?mode=ro"),
    ];
    for (raw, imm, exp) in win_cases {
        assert_eq!(sqlite_readonly_uri_from_str(raw, imm, true), exp, "{raw}");
    }
}

#[cfg(unix)]
#[test]
fn sqlite_falls_back_to_immutable_on_unwritable_wal_directory() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("kanban.db");
    drop(create_upstream_board(
        &db,
        "PRAGMA journal_mode = WAL;
         INSERT INTO tasks (id, title, status, created_at)
         VALUES ('w1', 'WAL readonly', 'ready', 1);",
    ));
    let _ = std::fs::remove_file(dir.path().join("kanban.db-shm"));
    let _ = std::fs::remove_file(dir.path().join("kanban.db-wal"));
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o555)).unwrap();

    let res = render_kanban_view_once_in(dir.path(), &["--db", db.to_str().unwrap(), "--once"]);
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let snap = res.unwrap();
    assert!(snap.contains("WAL readonly") && snap.contains("[immutable]"));
}

#[test]
fn key_reducer_handles_scroll_pan_and_top_keys() {
    let mut state = LiveState::new(ViewOptions::default(), make_solo_loaded(5), true);
    state.max_row_offset = 4;
    state.max_col_offset = 2;
    for code in [
        KeyCode::Up,
        KeyCode::Left,
        KeyCode::Char('j'),
        KeyCode::Down,
        KeyCode::Char('g'),
        KeyCode::Char('l'),
        KeyCode::Right,
        KeyCode::Right,
        KeyCode::Char('h'),
        KeyCode::Char('a'),
    ] {
        apply_key_event(&mut state, key(code));
    }
    assert!(state.row_offset == 0 && state.col_offset == 1 && state.options.archived);
}

#[test]
fn key_reducer_handles_repeats_releases_and_quit_keys() {
    let mut state = LiveState::new(ViewOptions::default(), make_solo_loaded(5), true);
    let make_ev = |code, kind| KeyEvent {
        code,
        modifiers: KeyModifiers::NONE,
        kind,
        state: KeyEventState::NONE,
    };
    assert_eq!(
        apply_key_event(
            &mut state,
            make_ev(KeyCode::Char('q'), KeyEventKind::Release)
        ),
        KeyAction::Continue
    );
    assert_eq!(
        apply_key_event(
            &mut state,
            make_ev(KeyCode::Char('q'), KeyEventKind::Repeat)
        ),
        KeyAction::Continue
    );
    assert_eq!(
        apply_key_event(&mut state, key(KeyCode::Char('r'))),
        KeyAction::Refresh
    );
    assert_eq!(
        apply_key_event(&mut state, key(KeyCode::Char('x'))),
        KeyAction::Continue
    );
    assert_eq!(
        apply_key_event(
            &mut state,
            KeyEvent::new(KeyCode::Char('C'), KeyModifiers::CONTROL)
        ),
        KeyAction::Quit
    );
    assert_eq!(
        apply_key_event(&mut state, key(KeyCode::Esc)),
        KeyAction::Quit
    );
    assert_eq!(
        apply_key_event(&mut state, key(KeyCode::Char('q'))),
        KeyAction::Quit
    );
}

#[test]
fn key_reducer_cycles_mixed_json_and_sqlite_boards_and_filters() {
    let home = tempfile::tempdir().unwrap();
    write_json_store(home.path());
    write_full_sqlite_db(&home.path().join("kanban.db"));
    let opts = parse_view_options(&["--all-boards"]).unwrap();
    let loaded = load_view(home.path(), &opts).unwrap();
    assert_eq!(loaded.boards.len(), 3);
    assert_eq!(build_board_list(&loaded).len(), 3);

    // Mixed JSON+SQLite All Boards mode covers `active_source_kind() == None` in Core & All.
    let mut state = LiveState::new(opts, loaded, true);
    let core_cols = visible_columns(&state);
    assert!(
        core_cols.iter().any(|c| c.name == "doing")
            && core_cols.iter().any(|c| c.name == "running")
    );
    apply_key_event(&mut state, key(KeyCode::Char('e')));
    assert_eq!(state.options.filter, ViewColumnFilter::All);
    assert!(visible_columns(&state).iter().any(|c| c.name == "archived"));
    apply_key_event(&mut state, key(KeyCode::Char('e')));
    assert_eq!(state.options.filter, ViewColumnFilter::NonEmpty);
    apply_key_event(&mut state, key(KeyCode::Char('e')));
    assert_eq!(state.options.filter, ViewColumnFilter::Core);
    state.options.filter = ViewColumnFilter::Custom(vec!["todo".into()]);
    apply_key_event(&mut state, key(KeyCode::Char('e')));
    assert_eq!(state.options.filter, ViewColumnFilter::All);

    apply_key_event(&mut state, key(KeyCode::Tab));
    assert!(!state.loaded.all_boards_mode && state.loaded.current_index == 0);
    apply_key_event(&mut state, key(KeyCode::Char('[')));
    assert!(state.loaded.all_boards_mode);
    apply_key_event(&mut state, key(KeyCode::Char(']')));
    assert!(!state.loaded.all_boards_mode);
}

#[test]
fn render_handles_overflow_palette_and_empty_filter_states() {
    let home = tempfile::tempdir().unwrap();
    write_json_store(home.path());
    let opts = parse_view_options(&["main"]).unwrap();
    let mut blocked_state =
        LiveState::new(opts.clone(), load_view(home.path(), &opts).unwrap(), false);
    let mut term = Terminal::new(TestBackend::new(120, 12)).unwrap();
    term.draw(|frame| draw_board(frame, &mut blocked_state))
        .unwrap();
    let buf = term.backend().buffer();
    let has_crimson_blocked = (0..buf.area.height)
        .any(|y| (0..buf.area.width).any(|x| buf[(x, y)].bg == Color::Rgb(0x99, 0x00, 0x24)));
    assert!(
        has_crimson_blocked,
        "blocked metadata uses Crimson emphasis, not Red text"
    );

    let mut state = LiveState::new(ViewOptions::default(), make_solo_loaded(8), true);
    state.cycle_board(true);
    state.row_offset = 1;
    let narrow = render_snapshot_text(&mut state, 46).unwrap();
    assert!(narrow.contains("cols 1-2/5") && narrow.contains("^ 1 above"));

    let mut empty_state = LiveState::new(
        ViewOptions {
            filter: ViewColumnFilter::NonEmpty,
            ..ViewOptions::default()
        },
        make_solo_loaded(0),
        false,
    );
    assert!(visible_columns(&empty_state).is_empty());
    assert!(render_snapshot_text(&mut empty_state, 80)
        .unwrap()
        .contains("No columns match"));
    assert!(render_board_list(&build_board_list(&empty_state.loaded), &[]).contains("(empty)"));
}

#[test]
fn run_loop_with_sanitizes_errors_handles_auto_refresh_and_strips_escapes() {
    let loaded = make_solo_loaded(6);
    let mut state = LiveState::new(
        ViewOptions {
            interval_ms: 0,
            ..ViewOptions::default()
        },
        loaded.clone(),
        true,
    );
    let mut events = vec![
        Some(Event::Key(key(KeyCode::Char('r')))),
        None,
        None,
        Some(Event::Key(key(KeyCode::Char('q')))),
    ]
    .into_iter();
    let mut reloads = 0usize;
    let mut terminal = Terminal::new(TestBackend::new(72, 8)).unwrap();
    run_loop_with(
        &mut terminal,
        &mut state,
        |_| Ok(events.next().unwrap_or(None)),
        |_, _, _| {
            reloads += 1;
            match reloads {
                1 => Err(AgentError::Io(
                    "bad\x1b[31m\x1b]0;title\x07\u{200b}err".to_string(),
                )),
                2 => Ok(Some(loaded.clone())),
                _ => Ok(None),
            }
        },
    )
    .unwrap();
    assert!(reloads >= 3);
    assert!(state.last_error.is_none());
    assert_eq!(
        sanitize_text("  a\tb\x1b[31mred\x1b[0m\x1b]0;osc\x1b\\\u{202e}\u{feff}c  "),
        "a bredc"
    );
}

#[test]
fn assignee_tenant_and_env_board_defaults_filter_and_select_boards() {
    let home = tempfile::tempdir().unwrap();
    write_json_store(home.path());
    write_full_sqlite_db(&home.path().join("kanban.db"));

    let mut env_opts = parse_view_options(&["--once"]).unwrap();
    apply_env_board_default(&mut env_opts, Some("main"));
    let loaded = load_view(home.path(), &env_opts).unwrap();
    assert_eq!(loaded.boards[loaded.current_index].id, "main");

    let mut unknown_env = parse_view_options(&["--once"]).unwrap();
    apply_env_board_default(&mut unknown_env, Some("missing-board"));
    let fallback = load_view(home.path(), &unknown_env).unwrap();
    assert_eq!(fallback.boards[fallback.current_index].id, "ops");

    let mut explicit_opts = parse_view_options(&["--all-boards"]).unwrap();
    apply_env_board_default(&mut explicit_opts, Some("main"));
    assert!(explicit_opts.env_board.is_none());

    assert!(parse_view_options(&["--assignee", "@"]).is_err());
    let filtered = render_kanban_view_once_in(
        home.path(),
        &[
            "main",
            "--once",
            "--assignee=@DEV",
            "--tenant",
            "ACME",
            "--width",
            "160",
        ],
    )
    .unwrap();
    assert!(filtered.contains("@DEV") && filtered.contains("tenant:ACME"));
    assert!(filtered.contains("Fix parser"));

    let no_match = render_kanban_view_once_in(
        home.path(),
        &["main", "--once", "--assignee", "nobody", "--non-empty"],
    )
    .unwrap();
    assert!(no_match.contains("No columns match"));

    let custom_cols =
        render_kanban_view_once_in(home.path(), &["main", "--once", "--columns", "todo,doing"])
            .unwrap();
    assert!(custom_cols.contains("filter: custom") && custom_cols.contains("DOING (1)"));

    let sqlite_non_empty =
        render_kanban_view_once_in(home.path(), &["default", "--once", "--non-empty"]).unwrap();
    assert!(sqlite_non_empty.contains("QA (1)"));
}

#[test]
fn error_header_multiple_column_counts_corrupt_db_and_escape_edge_cases() {
    let mut state = LiveState::new(ViewOptions::default(), make_solo_loaded(3), true);
    assert_eq!(
        build_board_list(&state.loaded)[0].counts,
        vec![("todo".into(), 3)]
    );
    state.last_error = Some("disk busy".to_string());
    let err_snap = render_snapshot_text(&mut state, 100).unwrap();
    assert!(err_snap.contains("refresh error: disk busy"));

    let dir = tempfile::tempdir().unwrap();
    let corrupt_db = dir.path().join("corrupt.db");
    std::fs::write(&corrupt_db, b"not a sqlite database").unwrap();
    assert!(
        render_kanban_view_once_in(dir.path(), &["--db", corrupt_db.to_str().unwrap()]).is_err()
    );

    assert_eq!(sanitize_text("a\x1bXb\u{2066}c\u{e0001}d"), "aXbcd");
}

#[cfg(unix)]
#[test]
fn unreadable_files_and_non_utf8_sqlite_paths_return_errors() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::PermissionsExt;

    let home = tempfile::tempdir().unwrap();
    let json_path = write_json_store(home.path());
    let db_path = home.path().join("locked.db");
    write_full_sqlite_db(&db_path);

    std::fs::set_permissions(&json_path, std::fs::Permissions::from_mode(0o000)).unwrap();
    std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o000)).unwrap();

    assert!(render_kanban_view_once_in(home.path(), &["--once"]).is_err());
    assert!(
        render_kanban_view_once_in(home.path(), &["--db", json_path.to_str().unwrap()]).is_err()
    );
    assert!(render_kanban_view_once_in(home.path(), &["--db", db_path.to_str().unwrap()]).is_err());

    std::fs::set_permissions(&json_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600)).unwrap();

    let non_utf8 = std::path::PathBuf::from(OsString::from_vec(vec![b'/', b't', 0xff]));
    assert!(sqlite_readonly_uri(&non_utf8, false).is_err());
}

#[test]
fn source_fingerprint_skips_idle_reloads_and_detects_disk_changes() {
    let home = tempfile::tempdir().unwrap();
    let json_path = write_json_store(home.path());
    let db_path = home.path().join("kanban/boards/ops-db/kanban.db");
    write_full_sqlite_db(&db_path);

    let opts = ViewOptions::default();
    let mut fp = compute_source_fingerprint(home.path(), &opts);
    assert!(reload_if_changed(home.path(), &opts, &mut fp, false, false)
        .unwrap()
        .is_none());
    assert!(reload_if_changed(home.path(), &opts, &mut fp, true, false)
        .unwrap()
        .is_some());
    assert!(reload_if_changed(home.path(), &opts, &mut fp, false, true)
        .unwrap()
        .is_some());

    // Appending whitespace changes JSON length and triggers an automatic reload.
    let mut bytes = std::fs::read(&json_path).unwrap();
    bytes.push(b'\n');
    std::fs::write(&json_path, bytes).unwrap();
    assert!(reload_if_changed(home.path(), &opts, &mut fp, false, false)
        .unwrap()
        .is_some());

    // Explicit `--db` tracks the DB and its `-wal` sidecar.
    let db_opts = parse_view_options(&["--db", db_path.to_str().unwrap()]).unwrap();
    let mut db_fp = compute_source_fingerprint(home.path(), &db_opts);
    assert!(
        reload_if_changed(home.path(), &db_opts, &mut db_fp, false, false)
            .unwrap()
            .is_none()
    );
    let wal_path = db_path.with_file_name("kanban.db-wal");
    std::fs::write(&wal_path, b"wal-bytes").unwrap();
    let next_fp = compute_source_fingerprint(home.path(), &db_opts);
    assert_ne!(next_fp, db_fp);
}

#[test]
fn run_kanban_command_dispatches_view_and_lists_it_in_help() {
    let dir = tempfile::tempdir().unwrap();
    let json_path = write_json_store(dir.path());
    let out = crate::commands::run_kanban_command(&[
        "view",
        "--db",
        json_path.to_str().unwrap(),
        "--once",
    ])
    .unwrap();
    assert!(out.contains("Ops (ops)"));
    assert!(crate::commands::run_kanban_command(&["help"])
        .unwrap()
        .contains("reformed kanban view"));
}
