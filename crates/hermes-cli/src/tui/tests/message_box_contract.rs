// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::message_box::{
    editor_draft, input_rows, CLEARED_NOTICE, CLEAR_HINT, UNDO_BYTES, UNDO_LIMIT,
};

const NO_KEY: KeyModifiers = KeyModifiers::NONE;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
const ALT: KeyModifiers = KeyModifiers::ALT;
const CMD: KeyModifiers = KeyModifiers::SUPER;

fn box_with(input: &str, cursor: usize) -> TuiState {
    TuiState {
        input: input.to_string(),
        cursor_position: cursor,
        ..TuiState::default()
    }
}

/// Presses a key and gives the text and cursor after it.
fn box_press(
    state: &mut TuiState,
    app: &mut App,
    code: KeyCode,
    modifiers: KeyModifiers,
) -> (String, usize) {
    assert!(!state.handle_key(KeyEvent::new(code, modifiers), app));
    (state.input.clone(), state.cursor_position)
}

/// `text` with the cursor behind it.
fn at_end(text: &str) -> (String, usize) {
    (text.to_string(), text.len())
}

#[test]
fn editing_keys_move_and_delete_by_word_and_line() {
    let alt_gr = CTRL | ALT;
    for (code, modifiers, input, cursor, expected, moved) in [
        (KeyCode::Backspace, NO_KEY, "one two", 7, "one tw", 6),
        (KeyCode::Backspace, CTRL, "one two", 7, "one ", 4),
        (KeyCode::Backspace, ALT, "one two", 7, "one ", 4),
        (KeyCode::Char('w'), CTRL, "one two  x", 9, "one x", 4),
        (KeyCode::Char('w'), CTRL, "one", 0, "one", 0),
        (KeyCode::Char('w'), ALT, "one", 3, "one", 3),
        (KeyCode::Delete, NO_KEY, "one two", 0, "ne two", 0),
        (KeyCode::Delete, CTRL, "one two", 0, " two", 0),
        (KeyCode::Delete, ALT, "one two", 3, "one", 3),
        (KeyCode::Char('d'), ALT, "a b", 0, " b", 0),
        (KeyCode::Char('d'), ALT, "a b", 3, "a b", 3),
        (KeyCode::Char('d'), CTRL, "a b", 0, "a b", 0),
        (KeyCode::Char('u'), CTRL, "one\ntwo", 5, "one\nwo", 4),
        (KeyCode::Char('u'), CTRL, "one\ntwo", 4, "onetwo", 3),
        (KeyCode::Char('u'), ALT, "one", 3, "one", 3),
        (KeyCode::Char('k'), CTRL, "one\ntwo", 1, "o\ntwo", 1),
        (KeyCode::Char('k'), CTRL, "one\ntwo", 3, "onetwo", 3),
        (KeyCode::Char('k'), alt_gr, "one", 0, "one", 0),
        (KeyCode::Char('b'), ALT, "one two", 7, "one two", 4),
        (KeyCode::Char('b'), CTRL, "one two", 7, "one two", 7),
        (KeyCode::Left, ALT, "one two", 7, "one two", 4),
        (KeyCode::Char('f'), ALT, "one two", 0, "one two", 3),
        (KeyCode::Right, ALT, "a bc", 0, "a bc", 1),
        (KeyCode::Char('e'), CTRL, "one two", 3, "one two", 7),
        (KeyCode::Backspace, CMD, "one\ntwo x", 9, "one\n", 4),
        (KeyCode::Backspace, CMD, "one\ntwo", 4, "onetwo", 3),
        (KeyCode::Delete, CMD, "one two\nx", 1, "o\nx", 1),
        (KeyCode::Delete, CMD, "one\ntwo", 3, "onetwo", 3),
        (KeyCode::Left, CMD, "one two", 7, "one two", 0),
        (KeyCode::Right, CMD, "one two", 0, "one two", 7),
        (KeyCode::Char('v'), CMD, "one", 3, "one", 3),
    ] {
        let mut state = box_with(input, cursor);
        state.apply_editor_input(KeyEvent::new(code, modifiers));
        assert_eq!(
            (state.input.as_str(), state.cursor_position),
            (expected, moved),
            "{modifiers:?} {code:?} in {input:?}"
        );
    }
}

#[test]
fn arrows_and_deletes_take_whole_symbols() {
    if !crate::isolated_test_profile::enter("tui::tests::arrows_and_deletes_take_whole_symbols") {
        return;
    }
    let mut app = app_after(&[]);
    for symbol in ["❤\u{fe0f}", "👩\u{200d}💻", "🇦🇺", "e\u{301}", "a", "界"] {
        let text = format!("x{symbol}{symbol}");
        let (first, second, end) = (1, 1 + symbol.len(), text.len());
        let mut state = box_with(&text, end);
        for (code, cursor) in [
            (KeyCode::Left, second),
            (KeyCode::Left, first),
            (KeyCode::Left, 0),
            (KeyCode::Left, 0),
            (KeyCode::Right, first),
            (KeyCode::Right, second),
            (KeyCode::Right, end),
            (KeyCode::Right, end),
        ] {
            let moved = box_press(&mut state, &mut app, code, NO_KEY);
            assert_eq!(moved, (text.clone(), cursor), "{symbol} {code:?}");
        }
        let one = format!("x{symbol}");
        let left = box_press(&mut state, &mut app, KeyCode::Backspace, NO_KEY);
        assert_eq!(left, at_end(&one));
        box_press(&mut state, &mut app, KeyCode::Left, NO_KEY);
        let left = box_press(&mut state, &mut app, KeyCode::Delete, NO_KEY);
        assert_eq!(left, at_end("x"));

        // Up and Down keep the column on the screen and do not stop inside a symbol either. The
        // cursor starts in column 2, which is halfway through a symbol of 2 columns.
        let narrow = ["a", "e\u{301}"].contains(&symbol);
        let (above, below) = if narrow { (second, 3) } else { (first, 2) };
        let mut state = box_with(&format!("{text}\nabc"), text.len() + 3);
        box_press(&mut state, &mut app, KeyCode::Up, NO_KEY);
        assert_eq!(state.cursor_position, above, "{symbol}");
        box_press(&mut state, &mut app, KeyCode::Down, NO_KEY);
        assert_eq!(state.cursor_position, text.len() + below, "{symbol}");
    }
}

#[test]
fn undo_and_redo_step_through_the_edits_of_a_message() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::undo_and_redo_step_through_the_edits_of_a_message",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState::default();
    let undo = (KeyCode::Char('z'), CTRL);
    let redo = (KeyCode::Char('y'), CTRL);
    let shift_redo = (KeyCode::Char('Z'), CTRL | KeyModifiers::SHIFT);
    for ((code, modifiers), expected) in [
        (undo, ""),
        ((KeyCode::Char('z'), NO_KEY), "z"),
        ((KeyCode::Char('y'), NO_KEY), "zy"),
        (undo, "z"),
        (redo, "zy"),
        (redo, "zy"),
        (undo, "z"),
        (undo, ""),
        (shift_redo, "z"),
        ((KeyCode::Char('z'), CMD), ""),
        ((KeyCode::Char('z'), CMD | KeyModifiers::SHIFT), "z"),
        // A new edit drops what was undone.
        ((KeyCode::Char('x'), NO_KEY), "zx"),
        (redo, "zx"),
        ((KeyCode::Char('w'), CTRL), ""),
        (undo, "zx"),
    ] {
        let after = box_press(&mut state, &mut app, code, modifiers);
        assert_eq!(after, at_end(expected), "{modifiers:?} {code:?}");
    }
    state.insert_paste_at_cursor("one\ntwo");
    let undone = box_press(&mut state, &mut app, undo.0, undo.1);
    assert_eq!(undone, at_end("zx"));

    // Moving the cursor is not an edit, and the oldest edits are dropped.
    let edits = state.undo.len();
    box_press(&mut state, &mut app, KeyCode::Left, NO_KEY);
    assert_eq!(state.undo.len(), edits);
    for _ in 0..UNDO_LIMIT {
        state.insert_paste_at_cursor("a");
    }
    assert_eq!(state.undo.len(), UNDO_LIMIT);
    assert_eq!(state.undo[0].0, "zx");

    // So are those that take too much space, but never the last one.
    let mut state = TuiState::default();
    state.insert_paste_at_cursor(&"a".repeat(UNDO_BYTES / 2));
    for _ in 0..4 {
        state.insert_paste_at_cursor("b");
    }
    assert_eq!(state.undo.len(), 1);
    state.insert_paste_at_cursor(&"a".repeat(UNDO_BYTES));
    let whole = state.input.clone();
    box_press(&mut state, &mut app, KeyCode::Esc, NO_KEY);
    box_press(&mut state, &mut app, KeyCode::Esc, NO_KEY);
    assert!(state.input.is_empty() && state.undo.len() == 1);
    box_press(&mut state, &mut app, undo.0, undo.1);
    assert!(state.input == whole);
}

/// What the interface gets when a Windows console reports `text` as keys without a pause.
fn console_events(text: &str) -> Vec<TerminalEvent> {
    let mut keys = text.chars().map(|ch| {
        let code = match ch {
            '\r' => KeyCode::Enter,
            '\t' => KeyCode::Tab,
            ch => KeyCode::Char(ch),
        };
        CrosstermEvent::Key(KeyEvent::from(code))
    });
    let (sender, mut events) = mpsc::unbounded_channel();
    let open = std::sync::atomic::AtomicBool::new(false);
    let gap = Some(PASTED_KEY_GAP);
    assert!(forward_terminal_events(&open, |_| keys.next(), gap, &sender));
    std::iter::from_fn(|| events.try_recv().ok().map(|(event, _)| event)).collect()
}

#[test]
fn a_line_pasted_as_keys_only_filters_a_picker() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_line_pasted_as_keys_only_filters_a_picker",
    ) {
        return;
    }
    let mut app = app_after(&["old prompt"]);
    let mut state = TuiState::default();
    let now = Instant::now();
    let mut paste = |state: &mut TuiState, line: &str| {
        let events = console_events(&format!("{line}\r"));
        let [TerminalEvent::Typed(text), TerminalEvent::Key(enter)] = events.as_slice() else {
            panic!("a line and Enter");
        };
        assert_eq!((text.as_str(), enter.code), (line, KeyCode::Enter));
        state.add_text(TerminalEvent::Typed(text.clone()), &mut app, now);
        key_passes(state, KeyCode::Enter, now)
    };
    let picker = |kind| {
        let items = ["deepseek", "2nd"].map(|label| PickerItem {
            label: label.to_string(),
            detail: String::new(),
            value: label.to_string(),
        });
        PickerModal::new(kind, "Pick", items.to_vec())
    };

    // On its own, `d` disconnects a provider and a digit chooses an entry.
    state.open_modal(picker(PickerKind::ModelProvider));
    assert!(!paste(&mut state, "deep"));
    let modal = state.modal.as_ref().unwrap();
    assert_eq!(modal.query, "deep");
    assert_eq!(modal.selected_item().unwrap().value, "deepseek");
    for line in ["d\tfoo", "1\tfoo", "\t2"] {
        state.open_modal(picker(PickerKind::ModelProvider));
        assert!(!paste(&mut state, line));
        assert_eq!(state.modal.as_ref().unwrap().query, line);
    }
    let prompt = "Which?".to_string();
    state.open_modal(picker(PickerKind::InteractiveQuestion { prompt }));
    assert!(!paste(&mut state, "22"));
    let modal = state.modal.as_ref().unwrap();
    assert!(modal.query.is_empty() && modal.selected_filtered == 0);
    state.close_modal();

    // A search takes it too. Otherwise it goes in the box as 1 edit, and Enter sends it.
    state.history_search_active = true;
    assert!(!paste(&mut state, "old"));
    assert_eq!(state.history_search_query, "old");
    assert_eq!(state.input, "old prompt");
    state = TuiState::default();
    assert!(paste(&mut state, "a\tb"));
    assert_eq!(state.input, "a\tb");
    state = TuiState::default();
    assert!(paste(&mut state, "/mode"));
    assert_eq!(state.input, "/mode");
    assert_eq!(state.undo.len(), 1);
    assert!(state.completions.contains(&"/model".to_string()));

    // A paste that was read before a prompt returned to the box does not shorten the rest.
    state = TuiState::default();
    let later = now + Duration::from_millis(400);
    state.approvals.composer_filled(later);
    state.history_search_active = true;
    state.add_text(TerminalEvent::Typed("old".to_string()), &mut app, now);
    let soon = now + Duration::from_millis(600);
    assert!(!key_passes(&mut state, KeyCode::Enter, soon));

    // A picker ignores a paste of any other kind.
    state = TuiState::default();
    state.open_modal(picker(PickerKind::ModelProvider));
    let lines = TerminalEvent::Paste("one\ntwo".to_string());
    state.add_text(lines, &mut app, now);
    assert_eq!(state.status_message, "Paste ignored while picker is open");
    assert!(state.input.is_empty());

    // Keys that come after an Enter are joined as well. A key on its own stays a key.
    let keys = ['\r', 'a', 'b'].map(|ch| match ch {
        '\r' => TerminalEvent::Key(KeyEvent::from(KeyCode::Enter)),
        ch => TerminalEvent::Key(KeyEvent::from(KeyCode::Char(ch))),
    });
    let joined = message_box::join_typed(keys.into_iter());
    assert!(matches!(joined.as_slice(),
        [TerminalEvent::Key(_), TerminalEvent::Typed(text)] if text == "ab"));
    for keys in ["d", "\t", "\t\t"] {
        let read = console_events(keys);
        assert_eq!(read.len(), keys.len());
        assert!(read.iter().all(|event| matches!(event, TerminalEvent::Key(_))));
    }
}

#[test]
fn long_lines_break_between_words_and_inside_long_ones() {
    for (input, width, expected) in [
        ("", 5, vec![""]),
        ("hello", 5, vec!["hello"]),
        ("hello world", 5, vec!["hello ", "world"]),
        ("hello  world", 5, vec!["hello ", " ", "world"]),
        ("hello\tworld", 5, vec!["hello", "\t", "world"]),
        ("a bcdef", 4, vec!["a ", "bcde", "f"]),
        ("a bcd界", 4, vec!["a ", "bcd", "界"]),
        ("a bc界", 4, vec!["a ", "bc界"]),
        ("ab\n\ncde", 2, vec!["ab", "", "cd", "e"]),
        ("a b\nabc d", 4, vec!["a b", "abc ", "d"]),
        ("e\u{301}e\u{301}e", 2, vec!["e\u{301}e\u{301}", "e"]),
        ("界a", 1, vec!["界", "a"]),
        ("ab\r\nc", 3, vec!["ab", "c"]),
        ("❤\u{fe0f}❤\u{fe0f}x", 4, vec!["❤\u{fe0f}❤\u{fe0f}", "x"]),
        ("❤\u{fe0f}❤\u{fe0f}", 3, vec!["❤\u{fe0f}", "❤\u{fe0f}"]),
        ("👩\u{200d}💻ab", 4, vec!["👩\u{200d}💻ab"]),
    ] {
        let rows: Vec<_> = input_rows(input, width)
            .into_iter()
            .map(|row| &input[row])
            .collect();
        assert_eq!(rows, expected, "{input:?} at {width}");
    }
}

#[test]
fn the_cursor_is_where_the_screen_draws_it() {
    // The Arabic letters join, but the screen gives each its own column, as it does for a
    // half-width sound mark.
    for (input, expected) in [
        ("a\tb", (0, 3)),
        ("❤\u{fe0f}❤\u{fe0f}", (0, 4)),
        ("❤\u{fe0f}❤\u{fe0f}❤\u{fe0f}", (1, 2)),
        ("\u{644}\u{627}", (0, 2)),
        ("\u{ff76}\u{ff9e}abc", (1, 1)),
        ("ab\n", (1, 0)),
    ] {
        assert_eq!(box_with(input, input.len()).input_cursor(4), expected, "{input:?}");
    }
}

#[test]
fn the_cursor_follows_the_text_in_a_wrapped_message() {
    let area = Rect::new(0, 0, 8, 4);
    let mut state = box_with("hello world\tagain", 0);
    // Each row holds 5 columns, and 2 of the 4 rows fit.
    for (cursor, x, y, shown, hidden) in [
        (0, 1, 1, "hello", "again"),
        (5, 6, 1, "hello", "again"),
        (6, 1, 2, "world", "again"),
        (11, 1, 2, "world", "hello"),
        (12, 1, 2, "again", "hello"),
        (13, 2, 2, "again", "hello"),
        (17, 6, 2, "again", "hello"),
    ] {
        state.cursor_position = cursor;
        let mut position = None;
        let rendered = rendered_frame(area.width, area.height, |frame, colors| {
            position = render_input(frame, &state, area, colors);
        });
        assert_eq!(position, Some(Position { x, y }), "cursor {cursor}");
        assert!(rendered.contains(shown), "cursor {cursor}: {rendered:?}");
        assert!(!rendered.contains(hidden), "cursor {cursor}: {rendered:?}");
    }
}

#[test]
fn the_message_box_grows_with_wrapped_lines_up_to_10_rows() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::the_message_box_grows_with_wrapped_lines_up_to_10_rows",
    ) {
        return;
    }
    let app = app_after(&[]);
    for (input, top) in [
        (String::new(), 20),
        ("a".repeat(27), 20),
        ("a".repeat(28), 19),
        ("a\n".repeat(9), 11),
        ("a\n".repeat(30), 11),
        ("❤\u{fe0f}".repeat(13), 20),
        ("❤\u{fe0f}".repeat(27), 18),
    ] {
        let mut state = box_with(&input, input.len());
        let backend = ratatui::backend::TestBackend::new(30, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, &app, &mut state, &Theme::default_theme()))
            .unwrap();
        let cells = terminal.backend().buffer().content();
        let box_top = cells.chunks(30).position(|row| {
            let row: String = row.iter().map(|cell| cell.symbol()).collect();
            row.contains(" Message ")
        });
        assert_eq!(box_top, Some(top), "{input:?}");
        let hearts = cells.iter().filter(|cell| cell.symbol().contains('❤'));
        assert_eq!(hearts.count(), input.matches('❤').count());
    }
}

#[test]
fn the_cursor_moves_up_and_down_by_row() {
    let words = "hello brave new world";
    for (input, cursor, down, expected) in [
        (words, 21, false, Some(15)),
        (words, 15, false, Some(9)),
        (words, 9, false, Some(3)),
        (words, 3, false, None),
        (words, 3, true, Some(9)),
        (words, 15, true, Some(19)),
        (words, 19, true, None),
        ("ab\n界界", 9, false, Some(2)),
        ("ab\n界界", 1, true, Some(3)),
        ("ab\n界界", 2, true, Some(6)),
        ("abcd\nx", 4, true, Some(6)),
        ("ab\r\ncdef", 8, false, Some(2)),
    ] {
        let mut state = box_with(input, cursor);
        state.input_width = 6;
        assert_eq!(state.cursor_in_next_row(down), expected, "{input:?} at {cursor}");
    }
}

#[test]
fn a_wrapped_line_is_crossed_row_by_row_before_older_prompts_show() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_wrapped_line_is_crossed_row_by_row_before_older_prompts_show",
    ) {
        return;
    }
    // A sent command whose name starts the names of others, so it has completions.
    let sent = "/codex review the last commit and fix what it finds";
    let mut app = app_after(&["old", sent]);
    let draft = "a".repeat(60);
    let mut state = box_with(&draft, 60);
    let backend = ratatui::backend::TestBackend::new(30, 24);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| render(frame, &app, &mut state, &Theme::default_theme()))
        .unwrap();
    // The rows hold 27, 27 and 6 columns of the draft, and 23, 23 and 5 of the command.
    for (code, modifiers, expected) in [
        (KeyCode::Up, NO_KEY, (draft.as_str(), 33)),
        (KeyCode::Down, NO_KEY, (&draft, 60)),
        (KeyCode::Up, NO_KEY, (&draft, 33)),
        (KeyCode::Up, NO_KEY, (&draft, 6)),
        (KeyCode::Up, CMD, (&draft, 6)),
        (KeyCode::Up, NO_KEY, (sent, 51)),
        (KeyCode::Up, NO_KEY, (sent, 28)),
        (KeyCode::Up, NO_KEY, (sent, 5)),
        (KeyCode::Up, NO_KEY, ("old", 3)),
        (KeyCode::Down, NO_KEY, (sent, 51)),
        (KeyCode::Down, CMD, (sent, 51)),
        (KeyCode::Down, NO_KEY, (&draft, 60)),
    ] {
        let shown = box_press(&mut state, &mut app, code, modifiers);
        assert_eq!((shown.0.as_str(), shown.1), expected, "{code:?}");
        assert!(state.completions.is_empty(), "{code:?} opened completions");
    }
}

#[test]
fn only_typed_characters_extend_a_search() {
    if !crate::isolated_test_profile::enter("tui::tests::only_typed_characters_extend_a_search") {
        return;
    }
    let mut app = app_after(&["a@b", "old"]);
    let mut state = TuiState::default();
    state.insert_paste_at_cursor("half");
    let lane_open = state.activity_lane_open;
    for (code, modifiers, query, shown) in [
        (KeyCode::Char('r'), CTRL, "", "half"),
        (KeyCode::Char('o'), NO_KEY, "o", "old"),
        (KeyCode::Char('w'), CTRL, "o", "old"),
        (KeyCode::Char('l'), CTRL, "o", "old"),
        (KeyCode::Char('j'), CTRL, "o", "old"),
        (KeyCode::Char('z'), CTRL, "o", "old"),
        (KeyCode::Char('z'), CMD, "o", "old"),
        (KeyCode::Char('b'), ALT, "o", "old"),
        (KeyCode::Char('l'), NO_KEY, "ol", "old"),
        (KeyCode::Backspace, NO_KEY, "o", "old"),
        (KeyCode::Char('u'), CTRL, "", "old"),
        (KeyCode::Char('@'), CTRL | ALT, "@", "a@b"),
        (KeyCode::Char('B'), KeyModifiers::SHIFT, "@B", "a@b"),
        (KeyCode::Char('r'), NO_KEY, "@Br", "a@b"),
        (KeyCode::Char('u'), NO_KEY, "@Bru", "a@b"),
    ] {
        let after = box_press(&mut state, &mut app, code, modifiers);
        assert_eq!(after, at_end(shown), "{modifiers:?} {code:?}");
        assert_eq!(state.history_search_query, query, "{modifiers:?} {code:?}");
    }
    assert_eq!(state.activity_lane_open, lane_open);
    // A shortcut leaves an edit of what was found alone.
    state.history_search_query = "o".to_string();
    state.insert_paste_at_cursor("er");
    box_press(&mut state, &mut app, KeyCode::Char('w'), CTRL);
    assert_eq!(state.input, "a@ber");
    box_press(&mut state, &mut app, KeyCode::Char('r'), CTRL);
    assert!(!state.history_search_active);
    for undone in ["a@b", "old"] {
        let after = box_press(&mut state, &mut app, KeyCode::Char('z'), CTRL);
        assert_eq!(after, at_end(undone));
    }
}
