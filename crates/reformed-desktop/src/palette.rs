//! Every colour the app draws, named by role. The values come from the
//! project's palette. Focus uses a 2-pixel frame that stands 2 pixels off
//! the widget. Text selection shares its text colour with the focus stroke.

use eframe::egui::{
    epaint::Shadow, Button, Color32, Response, RichText, Stroke, Theme, Ui, Visuals,
};

pub const BLACK: Color32 = Color32::from_rgb(0x00, 0x00, 0x00);
pub const PLATINUM: Color32 = Color32::from_rgb(0xE5, 0xE4, 0xE2);
/// Panel and card frames, and the keyboard focus ring.
pub const DARK_GOLD: Color32 = Color32::from_rgb(0x9B, 0x77, 0x35);
/// Our own components: primary buttons and the user's messages.
pub const TYRIAN_PURPLE: Color32 = Color32::from_rgb(0x66, 0x02, 0x3C);
/// Replies from an outside source, the model provider.
pub const NHS_BLUE: Color32 = Color32::from_rgb(0x00, 0x5E, 0xB8);
/// Approval card border. Strokes only, never text.
pub const DECISION_RED: Color32 = Color32::from_rgb(0xE7, 0x16, 0x2F);
/// Approval heading band and the emphasis on 'Deny'.
pub const CRIMSON: Color32 = Color32::from_rgb(0x99, 0x00, 0x24);
/// Approved commands and completed tools.
pub const RHODESIAN_GREEN: Color32 = Color32::from_rgb(0x0F, 0x4B, 0x32);
/// Disabled controls and archived sessions: fill and text.
pub const ONYX: Color32 = Color32::from_rgb(0x2A, 0x27, 0x27);
pub const NEUTRAL_BORDER: Color32 = Color32::from_rgb(0x5B, 0x5B, 0x63);
pub const NEUTRAL_TEXT: Color32 = Color32::from_rgb(0xA8, 0xA8, 0xB4);
/// Separators and connectors on the dark theme only: on platinum it fails.
pub const BRIGHT_GOLD: Color32 = Color32::from_rgb(0xFF, 0xD3, 0x2A);

/// The roles whose colour depends on the theme.
#[derive(Clone, Copy, Debug)]
pub struct Roles {
    pub canvas: Color32,
    pub text: Color32,
    pub frame: Color32,
    pub connector: Color32,
    pub neutral_fill: Color32,
    pub neutral_text: Color32,
}

pub const DARK: Roles = Roles {
    canvas: BLACK,
    text: PLATINUM,
    frame: DARK_GOLD,
    connector: BRIGHT_GOLD,
    neutral_fill: ONYX,
    neutral_text: NEUTRAL_TEXT,
};

pub const LIGHT: Roles = Roles {
    canvas: PLATINUM,
    text: BLACK,
    frame: DARK_GOLD,
    connector: DARK_GOLD,
    neutral_fill: NEUTRAL_TEXT,
    neutral_text: ONYX,
};

/// egui's visuals for `theme`, recoloured from the roles above.
pub fn visuals(theme: Theme) -> Visuals {
    let (mut visuals, roles) = match theme {
        Theme::Dark => (Visuals::dark(), DARK),
        Theme::Light => (Visuals::light(), LIGHT),
    };
    visuals.panel_fill = roles.canvas;
    visuals.window_fill = roles.canvas;
    visuals.window_stroke = Stroke::new(1.0, roles.frame);
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;
    visuals.window_highlight_topmost = false;
    visuals.disabled_alpha = 1.0;
    visuals.faint_bg_color = roles.neutral_fill;
    visuals.extreme_bg_color = roles.canvas;
    visuals.weak_text_color = Some(roles.neutral_text);
    visuals.hyperlink_color = if visuals.dark_mode {
        PLATINUM
    } else {
        NHS_BLUE
    };
    visuals.warn_fg_color = if visuals.dark_mode { PLATINUM } else { CRIMSON };
    visuals.error_fg_color = visuals.warn_fg_color;
    visuals.code.bg_color = roles.neutral_fill;
    visuals.code.text_color = Some(roles.neutral_text);
    visuals.code.stroke = Stroke::new(1.0, roles.neutral_text);
    // egui also uses this stroke around a focused text field. It must be
    // legible on both the selected text background and the unselected field.
    visuals.selection.bg_fill = if visuals.dark_mode {
        NEUTRAL_BORDER
    } else {
        DARK_GOLD
    };
    visuals.selection.stroke = Stroke::new(2.0, roles.text);
    visuals.text_cursor.stroke.color = roles.text;
    visuals.ime_composition.active_underline_stroke.color = roles.text;
    visuals.ime_composition.inactive_underline_stroke.color = roles.frame;

    style_widgets(&mut visuals, roles);
    visuals
}

fn style_widgets(visuals: &mut Visuals, roles: Roles) {
    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = roles.canvas;
    widgets.noninteractive.weak_bg_fill = roles.canvas;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0, roles.connector);
    // Text is the theme's text colour in every state, so strong text is
    // readable on the canvas. Buttons supply their own text and fill.
    for (style, stroke, expansion) in [
        (&mut widgets.inactive, Stroke::new(1.0, roles.frame), 0.0),
        // Hover and focus differ from idle on both themes without a new
        // colour: hover stands 1 pixel off the widget, focus 2 and thicker.
        (&mut widgets.hovered, Stroke::new(1.0, roles.connector), 1.0),
        (&mut widgets.active, Stroke::new(2.0, roles.frame), 2.0),
        (&mut widgets.open, Stroke::new(2.0, roles.frame), 2.0),
    ] {
        style.bg_fill = roles.canvas;
        style.weak_bg_fill = roles.canvas;
        style.bg_stroke = stroke;
        style.expansion = expansion;
    }
    for style in [
        &mut widgets.noninteractive,
        &mut widgets.inactive,
        &mut widgets.hovered,
        &mut widgets.active,
        &mut widgets.open,
    ] {
        style.fg_stroke.color = roles.text;
    }
}

/// Keep disabled controls distinct without blending colours into the canvas.
pub(crate) fn button(ui: &mut Ui, enabled: bool, label: impl Into<String>) -> Response {
    let label = RichText::new(label.into());
    let button = if enabled && ui.is_enabled() {
        Button::new(label.color(PLATINUM)).fill(TYRIAN_PURPLE)
    } else {
        let roles = if ui.visuals().dark_mode { DARK } else { LIGHT };
        Button::new(label.color(roles.neutral_text))
            .fill(roles.neutral_fill)
            .stroke(Stroke::new(1.0, roles.neutral_text))
    };
    ui.add_enabled(enabled, button)
}

/// Secondary actions keep the canvas fill when enabled.
pub(crate) fn secondary(ui: &mut Ui, enabled: bool, label: &str) -> Response {
    if enabled && ui.is_enabled() {
        ui.button(label)
    } else {
        button(ui, false, label)
    }
}
