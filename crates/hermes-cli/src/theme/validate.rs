// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Refuses a custom theme with a colour the terminal does not know.

use super::{Theme, ThemeColors, ThemeError, ThemeStyles};

impl Theme {
    pub(super) fn check_colors(&self) -> Result<(), ThemeError> {
        // Destructured in full, so a new colour field cannot be missed here.
        let ThemeColors {
            primary,
            secondary,
            accent,
            background,
            foreground,
            error,
            warning,
            success,
            status_bar_bg,
            status_bar_text,
            status_bar_strong,
            status_bar_dim,
            status_bar_good,
            status_bar_warn,
            status_bar_bad,
            status_bar_critical,
        } = &self.colors;
        let ThemeStyles {
            user_input,
            assistant_response,
            assistant_label_bg,
            system_message,
            tool_call,
            tool_result,
            error: error_style,
        } = &self.styles;

        let required = [
            primary, secondary, accent, background, foreground, error, warning, success,
        ];
        let optional = [
            status_bar_bg,
            status_bar_text,
            status_bar_strong,
            status_bar_dim,
            status_bar_good,
            status_bar_warn,
            status_bar_bad,
            status_bar_critical,
            assistant_label_bg,
        ];
        let styles = [
            user_input,
            assistant_response,
            system_message,
            tool_call,
            tool_result,
            error_style,
        ];
        let unknown = required
            .into_iter()
            .chain(optional.into_iter().flatten())
            .chain(styles.into_iter().flat_map(|s| [&s.fg, &s.bg]).flatten())
            .find(|color| ThemeColors::known_color(color).is_none());
        match unknown {
            Some(color) => Err(ThemeError::Validation(format!("unknown colour {color:?}"))),
            None => Ok(()),
        }
    }
}
