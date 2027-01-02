// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::tui::tests::build_test_app;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

fn draw_with_theme(
    app: &App,
    state: &mut TuiState,
    theme: &Theme,
    width: u16,
    height: u16,
) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("test terminal");
    terminal
        .draw(|frame| render(frame, app, state, theme))
        .expect("draw frame");
    terminal.backend().buffer().clone()
}

fn assert_stream_parity(
    app: &App,
    state: &mut TuiState,
    theme: &Theme,
    width: u16,
    height: u16,
    ctx: &str,
) {
    let mut cold = TuiState {
        processing: state.processing,
        stream_buffer: state.stream_buffer.clone(),
        scroll_offset: state.scroll_offset,
        auto_follow_transcript: state.auto_follow_transcript,
        view_density: state.view_density,
        message_times: state.message_times.clone(),
        labels_day: state.labels_day,
        transcript_cache: TranscriptCache::default(),
        ..TuiState::default()
    };
    let cached_buf = draw_with_theme(app, state, theme, width, height);
    cold.message_times = state.message_times.clone();
    let cold_buf = draw_with_theme(app, &mut cold, theme, width, height);
    assert_eq!(cached_buf, cold_buf, "cell buffer mismatch at {ctx}");
    assert_eq!(
        state.transcript_cache.stream_lines, cold.transcript_cache.stream_lines,
        "stream_lines mismatch at {ctx}"
    );
}

#[test]
fn prose_400_lines_and_narrow_trim_notice_match_cold_render_bit_for_bit() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::transcript_lines::stream_incremental_tests::prose_400_lines_and_narrow_trim_notice_match_cold_render_bit_for_bit",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages.clear();
    app.ui_messages.clear();
    let theme = Theme::default_theme();
    let mut state = TuiState {
        processing: true,
        ..TuiState::default()
    };
    for idx in 0..200usize {
        state.stream_buffer.push_str(&format!(
            "Line {}: Explaining **architecture** `{idx}` and *inline* prose.\nLine {}: Plain ASCII words for frame {idx}.\n",
            idx * 2,
            idx * 2 + 1
        ));
        if idx % 20 == 0 || (68..=73).contains(&idx) || idx == 199 {
            assert_stream_parity(&app, &mut state, &theme, 120, 40, &format!("prose {idx}"));
            assert_eq!(
                state.transcript_cache.stream_render.mode,
                StreamCacheMode::Incremental,
                "prose chunk {idx} must stay incremental"
            );
        } else {
            let _ = draw_with_theme(&app, &mut state, &theme, 120, 40);
        }
    }
    assert_stream_parity(&app, &mut state, &theme, 34, 24, "narrow resize");
    state.stream_buffer.push_str("Partial tail without newline");
    assert_stream_parity(&app, &mut state, &theme, 34, 24, "narrow partial tail");
    state.stream_buffer.push('\n');
    assert_stream_parity(&app, &mut state, &theme, 34, 24, "narrow tail committed");
    let light = crate::theme::light_theme();
    assert_stream_parity(&app, &mut state, &light, 100, 32, "theme switch");
}

#[test]
fn code_800_lines_multilang_fences_and_closures_stay_incremental_and_exact() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::transcript_lines::stream_incremental_tests::code_800_lines_multilang_fences_and_closures_stay_incremental_and_exact",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages = vec![Message::user("Show Rust, TS, and Python code.")];
    let theme = Theme::default_theme();
    let mut state = TuiState {
        processing: true,
        ..TuiState::default()
    };
    for part in ["```", "rust", "\n"] {
        state.stream_buffer.push_str(part);
        assert_stream_parity(&app, &mut state, &theme, 120, 40, "fence open");
    }
    for n in 0..800usize {
        state.stream_buffer.push_str(&format!(
            "pub fn f_{n}(x: usize) -> usize {{ [1, 2].iter().filter(|a| **a > 0 || x == {n}).count() }}\n"
        ));
        if n % 200 == 199 || n == 3 {
            assert_stream_parity(&app, &mut state, &theme, 120, 40, &format!("rust {n}"));
            assert_eq!(
                state.transcript_cache.stream_render.mode,
                StreamCacheMode::Incremental
            );
        } else if n % 4 == 3 {
            let _ = draw_with_theme(&app, &mut state, &theme, 120, 40);
        }
    }
    for chunk in [
        "```",
        "\n\n~~~ts\n// comment\nconst msg = 'hi';\n~~~\n",
        "```python\n# py comment\ndef run(x):\n    return x + 1\n```\n",
    ] {
        state.stream_buffer.push_str(chunk);
        assert_stream_parity(&app, &mut state, &theme, 120, 40, "multi-lang fence");
        assert_eq!(
            state.transcript_cache.stream_render.mode,
            StreamCacheMode::Incremental
        );
    }
}

#[test]
fn tables_fall_back_and_recover_identically_across_turns() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::transcript_lines::stream_incremental_tests::tables_fall_back_and_recover_identically_across_turns",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages.clear();
    app.ui_messages.clear();
    let theme = Theme::default_theme();
    let mut state = TuiState {
        processing: true,
        ..TuiState::default()
    };
    state.stream_buffer.push_str("Intro line\n");
    assert_stream_parity(&app, &mut state, &theme, 100, 30, "before table");
    assert_eq!(
        state.transcript_cache.stream_render.mode,
        StreamCacheMode::Incremental
    );
    for ch in "| Col | Val |\n| --- | ---: |\n| A | $42 |\n".chars() {
        state.stream_buffer.push(ch);
        assert_stream_parity(&app, &mut state, &theme, 100, 30, "table char");
    }
    assert_eq!(
        state.transcript_cache.stream_render.mode,
        StreamCacheMode::FullFallback
    );
    state.stream_buffer = "Header\n| X | Y |\n|---|---|\n".into();
    assert_stream_parity(&app, &mut state, &theme, 100, 30, "committed table");
    state.stream_buffer.clear();
    assert_stream_parity(&app, &mut state, &theme, 100, 30, "cleared");
    state.stream_buffer = "Fresh turn\nsecond line".into();
    assert_stream_parity(&app, &mut state, &theme, 100, 30, "recovered");
    assert_eq!(
        state.transcript_cache.stream_render.mode,
        StreamCacheMode::Incremental
    );
}

#[test]
fn ansi_and_prefix_edits_fall_back_identically() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::transcript_lines::stream_incremental_tests::ansi_and_prefix_edits_fall_back_identically",
    ) {
        return;
    }
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages.clear();
    let theme = Theme::default_theme();
    let mut state = TuiState {
        processing: true,
        stream_buffer: "Fresh turn\nsecond line".into(),
        ..TuiState::default()
    };
    assert_stream_parity(&app, &mut state, &theme, 100, 30, "initial");
    state.stream_buffer = "Other turn\nsecond line".into();
    assert_stream_parity(&app, &mut state, &theme, 100, 30, "prefix edited");
    for payload in [
        "ok\n\x1b[31mred\x1b[0m\n",
        "ok\n\u{9b}32mgreen\n",
        "\x1b_one\ntwo\x1b\\three",
    ] {
        state.stream_buffer.clear();
        let _ = draw_with_theme(&app, &mut state, &theme, 100, 30);
        state.stream_buffer = payload.into();
        assert_stream_parity(&app, &mut state, &theme, 100, 30, "ansi fallback");
        assert_eq!(
            state.transcript_cache.stream_render.mode,
            StreamCacheMode::FullFallback
        );
    }
}

#[test]
fn scaffold_non_monotonic_trim_crlf_unicode_and_strict_gate_match_cold_render() {
    if !crate::isolated_test_profile::enter(
        "tui::rendering::transcript_lines::stream_incremental_tests::scaffold_non_monotonic_trim_crlf_unicode_and_strict_gate_match_cold_render",
    ) {
        return;
    }
    let _guard = crate::test_env_lock::lock();
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages.clear();
    let theme = Theme::default_theme();
    let mut state = TuiState {
        processing: true,
        ..TuiState::default()
    };
    for idx in 0..140usize {
        state.stream_buffer.push_str(&format!("row {idx}\n"));
    }
    state.stream_buffer.push_str("<tool_");
    assert_stream_parity(&app, &mut state, &theme, 100, 32, "141 partial");
    state.stream_buffer.push_str("use>");
    assert_stream_parity(&app, &mut state, &theme, 100, 32, "non-monotonic hide");

    state.stream_buffer.clear();
    let _ = draw_with_theme(&app, &mut state, &theme, 100, 32);
    for chunk in [
        "First\r",
        "\nCafé © 日本語 🚀\n",
        "   \n##\n>\n",
        "to=functions.memory secret\n",
        "\x01->functions.hidden\n",
        "لا يمكن تحديد\n",
        "to=tools.pending",
    ] {
        state.stream_buffer.push_str(chunk);
        assert_stream_parity(&app, &mut state, &theme, 80, 30, "crlf unicode scaffold");
    }

    std::env::set_var("HERMES_TUI_STRICT_DEFAULT_LANGUAGE", "true");
    state.stream_buffer.clear();
    let _ = draw_with_theme(&app, &mut state, &theme, 80, 30);
    for chunk in ["```\ncode\n```\n", "regular\n", "---"] {
        state.stream_buffer.push_str(chunk);
        assert_stream_parity(&app, &mut state, &theme, 80, 30, "strict gate stream");
    }
    std::env::remove_var("HERMES_TUI_STRICT_DEFAULT_LANGUAGE");
}

#[test]
fn scaffold_prefilter_and_address_triggers_are_exact() {
    for line in [
        "  ->functions.run",
        "<tool_use id=1",
        "</tool_use>",
        "<assistant(x)",
        "</assistant(x)",
        "prefix <NAME>foo</NAME>",
        "esc &LT;tool_call>",
        "json \\u003cTOOL_USE>",
        "call TO=TOOLS.run",
        "res INVOKE_RESULT ok",
        "res invokn_result ok",
    ] {
        assert!(looks_like_internal_scaffold_line(line), "match: {line}");
    }
    for line in [
        "plain prose line",
        "Vec<usize> and &str and C:\\path",
        "a=1 and foo=bar",
        "a_b and abcdef_gh",
    ] {
        assert!(!looks_like_internal_scaffold_line(line), "no match: {line}");
    }
    assert!(names_address("visit WWW.example.com"));
    assert!(names_address("https://example.com"));
    assert!(!names_address("plain text ww."));
    assert!(has_inline_markdown_trigger("http://a.example"));
    assert!(has_inline_markdown_trigger("see WWW.a.example"));
    assert!(has_inline_markdown_trigger("café"));
    assert!(!has_inline_markdown_trigger("Plain ASCII 123: ok, ww."));
    let addr: String = inline_markdown_chars("(://a.example)", Style::default(), Style::default())
        .into_iter()
        .map(|(ch, _)| ch)
        .collect();
    assert_eq!(addr, "(://a.example)");
}

#[test]
fn code_tokens_and_wrap_fast_path_are_exact() {
    let colors = Theme::default_theme().colors.to_ratatui_colors();
    assert!(keyword_set_for_lang("very-long-unknown-language").is_empty());
    assert_eq!(
        render_highlighted_code_line("x", "very-long-unknown-language", &colors).to_string(),
        "    │ x"
    );
    let long_spaces = " ".repeat(40);
    let sample = format!("SELECT x, 7, 42,\t\x01{long_spaces}β\u{00a0}'open");
    let highlighted = render_highlighted_code_line(&sample, "SQL", &colors);
    assert_eq!(highlighted.to_string(), format!("    │ {sample}"));

    for prefix in ["    ", "    │ ", "    • ", "    ▎ "] {
        let line = Line::from(vec![Span::raw(prefix), Span::raw("short ascii")]);
        assert_eq!(wrap_line(line.clone(), 40), vec![line]);
    }
    let non_ascii = Line::from(vec![Span::raw("    "), Span::raw("日本語")]);
    assert_eq!(wrap_line(non_ascii.clone(), 40), vec![non_ascii]);
}
