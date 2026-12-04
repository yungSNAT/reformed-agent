//! WCAG 2 contrast for every colour pair the palette promises and every pair
//! the themes draw: 4.5:1 for text, 3:1 for strokes and fills that are not text.

use eframe::egui::{Color32, Stroke, Theme};
use reformed_desktop::palette::{self, Roles};

const TEXT: f64 = 4.5;
const NON_TEXT: f64 = 3.0;

fn channel(value: u8) -> f64 {
    let c = f64::from(value) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(colour: Color32) -> f64 {
    0.2126 * channel(colour.r()) + 0.7152 * channel(colour.g()) + 0.0722 * channel(colour.b())
}

fn contrast(a: Color32, b: Color32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn assert_pair(name: &str, fg: Color32, bg: Color32, minimum: f64) {
    let ratio = contrast(fg, bg);
    assert!(
        ratio >= minimum,
        "{name}: {fg:?} on {bg:?} is {ratio:.2}:1, under {minimum}:1"
    );
}

#[test]
fn contrast_formula_matches_wcag() {
    assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 1e-9);
    assert!((contrast(palette::PLATINUM, palette::BLACK) - 16.53).abs() < 0.01);
}

#[test]
fn every_palette_pair_meets_its_minimum() {
    for (theme, roles) in [("dark", palette::DARK), ("light", palette::LIGHT)] {
        let Roles {
            canvas,
            text,
            frame,
            connector,
            neutral_fill,
            neutral_text,
        } = roles;
        assert_pair(&format!("{theme} body text"), text, canvas, TEXT);
        assert_pair(
            &format!("{theme} disabled text"),
            neutral_text,
            neutral_fill,
            TEXT,
        );
        assert_pair(&format!("{theme} frame"), frame, canvas, NON_TEXT);
        assert_pair(&format!("{theme} connector"), connector, canvas, NON_TEXT);
        assert_pair(
            &format!("{theme} decision border"),
            palette::DECISION_RED,
            canvas,
            NON_TEXT,
        );
    }
    for (name, fill) in [
        ("our components", palette::TYRIAN_PURPLE),
        ("model provider", palette::ST_PATRICKS_BLUE),
        ("emphasis", palette::CRIMSON),
        ("passed", palette::RHODESIAN_GREEN),
    ] {
        assert_pair(name, palette::PLATINUM, fill, TEXT);
    }
    assert_pair(
        "light primary fill",
        palette::TYRIAN_PURPLE,
        palette::LIGHT.canvas,
        NON_TEXT,
    );
}

#[test]
fn every_drawn_pair_meets_its_minimum() {
    for theme in [Theme::Dark, Theme::Light] {
        let visuals = palette::visuals(theme);
        let canvas = visuals.panel_fill;
        let widgets = &visuals.widgets;
        assert_pair(
            &format!("{theme:?} label"),
            widgets.noninteractive.fg_stroke.color,
            canvas,
            TEXT,
        );
        assert_pair(
            &format!("{theme:?} separator"),
            widgets.noninteractive.bg_stroke.color,
            canvas,
            NON_TEXT,
        );
        assert_pair(
            &format!("{theme:?} window frame"),
            visuals.window_stroke.color,
            visuals.window_fill,
            NON_TEXT,
        );
        for (state, style) in [
            ("inactive", widgets.inactive),
            ("hovered", widgets.hovered),
            ("focused or pressed", widgets.active),
        ] {
            let name = format!("{theme:?} {state} button");
            assert_pair(&name, style.fg_stroke.color, style.weak_bg_fill, TEXT);
            assert_pair(&name, style.fg_stroke.color, style.bg_fill, TEXT);
            assert_pair(&name, style.bg_stroke.color, canvas, NON_TEXT);
        }
    }
}

#[test]
fn themes_use_their_own_canvas_and_text() {
    for (theme, roles) in [(Theme::Dark, palette::DARK), (Theme::Light, palette::LIGHT)] {
        let visuals = palette::visuals(theme);
        assert_eq!(visuals.dark_mode, theme == Theme::Dark);
        assert_eq!(visuals.panel_fill, roles.canvas);
        assert_eq!(visuals.widgets.noninteractive.fg_stroke.color, roles.text);
    }
}

#[test]
fn keyboard_focus_draws_a_two_pixel_frame() {
    for theme in [Theme::Dark, Theme::Light] {
        let active = palette::visuals(theme).widgets.active;
        assert_eq!(active.bg_stroke, Stroke::new(2.0, palette::DARK_GOLD));
    }
}
