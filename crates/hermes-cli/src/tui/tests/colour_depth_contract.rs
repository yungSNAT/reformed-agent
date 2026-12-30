// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use crate::tui::tests::build_test_app;

#[test]
fn a_colour_goes_to_the_grey_ramp_or_the_cube() {
    for (rgb, slot) in [
        ((0xff, 0xd7, 0x00), 220),
        ((0xff, 0xbf, 0x00), 214),
        ((0xcd, 0x7f, 0x32), 173),
        ((0xb8, 0x86, 0x0b), 136),
        ((0xff, 0xf8, 0xdc), 230),
        ((0x00, 0x00, 0x00), 16),
        ((0xff, 0xff, 0xff), 231),
        ((0x80, 0x80, 0x80), 244),
        // Barely tinted on a dark and on a light ground.
        ((0x2a, 0x27, 0x27), 235),
        ((0xe5, 0xe4, 0xe2), 253),
        ((0x40, 0x28, 0x28), 52),
        ((0x66, 0x02, 0x3c), 53),
        ((0x00, 0x5e, 0xb8), 25),
    ] {
        assert_eq!(nearest(rgb.0, rgb.1, rgb.2), slot, "{rgb:?}");
    }
}

#[test]
fn only_24_bit_colours_are_replaced() {
    let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
    buffer.content[0].fg = Color::Rgb(0xff, 0xd7, 0x00);
    buffer.content[0].bg = Color::Rgb(0, 0, 0);
    buffer.content[1].fg = Color::Red;
    buffer.content[1].bg = Color::Indexed(7);
    lower(&mut buffer);
    let colours = |cell: usize| (buffer.content[cell].fg, buffer.content[cell].bg);
    assert_eq!(colours(0), (Color::Indexed(220), Color::Indexed(16)));
    assert_eq!(colours(1), (Color::Red, Color::Indexed(7)));
}

fn shows(vars: &[(&str, &str)]) -> bool {
    shows_truecolor(|key| {
        let found = vars.iter().find(|(name, _)| *name == key);
        found.map(|(_, value)| value.to_string())
    })
}

#[test]
fn the_users_choice_comes_before_the_terminals_and_both_before_a_guess() {
    assert_eq!(shows(&[]), cfg!(windows));
    assert_eq!(shows(&[("TERM", "xterm-256color")]), cfg!(windows));
    let apple = ("TERM_PROGRAM", "Apple_Terminal");
    assert_eq!(shows(&[apple]), cfg!(windows));
    for known in [
        ("TERM_PROGRAM", "vscode"),
        ("TERM_PROGRAM", "iTerm.app"),
        ("TERM_PROGRAM", "WezTerm"),
        ("TERM_PROGRAM", "ghostty"),
        ("TERM", "xterm-kitty"),
        ("TERM", "xterm-ghostty"),
        ("TERM", "alacritty"),
        ("TERM", "xterm-direct"),
    ] {
        assert!(shows(&[known]), "{known:?}");
        assert!(shows(&[known, ("TMUX", ""), ("COLORTERM", "")]));
        assert!(!shows(&[known, ("TMUX", "/tmp/tmux-1/default")]));
        assert!(!shows(&[known, ("COLORTERM", "yes")]));
    }

    let tmux = ("TMUX", "/tmp/tmux-1/default");
    for says_so in ["truecolor", " 24BIT "] {
        assert!(shows(&[("COLORTERM", says_so), tmux]), "{says_so}");
    }
    let says_so = ("COLORTERM", "truecolor");
    for off in ["0", "false", "No", " off "] {
        assert!(!shows(&[says_so, ("HERMES_TUI_TRUECOLOR", off)]), "{off}");
    }
    for on in ["1", " TRUE ", "yes", "on"] {
        assert!(shows(&[tmux, ("HERMES_TUI_TRUECOLOR", on)]), "{on}");
    }
    assert!(shows(&[says_so, ("HERMES_TUI_TRUECOLOR", "auto")]));
}

#[test]
fn a_whole_screen_with_an_approval_keeps_to_256_colours_only_where_it_must() {
    if !crate::isolated_test_profile::enter(
        "tui::colour_depth::tests::a_whole_screen_with_an_approval_keeps_to_256_colours_only_where_it_must",
    ) {
        return;
    }
    let app = build_test_app(&hermes_config::hermes_home());
    let mut state = TuiState::default();
    let params = serde_json::json!({"command": "chmod 777 fixture"});
    let (request, _answered) = crate::app::ApprovalRequest::new(params, "/srv".to_string());
    state.approvals.push(request);
    for (choice, rgb) in [("1", true), ("0", false)] {
        let backend = ratatui::backend::TestBackend::new(100, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        let env = |key: &str| (key == "HERMES_TUI_TRUECOLOR").then(|| choice.to_string());
        let theme = Theme::default_theme();
        terminal
            .draw(|frame| draw_screen(frame, &app, &mut state, &theme, env))
            .unwrap();
        let cells = terminal.backend().buffer().content();
        let shown: String = cells.iter().map(|cell| cell.symbol()).collect();
        assert!(shown.contains("Allow this command?"), "{shown}");
        let mut colours = cells.iter().flat_map(|cell| [cell.fg, cell.bg]);
        assert_eq!(colours.any(|colour| matches!(colour, Color::Rgb(..))), rgb);
    }
}

/// The colour that terminals give a slot from 16 up.
fn slot_rgb(slot: u8) -> Color {
    if slot >= 232 {
        let grey = 8 + 10 * (slot - 232);
        return Color::Rgb(grey, grey, grey);
    }
    let level = |step: u8| [0, 95, 135, 175, 215, 255][usize::from(step % 6)];
    let cube = slot - 16;
    Color::Rgb(level(cube / 36), level(cube / 6), level(cube))
}

fn luminance(colour: Color) -> f64 {
    let Color::Rgb(r, g, b) = colour else {
        panic!("built-in skins use 24-bit colours only: {colour:?}");
    };
    let [r, g, b] = [r, g, b].map(|channel| (f64::from(channel) / 255.0).powf(2.2));
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn contrast(text: Color, ground: Color) -> f64 {
    let [text, ground] = [text, ground].map(luminance);
    (text.max(ground) + 0.05) / (text.min(ground) + 0.05)
}

#[test]
fn every_built_in_skin_stays_readable_in_256_colours() {
    let lowered = |colour: Color| {
        let Color::Rgb(r, g, b) = colour else {
            panic!("built-in skins use 24-bit colours only: {colour:?}");
        };
        slot_rgb(nearest(r, g, b))
    };
    for (name, _) in crate::skin_engine::BUILTIN_SKINS {
        let theme = crate::skin_engine::resolve_theme(name);
        let colors = theme.colors.to_ratatui_colors();
        let mut pairs = vec![
            (colors.foreground, colors.background),
            (colors.status_bar_text, colors.background),
            (colors.status_bar_dim, colors.background),
            (colors.status_bar_text, colors.status_bar_bg),
            (colors.status_bar_dim, colors.status_bar_bg),
            (colors.status_bar_strong, colors.status_bar_bg),
        ];
        let styles = theme.resolved_styles();
        for style in [
            styles.tool_call,
            styles.assistant_label,
            colors.selection_style(),
        ] {
            let ground = style.bg.unwrap_or(colors.background);
            pairs.extend(style.fg.map(|text| (text, ground)));
        }
        for (text, ground) in pairs {
            let now = contrast(lowered(text), lowered(ground));
            assert!(now >= 4.5, "{name}: {text:?} on {ground:?} is {now:.2}");
        }
    }
}
