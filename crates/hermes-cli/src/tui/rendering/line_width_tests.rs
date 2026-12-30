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
    let cells = terminal.backend().buffer().content();
    cells
        .chunks(usize::from(width))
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
    let text_width = usize::from(width) - 3;
    shown[1..shown.len() - 1]
        .iter()
        .map(|row| row.chars().skip(1).take(text_width).collect::<String>())
        .map(|row| row.trim_end().to_string())
        .collect()
}

fn reply(content: &str) -> Vec<String> {
    let theme = Theme::default_theme();
    let styles = theme.resolved_styles();
    let colors = theme.colors.to_ratatui_colors();
    render_assistant_markdown_lines(content, &styles, &colors, 34)
        .iter()
        .map(Line::to_string)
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
    ] {
        assert_eq!(hard_wrap_segments(text, columns), lines, "{text}");
    }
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
    for first in [1, 6, 11] {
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
    assert_eq!(state.transcript_cache.visual_rows, expected.len());
    // The end of the conversation is at the bottom of a shorter window.
    assert_eq!(conversation(64, 7, &app, &mut state), expected[3..]);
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
    assert_eq!(
        conversation(48, 4, &app, &mut state),
        [
            "    word25 word26 word27 word28 word29 word30",
            "    word31 word32 word33 word34 word35 word36",
        ]
    );
    assert_eq!(
        conversation(34, 4, &app, &mut state),
        [
            "    word25 word26 word27 word28",
            "    word29 word30 word31 word32",
        ]
    );
    assert_eq!(state.scroll_offset, 7);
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
