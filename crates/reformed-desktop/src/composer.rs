//! Docked autosizing 1-6 visual-row chat composer (Desktop D3c).
//!
//! Enforces the exact keyboard and IME submission contract:
//! - Plain `Enter` (`Modifiers::NONE`) submits once and consumes that event.
//! - `Shift+Enter` inserts a newline.
//! - `Ctrl`/`Alt`/`Command` + `Enter` does not submit.
//! - `Enter` during or committing IME composition does not submit.
//! - Empty or whitespace-only input does not submit.
//! - Visual height grows across wrapped lines from 1 to 6 rows and scrolls
//!   internally beyond 6 visual rows.

use eframe::egui::{self, Event, Key, Modifiers, TextStyle, Ui};

use crate::palette;

/// Minimum visible composer rows.
pub const MIN_COMPOSER_ROWS: usize = 1;
/// Maximum visible composer rows before internal vertical scrolling takes over.
pub const MAX_COMPOSER_ROWS: usize = 6;

/// Measures wrapped visual rows for `text` at `wrap_width`, always returning at least 1.
pub fn visual_row_count(ui: &Ui, text: &str, wrap_width: f32) -> usize {
    if text.is_empty() {
        return MIN_COMPOSER_ROWS;
    }
    let font_id = TextStyle::Body.resolve(ui.style());
    let width = wrap_width.max(40.0);
    let colour = ui.visuals().text_color();
    let galley = ui.fonts_mut(|fonts| fonts.layout(text.to_owned(), font_id, colour, width));
    galley.rows.len().max(MIN_COMPOSER_ROWS)
}

/// Clamps measured visual rows to the 1-6 row composer envelope.
pub fn clamped_composer_rows(visual_rows: usize) -> usize {
    visual_rows.clamp(MIN_COMPOSER_ROWS, MAX_COMPOSER_ROWS)
}

/// Renders the docked autosizing composer and returns `Some(text)` when submitted.
pub fn show_composer(
    ui: &mut Ui,
    draft: &mut String,
    focused: &mut bool,
    ime_composing: bool,
    ime_active_this_frame: bool,
    chat_ready: bool,
) -> Option<String> {
    show_composer_with_controls(
        ui,
        draft,
        focused,
        ime_composing,
        ime_active_this_frame,
        chat_ready,
        |_| {},
    )
}

/// Renders the docked autosizing composer with inline action-row controls beside `Send`,
/// keeping total vertical height within the constrained viewport envelope.
pub fn show_composer_with_controls(
    ui: &mut Ui,
    draft: &mut String,
    focused: &mut bool,
    ime_composing: bool,
    ime_active_this_frame: bool,
    chat_ready: bool,
    controls: impl FnOnce(&mut Ui),
) -> Option<String> {
    let will_have_text = !draft.trim().is_empty() || frame_has_nonempty_text(ui);
    let enter_sends = *focused
        && !ime_composing
        && !ime_active_this_frame
        && chat_ready
        && will_have_text
        && consume_plain_enter(ui);

    let wrap_width = (ui.available_width() - 16.0).max(40.0);
    let visual_rows = visual_row_count(ui, draft, wrap_width);
    let visible_rows = clamped_composer_rows(visual_rows);
    let row_height = ui.text_style_height(&TextStyle::Body);
    let max_scroll_height = row_height * (MAX_COMPOSER_ROWS as f32) + 6.0;

    let label = ui.label("Message");
    let response = egui::ScrollArea::vertical()
        .id_salt("composer_scroll")
        .max_height(max_scroll_height)
        .show(ui, |ui| {
            let mut editor = egui::TextEdit::multiline(draft)
                .desired_rows(visible_rows)
                .desired_width(f32::INFINITY)
                .hint_text("Type a message... (Enter to send, Shift+Enter for newline)");
            if !ui.is_enabled() {
                let roles = if ui.visuals().dark_mode {
                    palette::DARK
                } else {
                    palette::LIGHT
                };
                editor = editor
                    .background_color(roles.neutral_fill)
                    .text_color(roles.neutral_text);
            }
            ui.add(editor).labelled_by(label.id)
        })
        .inner;
    *focused = response.has_focus();

    let can_send = chat_ready && !draft.trim().is_empty();
    let mut send_clicked = false;
    ui.horizontal_wrapped(|ui| {
        send_clicked = palette::button(ui, can_send, "Send").clicked();
        controls(ui);
    });

    if (enter_sends || send_clicked) && can_send {
        Some(draft.clone())
    } else {
        None
    }
}

fn frame_has_nonempty_text(ui: &Ui) -> bool {
    ui.input(|input| {
        input
            .events
            .iter()
            .any(|e| matches!(e, Event::Text(text) if !text.trim().is_empty()))
    })
}

fn consume_plain_enter(ui: &mut Ui) -> bool {
    ui.input_mut(|i| {
        let pos = i.events.iter().position(|e| {
            matches!(
                e,
                Event::Key {
                    key: Key::Enter,
                    pressed: true,
                    modifiers,
                    ..
                } if *modifiers == Modifiers::NONE
            )
        });
        if let Some(pos) = pos {
            i.events.remove(pos);
            true
        } else {
            false
        }
    })
}
