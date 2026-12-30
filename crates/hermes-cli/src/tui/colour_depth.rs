// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Keeps skins to 256 colours in a terminal that lacks 24-bit colour, which could show others.

use ratatui::buffer::Buffer;
use ratatui::style::Color;

use super::*;

/// Draws the interface with any waiting approval over it, in colours that the terminal can show.
pub(super) fn draw_screen(
    frame: &mut Frame,
    app: &App,
    state: &mut TuiState,
    theme: &Theme,
    env: impl Fn(&str) -> Option<String>,
) {
    render(frame, app, state, theme);
    approval_prompt::render(frame, state, theme);
    if !shows_truecolor(env) {
        lower(frame.buffer_mut());
    }
}

/// Whether the terminal shows 24-bit colour. `HERMES_TUI_TRUECOLOR` corrects a wrong answer, and
/// what the terminal says in `COLORTERM` comes before a guess.
fn shows_truecolor(env: impl Fn(&str) -> Option<String>) -> bool {
    let value = |key: &str| env(key).unwrap_or_default().trim().to_ascii_lowercase();
    match value("HERMES_TUI_TRUECOLOR").as_str() {
        "1" | "true" | "yes" | "on" => return true,
        "0" | "false" | "no" | "off" => return false,
        _ => {}
    }
    let colorterm = value("COLORTERM");
    if !colorterm.is_empty() {
        return matches!(colorterm.as_str(), "truecolor" | "24bit");
    }
    // tmux passes 24-bit colour on only when it is set up to.
    if !value("TMUX").is_empty() {
        return false;
    }
    let term = value("TERM");
    // Windows consoles show it and seldom say so.
    cfg!(windows)
        || matches!(
            value("TERM_PROGRAM").as_str(),
            "vscode" | "iterm.app" | "wezterm" | "ghostty"
        )
        || ["kitty", "ghostty", "alacritty", "direct"]
            .iter()
            .any(|name| term.contains(name))
}

/// Replaces each 24-bit colour by a near one of the terminal's 256.
fn lower(buffer: &mut Buffer) {
    for cell in &mut buffer.content {
        for colour in [&mut cell.fg, &mut cell.bg] {
            if let Color::Rgb(r, g, b) = *colour {
                *colour = Color::Indexed(nearest(r, g, b));
            }
        }
    }
}

/// The palette slot for a colour: the grey ramp for near greys, else the 6x6x6 cube. The TypeScript
/// interface picks the same ones.
fn nearest(r: u8, g: u8, b: u8) -> u8 {
    let [red, green, blue] = [r, g, b].map(|channel| f64::from(channel) / 255.0);
    let max = red.max(green).max(blue);
    let min = red.min(green).min(blue);
    let sum = max + min;
    // The HSL saturation is the left side divided by the right side's `min`.
    if max - min <= 0.15 * sum.min(2.0 - sum) {
        return match (sum / 2.0 * 25.0).round() as u8 {
            0 => 16,
            25 => 231,
            grey => 231 + grey,
        };
    }
    // The cube's steps are 0, 95, 135, 175, 215 and 255.
    let step = |channel: u8| {
        let channel = f64::from(channel);
        ((channel / 95.0).min(1.0) + ((channel - 95.0) / 40.0).max(0.0)).round() as u8
    };
    16 + 36 * step(r) + 6 * step(g) + step(b)
}

#[cfg(test)]
#[path = "tests/colour_depth_contract.rs"]
mod tests;
