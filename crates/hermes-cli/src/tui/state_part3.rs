// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use unicode_segmentation::UnicodeSegmentation;

use super::*;

impl TuiState {
    #[cfg(test)]
    pub(super) fn update_completions(&mut self) {
        self.refresh_completions();
    }

    pub(super) fn refresh_completions(&mut self) {
        self.refresh_completions_for_app(None);
    }

    /// Update auto-completion suggestions based on current input. Only a slash command has any.
    pub(super) fn refresh_completions_for_app(&mut self, app: Option<&App>) {
        self.completions = match app {
            Some(app) => commands::autocomplete_contextual_for_app(&self.input, app),
            None => commands::autocomplete_contextual(&self.input),
        };
        self.completion_index = None;
    }

    pub(super) fn clamp_char_boundary(input: &str, cursor_byte: usize) -> usize {
        let mut clamped = cursor_byte.min(input.len());
        while clamped > 0 && !input.is_char_boundary(clamped) {
            clamped = clamped.saturating_sub(1);
        }
        clamped
    }

    pub(super) fn cursor_row_col(input: &str, cursor_byte: usize) -> (usize, usize) {
        let clamped = Self::clamp_char_boundary(input, cursor_byte);
        let before = &input[..clamped];
        let row = before.bytes().filter(|b| *b == b'\n').count();
        let line_start = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
        let col = input[line_start..clamped].graphemes(true).count();
        (row, col)
    }

    pub(super) fn row_col_to_byte_offset(input: &str, row: usize, col: usize) -> usize {
        let mut current_row = 0usize;
        let mut line_start = 0usize;
        for (idx, ch) in input.char_indices() {
            if current_row == row {
                break;
            }
            if ch == '\n' {
                current_row += 1;
                line_start = idx + ch.len_utf8();
            }
        }
        if current_row < row {
            line_start = input.len();
        }
        let line_end = input[line_start..]
            .find('\n')
            .map(|i| line_start + i)
            .unwrap_or(input.len());
        let mut byte = line_start;
        let line = &input[line_start..line_end];
        for (taken, (idx, symbol)) in line.grapheme_indices(true).enumerate() {
            if taken == col {
                return line_start + idx;
            }
            byte = line_start + idx + symbol.len();
        }
        byte.min(line_end)
    }

    pub(super) fn apply_timestamps_command(&mut self, args: &[String]) -> (String, Option<bool>) {
        let mode = args.first().map(|value| value.trim().to_ascii_lowercase());
        let persist = match mode.as_deref() {
            None | Some("") | Some("toggle") => {
                self.show_timestamps = !self.show_timestamps;
                Some(self.show_timestamps)
            }
            Some("on") | Some("true") | Some("yes") => {
                self.show_timestamps = true;
                Some(true)
            }
            Some("off") | Some("false") | Some("no") => {
                self.show_timestamps = false;
                Some(false)
            }
            Some("status") | Some("show") => None,
            Some(_) => {
                self.status_message = "Usage: /timestamps [on|off|toggle|status]".to_string();
                return (self.status_message.clone(), None);
            }
        };
        self.status_message = if self.show_timestamps {
            "Timestamps visible".to_string()
        } else {
            "Timestamps hidden".to_string()
        };
        (self.status_message.clone(), persist)
    }

    /// Where the symbol before the cursor starts and the one after it ends. A symbol can be several
    /// characters, such as an emoji and its variation mark.
    fn symbols_at_cursor(&self) -> (usize, usize) {
        let at = Self::clamp_char_boundary(&self.input, self.cursor_position);
        let symbols = || self.input.grapheme_indices(true);
        let before = symbols()
            .map(|(start, _)| start)
            .take_while(|start| *start < at);
        let mut after = symbols().map(|(start, symbol)| start + symbol.len());
        (
            before.last().unwrap_or(0),
            after.find(|end| *end > at).unwrap_or(at),
        )
    }

    fn move_cursor_left(&mut self) {
        self.cursor_position = self.symbols_at_cursor().0;
    }

    fn move_cursor_right(&mut self) {
        self.cursor_position = self.symbols_at_cursor().1;
    }

    fn delete_before_cursor(&mut self) {
        let at = Self::clamp_char_boundary(&self.input, self.cursor_position);
        self.cursor_position = self.symbols_at_cursor().0;
        self.input.replace_range(self.cursor_position..at, "");
    }

    fn delete_after_cursor(&mut self) {
        let at = Self::clamp_char_boundary(&self.input, self.cursor_position);
        self.input.replace_range(at..self.symbols_at_cursor().1, "");
        self.cursor_position = at;
    }

    fn insert_char_at_cursor(&mut self, ch: char) {
        let at = Self::clamp_char_boundary(&self.input, self.cursor_position);
        self.input.insert(at, ch);
        self.cursor_position = at + ch.len_utf8();
    }

    fn move_cursor_to_line_start(&mut self) {
        let (row, _) = Self::cursor_row_col(&self.input, self.cursor_position);
        self.cursor_position = Self::row_col_to_byte_offset(&self.input, row, 0);
    }

    fn move_cursor_to_line_end(&mut self) {
        let (row, _) = Self::cursor_row_col(&self.input, self.cursor_position);
        self.cursor_position = Self::row_col_to_byte_offset(&self.input, row, usize::MAX);
    }

    /// Deletes from the cursor to where `motion` takes it. When it is already there, `at_edge`
    /// runs instead.
    fn delete_to(&mut self, motion: fn(&mut Self), at_edge: fn(&mut Self)) {
        let from = Self::clamp_char_boundary(&self.input, self.cursor_position);
        motion(self);
        let to = self.cursor_position;
        if from == to {
            at_edge(self);
            return;
        }
        self.cursor_position = from.min(to);
        self.input.replace_range(from.min(to)..from.max(to), "");
    }

    pub(super) fn apply_editor_input(&mut self, key: KeyEvent) {
        use crossterm::event::{KeyCode, KeyModifiers};
        if let Some(ch) = typed_char(&key) {
            self.insert_char_at_cursor(ch);
            return;
        }
        let held = key.modifiers & !KeyModifiers::SHIFT;
        let ctrl = held == KeyModifiers::CONTROL;
        let alt = held == KeyModifiers::ALT;
        let cmd = held == KeyModifiers::SUPER;
        match key.code {
            KeyCode::Backspace if cmd => {
                self.delete_to(Self::move_cursor_to_line_start, Self::delete_before_cursor);
            }
            KeyCode::Delete if cmd => {
                self.delete_to(Self::move_cursor_to_line_end, Self::delete_after_cursor);
            }
            KeyCode::Left if cmd => self.move_cursor_to_line_start(),
            KeyCode::Right if cmd => self.move_cursor_to_line_end(),
            KeyCode::Char('w') if ctrl => {
                self.delete_to(Self::move_cursor_word_left, Self::delete_before_cursor);
            }
            KeyCode::Backspace if ctrl || alt => {
                self.delete_to(Self::move_cursor_word_left, Self::delete_before_cursor);
            }
            KeyCode::Char('d') if alt => {
                self.delete_to(Self::move_cursor_word_right, Self::delete_after_cursor);
            }
            KeyCode::Delete if ctrl || alt => {
                self.delete_to(Self::move_cursor_word_right, Self::delete_after_cursor);
            }
            KeyCode::Char('u') if ctrl => {
                self.delete_to(Self::move_cursor_to_line_start, Self::delete_before_cursor);
            }
            KeyCode::Char('k') if ctrl => {
                self.delete_to(Self::move_cursor_to_line_end, Self::delete_after_cursor);
            }
            KeyCode::Left | KeyCode::Char('b') if alt => self.move_cursor_word_left(),
            KeyCode::Right | KeyCode::Char('f') if alt => self.move_cursor_word_right(),
            KeyCode::Backspace => self.delete_before_cursor(),
            KeyCode::Delete => self.delete_after_cursor(),
            KeyCode::Left => self.move_cursor_left(),
            KeyCode::Right => self.move_cursor_right(),
            KeyCode::Up | KeyCode::Down => {
                if let Some(at) = self.cursor_in_next_row(key.code == KeyCode::Down) {
                    self.cursor_position = at;
                }
            }
            KeyCode::Char('a') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_cursor_to_line_start();
            }
            KeyCode::Char('e') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.move_cursor_to_line_end();
            }
            _ => {}
        }
    }

    pub(super) fn insert_newline_at_cursor(&mut self) {
        let at = Self::clamp_char_boundary(&self.input, self.cursor_position);
        self.input.insert(at, '\n');
        self.cursor_position = at.saturating_add(1);
    }

    pub(super) fn insert_paste_at_cursor(&mut self, pasted: &str) {
        let normalized = pasted.replace("\r\n", "\n").replace('\r', "\n");
        if normalized.is_empty() {
            return;
        }
        let before = self.box_text();
        let at = Self::clamp_char_boundary(&self.input, self.cursor_position);
        self.input.insert_str(at, &normalized);
        self.cursor_position = at.saturating_add(normalized.len());
        self.remember_edit(before);
        self.unprime_esc();
        self.selection_anchor = None;
        self.refresh_completions();
    }

    pub(super) fn move_cursor_word_left(&mut self) {
        if self.cursor_position == 0 || self.input.is_empty() {
            self.cursor_position = 0;
            return;
        }
        let chars: Vec<(usize, char)> = self.input.char_indices().collect();
        let mut idx = chars
            .iter()
            .position(|(byte, _)| *byte >= self.cursor_position)
            .unwrap_or(chars.len());
        if idx > 0 && chars[idx - 1].1.is_whitespace() {
            while idx > 0 && chars[idx - 1].1.is_whitespace() {
                idx -= 1;
            }
        }
        while idx > 0 && !chars[idx - 1].1.is_whitespace() {
            idx -= 1;
        }
        self.cursor_position = chars.get(idx).map(|(b, _)| *b).unwrap_or(0);
    }

    pub(super) fn move_cursor_word_right(&mut self) {
        if self.input.is_empty() {
            self.cursor_position = 0;
            return;
        }
        let chars: Vec<(usize, char)> = self.input.char_indices().collect();
        let mut idx = chars
            .iter()
            .position(|(byte, _)| *byte >= self.cursor_position)
            .unwrap_or(chars.len());
        while idx < chars.len() && chars[idx].1.is_whitespace() {
            idx += 1;
        }
        while idx < chars.len() && !chars[idx].1.is_whitespace() {
            idx += 1;
        }
        self.cursor_position = if idx >= chars.len() {
            self.input.len()
        } else {
            chars[idx].0
        };
    }

    pub(super) fn move_completion_selection(&mut self, delta: isize) {
        if self.completions.is_empty() {
            self.completion_index = None;
            return;
        }
        let len = self.completions.len() as isize;
        let current = self.completion_index.unwrap_or(0) as isize;
        let mut next = current + delta;
        while next < 0 {
            next += len;
        }
        next %= len;
        self.completion_index = Some(next as usize);
    }

    pub(super) fn accept_completion(&mut self) {
        let chosen = self
            .completion_index
            .and_then(|idx| self.completions.get(idx))
            .or_else(|| self.completions.first());
        if let Some(text) = chosen {
            self.input = text.clone();
            self.cursor_position = self.input.len();
        }
    }

    /// Get the spinner character for the current frame.
    pub fn spinner_char(&self) -> char {
        const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        SPINNER[self.spinner_frame % SPINNER.len()]
    }

    /// Advance the spinner frame.
    pub fn tick_spinner(&mut self) {
        self.spinner_frame = self.spinner_frame.wrapping_add(1);
    }

    pub fn tick_pet(&mut self) {
        self.pet_frame = self.pet_frame.wrapping_add(1);
    }
}
