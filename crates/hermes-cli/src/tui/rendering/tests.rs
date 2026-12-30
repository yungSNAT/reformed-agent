// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

fn build_test_app(home: &std::path::Path) -> App {
    use clap::Parser;

    let config_dir = home.join("config");
    std::fs::create_dir_all(&config_dir).expect("create config dir");
    let cli = crate::cli::Cli::try_parse_from([
        "hermes",
        "-C",
        config_dir.to_str().expect("UTF-8 test configuration path"),
        "--ignore-user-config",
        "--ignore-rules",
    ])
    .expect("parse cli");
    tokio::runtime::Runtime::new()
        .expect("tokio runtime")
        .block_on(App::new(cli))
        .expect("build app")
}

#[test]
fn palette_markdown_keeps_the_label_fill_off_the_reply_body() {
    let theme = crate::theme::reformation_theme();
    let styles = theme.resolved_styles();
    let colors = theme.colors.to_ratatui_colors();
    let (_, _, label, _) = role_visuals(hermes_core::MessageRole::Assistant, &styles, &colors);
    assert_ne!(label.bg, Some(colors.background));
    let mut state = TuiState {
        stream_buffer: "Partial reply".into(),
        ..TuiState::default()
    };
    let streamed = build_transcript_lines(&[], &mut state, &styles, &colors, 80);
    assert_eq!(streamed[0].spans.len(), 2);
    for span in &streamed[0].spans {
        assert_eq!(span.style, label.add_modifier(Modifier::BOLD));
    }
    let reply = streamed[1]
        .spans
        .iter()
        .find(|span| span.content.contains("Partial reply"))
        .unwrap();
    assert_eq!(reply.style.bg, Some(colors.background));
    let lines = render_assistant_markdown_lines(
        "Overview\n# Heading\n- Item\n1. Next\n> Quote\nMore `code`",
        &styles,
        &colors,
    );
    assert_eq!(lines.len(), 6);
    for span in lines.iter().flat_map(|line| &line.spans) {
        if !span.content.trim().is_empty() {
            assert_eq!(span.style.bg, Some(colors.background), "{}", span.content);
        }
    }
}

#[test]
fn palette_custom_text_keeps_its_explicit_backdrop() {
    use hermes_core::MessageRole;

    let mut theme = crate::theme::default_theme();
    for style in [
        &mut theme.styles.user_input,
        &mut theme.styles.assistant_response,
        &mut theme.styles.system_message,
    ] {
        style.fg = Some("#000000".into());
        style.bg = Some("#E5E4E2".into());
    }
    let styles = theme.resolved_styles();
    let colors = theme.colors.to_ratatui_colors();
    let check = |style: Style| {
        assert_eq!(style.fg, Some(colors.background));
        assert_eq!(style.bg, Some(colors.foreground));
    };
    let lines = render_assistant_markdown_lines("Intro\n- Item\n1. Next", &styles, &colors);
    assert_eq!(lines.len(), 3);
    for (line, text) in lines.iter().zip(["Intro", "Item", "Next"]) {
        let span = line
            .spans
            .iter()
            .find(|s| s.content.contains(text))
            .unwrap();
        check(span.style);
    }
    for role in [
        MessageRole::Assistant,
        MessageRole::User,
        MessageRole::System,
    ] {
        let (_, _, label, body) = role_visuals(role, &styles, &colors);
        check(label);
        check(body);
    }
}

#[test]
fn palette_status_errors_stand_out_on_every_skin() {
    for &(name, _) in crate::skin_engine::BUILTIN_SKINS {
        let colors = crate::skin_engine::resolve_theme(name)
            .colors
            .to_ratatui_colors();
        let error = status_message_style("Error: failed", &colors);
        assert_ne!(error, status_message_style("Ready", &colors), "{name}");
        assert_ne!(
            error,
            status_message_style("Warning: retry", &colors),
            "{name}"
        );
    }
}

#[test]
fn palette_selected_commands_contrast_even_when_the_canvas_matches_the_fill() {
    let black = Color::Rgb(0, 0, 0);
    let platinum = Color::Rgb(229, 228, 226);
    for (fill, text) in [
        (platinum, black),
        (black, platinum),
        (Color::Rgb(0, 94, 184), platinum),
        (Color::Rgb(255, 211, 42), black),
        (Color::Indexed(16), platinum),
        (Color::Indexed(21), platinum),
        (Color::Indexed(46), black),
        (Color::Indexed(196), black),
        (Color::Indexed(231), black),
        (Color::Indexed(232), platinum),
        (Color::Indexed(240), platinum),
        (Color::Indexed(241), platinum),
        (Color::Indexed(243), black),
        (Color::Indexed(255), black),
    ] {
        assert_eq!(selected_command_colours(fill), (text, fill));
    }
}

/// Text and background colours of the selected command drawn over `fill`.
fn selected_command_colours(fill: Color) -> (Color, Color) {
    let mut colors = crate::theme::light_theme().colors.to_ratatui_colors();
    colors.background = fill;
    colors.status_bar_strong = fill;
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(92, 23)).unwrap();
    terminal
        .draw(|frame| {
            render_completions_popup(
                frame,
                &["/help".into()],
                Some(0),
                Rect::new(0, 0, 92, 20),
                Rect::new(0, 19, 92, 3),
                &colors,
            );
        })
        .unwrap();
    let command = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .find(|cell| cell.symbol() == "/")
        .expect("selected command");
    (command.fg, command.bg)
}

#[test]
fn palette_selection_uses_a_readable_fill_when_neither_ink_is_legible() {
    for fill in [
        Color::Reset,
        Color::Black,
        Color::DarkGray,
        Color::Red,
        Color::Blue,
        Color::Magenta,
        Color::Yellow,
        Color::LightBlue,
        Color::Cyan,
        Color::Green,
        Color::Gray,
        Color::LightCyan,
        Color::LightGreen,
        Color::LightMagenta,
        Color::LightRed,
        Color::LightYellow,
        Color::White,
        Color::Indexed(242),
        Color::Rgb(85, 85, 255),
        Color::Rgb(103, 103, 103),
        Color::Rgb(116, 116, 116),
    ]
    .into_iter()
    .chain((0..16).map(Color::Indexed))
    {
        assert_eq!(
            selected_command_colours(fill),
            (Color::Rgb(229, 228, 226), Color::Rgb(102, 2, 60)),
            "{fill:?}"
        );
    }
}

#[test]
fn assistant_markdown_closes_unlabelled_fence_before_following_text() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering_tests::assistant_markdown_closes_unlabelled_fence_before_following_text",
    ) {
        return;
    }
    std::env::set_var("HERMES_TUI_STRICT_DEFAULT_LANGUAGE", "off");
    let theme = Theme::default_theme();
    let content = "```\nfixture text\n```\n   \n##\n<tool_use>\nReport complete";
    let lines = render_assistant_markdown_lines(
        content,
        &theme.resolved_styles(),
        &theme.colors.to_ratatui_colors(),
    );
    assert_eq!(
        lines.iter().map(Line::to_string).collect::<Vec<_>>(),
        [
            "    ┌─ code",
            "    │ fixture text",
            "    └─ end code",
            "",
            "    ##",
            "    Report complete",
        ]
    );
}

#[test]
fn a_frame_shows_a_waiting_approval_so_that_it_can_be_answered() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering_tests::a_frame_shows_a_waiting_approval_so_that_it_can_be_answered",
    ) {
        return;
    }
    let app = build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState::default();
    let (request, mut answered) = crate::app::ApprovalRequest::new(
        serde_json::json!({"command": "chmod 777 fixture"}),
        "/srv".to_string(),
    );
    state.approvals.push(request);
    let mut tab = tab_status::TabStatus::new(std::io::stdout(), |_| None);
    // No key counts until the prompt, and then the choice, has been shown.
    for code in [KeyCode::Tab, KeyCode::Enter] {
        draw_frame_now(&mut Tui::for_test(), &mut tab, &app, &mut state).unwrap();
        let read_at = Instant::now() + Duration::from_secs(1);
        let key = KeyEvent::new(code, crossterm::event::KeyModifiers::NONE);
        approval_prompt::intercept(TerminalEvent::Key(key), &mut state, read_at);
    }
    assert_eq!(answered.try_recv(), Ok(true));
}

#[test]
fn rendering_accepts_a_zero_width_or_height() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering_tests::rendering_accepts_a_zero_width_or_height",
    ) {
        return;
    }
    let app = build_test_app(&hermes_config::hermes_home());
    let theme = Theme::default_theme();
    let mut state = TuiState::default();
    for (width, height) in [(0, 20), (80, 0)] {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, &app, &mut state, &theme))
            .unwrap();
        assert!(terminal.backend().buffer().content().is_empty());
    }
}

#[test]
fn empty_conversation_renders_the_huguenot_cross_when_it_fits() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering_tests::empty_conversation_renders_the_huguenot_cross_when_it_fits",
    ) {
        return;
    }
    let app = build_test_app(&hermes_config::hermes_home());
    let theme = Theme::default_theme();
    let mut state = TuiState::default();
    for (width, height, expected_large, expected_compact) in [
        (100, 34, true, false),
        (80, 24, false, true),
        (80, 12, false, false),
        (20, 24, false, false),
    ] {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, &app, &mut state, &theme))
            .unwrap();
        let output: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        for line in [r">#######################<", r"`~-.__\#/__.-~'"] {
            assert_eq!(output.contains(line), expected_large, "{width}x{height}");
        }
        for line in [r">###############<", r"`~-.#.-~'"] {
            assert_eq!(output.contains(line), expected_compact, "{width}x{height}");
        }
    }
}

#[test]
fn compact_activity_status_survives_a_taller_viewport() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering_tests::compact_activity_status_survives_a_taller_viewport",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages = vec![hermes_core::Message::user(
        "Count the garden stock.\n".repeat(12),
    )];
    let theme = Theme::default_theme();
    let mut state = TuiState {
        activity_lane_open: true,
        activity_lane_mode: ActivityLaneMode::Cockpit,
        active_subagents_running: 3,
        auto_follow_transcript: false,
        background_jobs_running: 2,
        scroll_offset: 2,
        show_timestamps: true,
        view_density: ViewDensity::Compact,
        ..TuiState::default()
    };
    let width = 160;
    for (height, expected_offset) in [(12, 2), (32, 0)] {
        let backend = ratatui::backend::TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|frame| render(frame, &app, &mut state, &theme))
            .unwrap();
        let cells = terminal.backend().buffer().content();
        let status: String = cells[cells.len() - usize::from(width)..]
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(
            status.contains(" | compact | ts:on | lane:on (cockpit) | bg:2"),
            "{status}"
        );
        assert!(status.replace(' ', "").contains("⛓:3"), "{status}");
        assert_eq!(state.scroll_offset, expected_offset);
    }
}

#[test]
fn status_shows_cached_credits_when_the_activity_lane_is_closed() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering_tests::status_shows_cached_credits_when_the_activity_lane_is_closed",
    ) {
        return;
    }
    let app = build_test_app(&hermes_config::hermes_home());
    hermes_core::credits::capture_nous_credits_from_pairs([
        ("x-nous-credits-version", "1"),
        ("x-nous-credits-remaining-micros", "5000000"),
        ("x-nous-credits-subscription-micros", "5000000"),
        ("x-nous-credits-subscription-limit-micros", "10000000"),
        ("x-nous-credits-subscription-limit-usd", "10.00"),
        ("x-nous-credits-rollover-micros", "0"),
        ("x-nous-credits-purchased-micros", "0"),
        ("x-nous-credits-denominator-kind", "subscription_cap"),
        ("x-nous-credits-paid-access", "true"),
    ])
    .expect("capture fixture credits");
    let state = TuiState {
        activity_lane_open: false,
        ..TuiState::default()
    };
    let colors = Theme::default_theme().colors.to_ratatui_colors();
    let backend = ratatui::backend::TestBackend::new(160, 1);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| {
            let area = frame.area();
            render_status(frame, &app, &state, area, &colors);
        })
        .unwrap();
    let status: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(status.contains(" | lane:off"), "{status}");
    assert!(
        status.contains("credits: 50% used - run /usage"),
        "{status}"
    );
}

#[test]
fn composer_draft_restores_unsent_text_and_can_be_cleared() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering_tests::composer_draft_restores_unsent_text_and_can_be_cleared",
    ) {
        return;
    }
    let app = build_test_app(&hermes_config::hermes_home());
    let draft = "draft café";
    let mut state = TuiState {
        input: draft.to_string(),
        ..TuiState::default()
    };
    persist_tui_composer_draft(&app, &mut state);
    state.input.clear();
    assert!(restore_tui_composer_draft(&app, &mut state));
    assert_eq!(state.input, draft);
    assert_eq!(state.cursor_position, draft.len());
    assert_eq!(
        state.status_message,
        "Restored unsent composer draft for this session."
    );

    state.input.clear();
    persist_tui_composer_draft(&app, &mut state);
    assert!(!restore_tui_composer_draft(&app, &mut state));
    assert!(state.input.is_empty());
}

#[test]
fn composer_draft_keeps_input_and_store_when_saved_data_is_invalid() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering_tests::composer_draft_keeps_input_and_store_when_saved_data_is_invalid",
    ) {
        return;
    }
    let app = build_test_app(&hermes_config::hermes_home());
    let draft_path = app.state_root.join("composer-drafts.json");
    std::fs::create_dir_all(&app.state_root).unwrap();
    std::fs::write(&draft_path, "{").unwrap();
    let mut state = TuiState {
        input: "unsent text".to_string(),
        ..TuiState::default()
    };

    assert!(!restore_tui_composer_draft(&app, &mut state));
    assert_eq!(state.input, "unsent text");
    persist_tui_composer_draft(&app, &mut state);
    assert_eq!(std::fs::read_to_string(&draft_path).unwrap(), "{");
    persist_tui_composer_draft(&app, &mut TuiState::default());
    assert_eq!(std::fs::read_to_string(&draft_path).unwrap(), "{");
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
