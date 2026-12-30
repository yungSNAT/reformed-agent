// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::tui::tests::build_test_app;

const FILE: &str = "/srv/garden/notes/spring/march-bas.json";
const LONG_NAME: &str = "garden-club-spring-planting-2026-review";

/// The rows that `draw` leaves on a screen, without the blanks at their ends.
fn rows(width: u16, height: u16, draw: impl FnOnce(&mut Frame<'_>)) -> Vec<String> {
    let backend = ratatui::backend::TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(draw).unwrap();
    cells(&terminal)
}

fn cells(terminal: &ratatui::Terminal<ratatui::backend::TestBackend>) -> Vec<String> {
    let buffer = terminal.backend().buffer();
    buffer
        .content()
        .chunks(usize::from(buffer.area.width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
        .map(|row| row.trim_end().to_string())
        .collect()
}

/// The rows inside the border of the conversation, without the scroll bar.
fn conversation(width: u16, height: u16, app: &App, state: &mut TuiState) -> Vec<String> {
    let theme = Theme::default_theme();
    let colors = theme.colors.to_ratatui_colors();
    let shown = rows(width, height, |frame| {
        let area = frame.area();
        render_messages(frame, app, state, area, &theme.resolved_styles(), &colors);
    });
    inside(&shown[1..shown.len() - 1], width)
}

/// `rows` of the conversation without its border and scroll bar.
fn inside(rows: &[String], width: u16) -> Vec<String> {
    let text_width = usize::from(width) - 3;
    rows.iter()
        .map(|row| row.chars().skip(1).take(text_width).collect::<String>())
        .map(|row| row.trim_end().to_string())
        .collect()
}

fn reply(content: &str) -> Vec<String> {
    let theme = Theme::default_theme();
    let styles = theme.resolved_styles();
    let colors = theme.colors.to_ratatui_colors();
    render_assistant_markdown_lines(content, &styles, &colors)
        .into_iter()
        .flat_map(|line| wrap_line(line, 34))
        .map(|line| line.to_string())
        .collect()
}

#[test]
fn a_long_word_is_split_by_columns_and_the_next_word_follows_its_end() {
    for (text, columns, lines) in [
        ("go abcdef on", 5, vec!["go", "abcde", "f on"]),
        ("abcdefgh x", 4, vec!["abcd", "efgh", "x"]),
        ("界界界界", 4, vec!["界界", "界界"]),
        ("ab界cd", 3, vec!["ab", "界c", "d"]),
        ("界a", 1, vec!["界", "a"]),
        ("界界 界", 5, vec!["界界", "界"]),
        // An accent stays on its letter.
        (
            "e\u{301}e\u{301}e\u{301}",
            2,
            vec!["e\u{301}e\u{301}", "e\u{301}"],
        ),
        // So does this mark, which takes a column of its own.
        ("ｶﾞｶﾞｶﾞ", 4, vec!["ｶﾞｶﾞ", "ｶﾞ"]),
        (
            "context lattice integration is core",
            12,
            vec!["context", "lattice", "integration", "is core"],
        ),
        // Together these letters are measured as 1 column, but each is drawn in its own.
        ("لا لا", 4, vec!["لا", "لا"]),
        // Blanks stay inside a row, and go where it ends.
        ("a  b  c", 4, vec!["a  b", "c"]),
        ("ab  c", 4, vec!["ab", "c"]),
        ("ab cd   ", 5, vec!["ab cd"]),
        ("ab  ", 4, vec!["ab  "]),
        // The indent of a line is no more than half of a narrow row.
        ("  ab cd", 5, vec!["  ab", "  cd"]),
        ("    ab cd", 4, vec!["    ", "  ab", "  cd"]),
    ] {
        let rows = wrap_line(Line::raw(text), columns);
        let rows: Vec<String> = rows.iter().map(Line::to_string).collect();
        assert_eq!(rows, lines, "{text}");
    }
}

#[test]
fn the_blanks_before_the_rest_of_an_item_have_the_style_of_its_marker() {
    let marker = Style::default().add_modifier(Modifier::BOLD);
    let line = Line::from(vec![
        Span::styled("  * ", marker),
        Span::raw("one "),
        Span::styled("two", Modifier::ITALIC),
    ]);
    let rows = wrap_line(line, 9);
    assert_eq!(
        rows,
        [
            Line::from(vec![Span::styled("  * ", marker), Span::raw("one")]),
            Line::from(vec![
                Span::styled("    ", marker),
                Span::styled("two", Modifier::ITALIC),
            ]),
        ]
    );
}

#[test]
fn a_long_word_keeps_the_indent_of_its_text() {
    let notice = [
        "    Resumed march-bas from",
        "    /srv/garden/notes/spring/march",
        "    -bas.json (2 messages).",
    ];
    let text = format!("Resumed march-bas from {FILE} (2 messages).");
    assert_eq!(reply(&text), notice);
    assert_eq!(
        reply(&format!("- see {FILE} now")),
        [
            "    • see",
            "      /srv/garden/notes/spring/mar",
            "      ch-bas.json now",
        ]
    );
    assert_eq!(
        reply(&format!("12. {FILE} is the longest of them")),
        [
            "    12. /srv/garden/notes/spring/m",
            "        arch-bas.json is the",
            "        longest of them",
        ]
    );
    assert_eq!(
        reply(&format!("> {FILE}")),
        ["    ▎ /srv/garden/notes/spring/mar", "      ch-bas.json",]
    );
    assert_eq!(
        reply(&format!("## {FILE}")),
        ["    ## /srv/garden/notes/spring/ma", "       rch-bas.json",]
    );
    // An item that fits, here with no column to spare, stays as it was written.
    let fits = format!("a  {}", "b".repeat(25));
    assert_eq!(reply(&format!("- {fits}")), [format!("    • {fits}")]);
    assert_eq!(reply("- a  b"), ["    • a  b"]);
    assert_eq!(
        reply("- run `ls  -l`  in the garden's folder"),
        ["    • run ls  -l  in the garden's", "      folder"]
    );

    // A tab shows as a blank.
    let text = text.replacen(' ', "\t", 1);
    let theme = Theme::default_theme();
    let mut state = TuiState {
        stream_buffer: text.clone(),
        view_density: ViewDensity::Compact,
        ..TuiState::default()
    };
    let lines: Vec<String> = build_transcript_lines(
        &[
            Message::user(text.as_str()),
            Message::tool_result("1", &text),
        ],
        &mut state,
        &theme.resolved_styles(),
        &theme.colors.to_ratatui_colors(),
        34,
    )
    .iter()
    .map(Line::to_string)
    .collect();
    // The user's message, the tool's result and the reply that is still arriving.
    for first in [1, 7, 12] {
        assert_eq!(lines[first..first + 3], notice, "{lines:?}");
    }
}

#[test]
fn a_long_path_is_drawn_and_counted_as_the_same_rows() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::line_width_tests::a_long_path_is_drawn_and_counted_as_the_same_rows",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    let file = "/srv/garden/notes/2026/spring/sessions/of/the/planting/club/march-bas.json";
    app.messages = vec![
        Message::user(format!(
            "Resumed session march-bas from {file} (2 messages)."
        )),
        Message::assistant(format!("- Read {file} and then the plan.")),
    ];
    let mut state = TuiState {
        view_density: ViewDensity::Compact,
        ..TuiState::default()
    };
    let expected = [
        " ╭ ◆ USER",
        "    Resumed session march-bas from",
        "    /srv/garden/notes/2026/spring/sessions/of/the/planting/cl",
        "    ub/march-bas.json (2 messages).",
        " ╭ ● REFORMED",
        "    • Read",
        "      /srv/garden/notes/2026/spring/sessions/of/the/planting/",
        "      club/march-bas.json and then the plan.",
    ];
    assert_eq!(conversation(64, 10, &app, &mut state), expected);
    // The end of the conversation is at the bottom of a shorter window.
    assert_eq!(conversation(64, 7, &app, &mut state), expected[3..]);

    // A message that arrives later is added to the rows that are there.
    app.messages
        .push(Message::user("one\ttwo  three ".repeat(5)));
    assert_eq!(
        conversation(64, 5, &app, &mut state),
        [
            " ╭ ◆ USER",
            "    one two  three one two  three one two  three one two",
            "    three one two  three",
        ]
    );
}

#[test]
fn every_kind_of_line_is_drawn_whole_at_every_width() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::line_width_tests::every_kind_of_line_is_drawn_whole_at_every_width",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    let arabic =
        "لا يمكن تحديد الأسعار الآن ولا يمكن إرسال السلام إلى الأصدقاء لأن الأمر لا يزال قيد المراجعة "
            .repeat(6);
    let mut reply = Message::assistant_with_tool_calls(
        Some(format!(
            "{arabic}\n- {arabic}\n```rust\n    let total = first_amount + second_amount; // both of them\n```\n| Garden bed | What to plant there |\n|---|---|\n| North | Beans and peas |"
        )),
        vec![hermes_core::ToolCall {
            id: "1".into(),
            function: hermes_core::FunctionCall {
                name: "read_file".into(),
                arguments: serde_json::json!({ "path": FILE }).to_string(),
            },
            extra_content: None,
        }],
    );
    reply.reasoning_content = Some("The beds in the north get the least sun of all.".into());
    app.messages = vec![Message::user(arabic.as_str()), reply];
    let squeezed = |rows: &[String]| rows.concat().replace([' ', '─'], "");
    let mut state = TuiState::default();
    let whole = squeezed(&conversation(83, 80, &app, &mut state));
    for width in 16..83 {
        let rows = conversation(width, 400, &app, &mut state);
        assert_eq!(squeezed(&rows), whole, "{width}");
        let count = rows.iter().rposition(|row| !row.is_empty()).unwrap() + 1;
        assert_eq!(state.transcript_cache.lines.len(), count, "{width}");
        let first = rows[1..].iter().take_while(|row| row.starts_with("    "));
        let words: Vec<&str> = first.flat_map(|row| row.split_whitespace()).collect();
        let expected: Vec<&str> = arabic.split_whitespace().collect();
        assert_eq!(words, expected, "{width}");
        // Only the frame around a message and the blank row between 2 start at the left.
        let left = rows[..count].iter().filter(|row| !row.starts_with("    "));
        assert_eq!(left.count(), 5, "{width}: {rows:?}");
    }
    let rows = conversation(37, 200, &app, &mut state);
    let code = rows.iter().position(|row| row.contains("┌─")).unwrap();
    assert_eq!(
        rows[code..code + 15],
        [
            "    ┌─ code (rust)",
            "    │     let total = first_amount",
            "          + second_amount; // both",
            "          of them",
            "    └─ end code",
            "    │ Garden bed │ What to plant",
            "      there │",
            "    ├────────────┼────────────────",
            "    ─────┤",
            "    │ North      │ Beans and peas",
            "      │",
            "    🤔  reasoning",
            "      The beds in the north get",
            "      the least sun of all.",
            "    ↳ 📖  read_file march-bas.json",
        ]
    );
}

#[test]
fn only_a_reply_of_too_many_lines_is_cut_whatever_the_width() {
    let _guard = crate::test_env_lock::lock();
    let theme = Theme::default_theme();
    let styles = theme.resolved_styles();
    let colors = theme.colors.to_ratatui_colors();
    let cut = |lines: usize, arriving: bool, width: u16| {
        let items: String = (1..=lines)
            .map(|item| format!("- item{item} {}\n", "word ".repeat(45)))
            .collect();
        let mut state = TuiState::default();
        let mut messages = Vec::new();
        if arriving {
            state.stream_buffer = items;
        } else {
            messages.push(Message::assistant(items));
        }
        let rows = build_transcript_lines(&messages, &mut state, &styles, &colors, width);
        let text: String = rows.iter().map(Line::to_string).collect();
        let shown = text.matches("item").count();
        assert_eq!(
            text.contains(" hidden)") || text.contains(" trimmed "),
            shown < lines
        );
        lines - shown
    };
    for width in [30, 80] {
        assert_eq!(cut(260, false, width), 0, "{width}");
        assert_eq!(cut(261, false, width), 2, "{width}");
        assert_eq!(cut(140, true, width), 0, "{width}");
        assert_eq!(cut(141, true, width), 1, "{width}");
    }
}

#[test]
fn a_new_width_keeps_the_place_in_a_message_that_wraps() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::line_width_tests::a_new_width_keeps_the_place_in_a_message_that_wraps",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    let words: Vec<String> = (1..=60).map(|n| format!("word{n:02}")).collect();
    app.messages = vec![Message::user(words.join(" "))];
    let mut state = TuiState {
        auto_follow_transcript: false,
        scroll_offset: 4,
        view_density: ViewDensity::Compact,
        ..TuiState::default()
    };
    let backend = ratatui::backend::TestBackend::new(48, 10);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    let mut resized = |width: u16, state: &mut TuiState| {
        terminal.backend_mut().resize(width, 10);
        take_new_size(&mut terminal, state);
        assert_eq!(terminal.get_frame().area().width, width);
        terminal
            .draw(|frame| {
                let theme = Theme::default_theme();
                colour_depth::draw_screen(frame, &app, state, &theme, |_| None);
            })
            .unwrap();
        let shown = cells(&terminal);
        inside(&shown[2..5], width)
    };
    assert_eq!(
        resized(48, &mut state),
        [
            "    word19 word20 word21 word22 word23 word24",
            "    word25 word26 word27 word28 word29 word30",
            "    word31 word32 word33 word34 word35 word36",
        ]
    );
    assert_eq!(
        resized(34, &mut state),
        [
            "    word17 word18 word19 word20",
            "    word21 word22 word23 word24",
            "    word25 word26 word27 word28",
        ]
    );
    assert_eq!(state.scroll_offset, 8);
    // At the end of the conversation, the end stays.
    state.auto_follow_transcript = true;
    take_new_size(
        &mut ratatui::Terminal::new(ratatui::backend::TestBackend::new(9, 9)).unwrap(),
        &mut state,
    );
    assert_eq!(state.scroll_offset, 0);
}

#[test]
fn the_place_is_found_at_the_nearest_of_equal_lines() {
    let lines = ["a", "b", "a", "b", "a"].map(Line::raw);
    for (text, near, found) in [
        ("a", 0, Some(0)),
        ("a", 2, Some(2)),
        ("a", 9, Some(4)),
        ("b", 4, Some(3)),
        ("c", 2, None),
    ] {
        assert_eq!(find_anchor_line_index(&lines, text, near), found);
    }
}

#[test]
fn a_session_label_shortens_random_ids_and_only_names_that_are_too_long() {
    let id = "3f2a9c1e-7b4d-4e0a-9c55-2d8e61f0a7b3";
    assert_eq!(session_label(id, 40), "3f2a9c1e");
    assert_eq!(session_label("march-bas", 9), "march-bas");
    assert_eq!(session_label("march-bas", 8), "march-b…");
    // Each of these characters takes 2 columns.
    assert_eq!(session_label("園芸計画の記録", 9), "園芸計画…");
    assert_eq!(session_label("a\u{1b}[2Jb", 9), "ab");
}

#[test]
fn the_header_shows_the_whole_name_before_the_key_bindings() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::line_width_tests::the_header_shows_the_whole_name_before_the_key_bindings",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    let colors = Theme::default_theme().colors.to_ratatui_colors();
    for (name, width, shown) in [
        ("march-bas", 64, "march-bas  ·  Printing press 2.0 …"),
        (
            "march-bas",
            80,
            "march-bas  ·  Printing press 2.0  ·  Enter send  …",
        ),
        (
            "march-bas",
            110,
            "march-bas  ·  Printing press 2.0  ·  Enter send  ·  Ctrl+J newline  ·  / comman…",
        ),
        (LONG_NAME, 64, "garden-club-spring-planting-2026-…"),
        // With no column to spare.
        (&LONG_NAME[..34], 64, "garden-club-spring-planting-2026-r"),
        (
            LONG_NAME,
            80,
            "garden-club-spring-planting-2026-review  ·  Print…",
        ),
    ] {
        app.session_id = name.to_string();
        let header = rows(width, 1, |frame| {
            let area = frame.area();
            render_header(frame, &app, area, &colors);
        });
        let expected = format!(" ▤ Reformed Agent  ·  session {shown}");
        assert_eq!(header, [expected], "{width}");
    }
}

#[test]
fn the_status_bar_gives_a_long_name_only_the_room_that_is_left() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::line_width_tests::the_status_bar_gives_a_long_name_only_the_room_that_is_left",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.set_mouse_enabled(false);
    app.current_model = "model-1".to_string();
    app.messages = vec![Message::user("one"), Message::assistant("two")];
    let colors = Theme::default_theme().colors.to_ratatui_colors();
    for (name, width, jobs, shown) in [
        ("march-bas", 64, 0, "march-bas | detailed | lane:on (l"),
        (
            "march-bas",
            80,
            0,
            "march-bas | detailed | lane:on (live) | mouse:off",
        ),
        (LONG_NAME, 64, 0, "garden-club… | detailed | lane:on"),
        (
            LONG_NAME,
            80,
            2,
            "garden-club… | detailed | lane:on (live) | bg:2 |",
        ),
        (
            LONG_NAME,
            110,
            0,
            "garden-club-spring-planting-2026-review | detailed | lane:on (live) | mouse:off",
        ),
        (
            LONG_NAME,
            110,
            2,
            "garden-club-spring-planting-202… | detailed | lane:on (live) | bg:2 | mouse:off",
        ),
    ] {
        app.session_id = name.to_string();
        let state = TuiState {
            background_jobs_running: jobs,
            ..TuiState::default()
        };
        let status = rows(width, 1, |frame| {
            let area = frame.area();
            render_status(frame, &app, &state, area, &colors);
        });
        let expected = format!("✓ INSERT | model-1 | 2 msgs | {shown}");
        assert_eq!(status, [expected], "{width}");
    }
}

#[test]
fn the_status_bar_shows_a_long_name_while_a_reply_runs() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::line_width_tests::the_status_bar_shows_a_long_name_while_a_reply_runs",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.set_mouse_enabled(false);
    app.session_id = LONG_NAME.to_string();
    let colors = Theme::default_theme().colors.to_ratatui_colors();
    let state = TuiState {
        processing: true,
        ..TuiState::default()
    };
    for (width, shown) in [
        (110, "garden-club… | detailed | lane:on"),
        (
            150,
            "garden-club-spring-planting-2026-… | detailed | lane:on (live) | mouse:off",
        ),
        (
            155,
            "garden-club-spring-planting-2026-review | detailed | lane:on (live) | mouse:off",
        ),
    ] {
        let status = rows(width, 1, |frame| {
            let area = frame.area();
            render_status(frame, &app, &state, area, &colors);
        });
        let expected = format!(
            "⟳⠋ PROCESSING 0.0s [████████████] awaiting first token | INSERT | 0 msgs | {shown}"
        );
        assert_eq!(status, [expected], "{width}");
    }
}
