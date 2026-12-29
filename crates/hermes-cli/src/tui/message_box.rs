// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// ---------------------------------------------------------------------------
// Message box: what happens to its text besides typing
// ---------------------------------------------------------------------------

use std::collections::VecDeque;
use std::sync::Arc;

use ratatui::buffer::CellWidth;
use unicode_segmentation::UnicodeSegmentation;

use super::backtrack::BACKTRACK_EDIT_CANCELLED;
use super::*;

/// How many edits can be undone.
pub(super) const UNDO_LIMIT: usize = 200;
/// How much text they can hold (4 MiB). The last edit can be undone whatever its size.
pub(super) const UNDO_BYTES: usize = 4_194_304;

pub(super) const CLEAR_HINT: &str = "esc again to clear the message";
pub(super) const CLEARED_NOTICE: &str = "Message cleared. Ctrl+Z brings it back.";

/// What the text in the box hides, and where that text came from.
#[derive(Clone, Default)]
pub(super) struct SetAside {
    /// Unsent texts that other text replaced. The last one returns first.
    unsent: Vec<Arc<str>>,
    /// The sent prompt that Up, a search or the prompt picker put in the box, and its place among
    /// the earlier prompts. Once edited, it is unsent text too.
    recalled: Option<(usize, Arc<str>)>,
}

/// The text of the box, its cursor and what it hides.
pub(super) type BoxText = (String, usize, SetAside);

/// Whether `key` undoes an edit (`false`) or redoes one (`true`).
fn undo_or_redo(key: &KeyEvent) -> Option<bool> {
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    match (key.code, key.modifiers & !KeyModifiers::SHIFT) {
        (KeyCode::Char('z' | 'Z'), KeyModifiers::CONTROL | KeyModifiers::SUPER) => Some(shift),
        (KeyCode::Char('y' | 'Y'), KeyModifiers::CONTROL) => Some(true),
        _ => None,
    }
}

/// Joins typed characters that were read together into 1 text, with the tabs among them. Nobody
/// types them this fast, so they are a paste on 1 line. A Tab without text stays a key.
pub(super) fn join_typed(events: impl Iterator<Item = TerminalEvent>) -> Vec<TerminalEvent> {
    let text_char = |event: &TerminalEvent| match event {
        TerminalEvent::Key(key) if key.code == KeyCode::Tab && key.modifiers.is_empty() => {
            Some('\t')
        }
        TerminalEvent::Key(key) => typed_char(key),
        _ => None,
    };
    let mut events = VecDeque::from_iter(events);
    let mut joined = Vec::new();
    while !events.is_empty() {
        let text: String = events.iter().map_while(text_char).collect();
        let count = text.chars().count();
        let read = events.drain(..count.max(1));
        if count > 1 && text.contains(|ch| ch != '\t') {
            drop(read);
            joined.push(TerminalEvent::Typed(text));
        } else {
            joined.extend(read);
        }
    }
    joined
}

/// A command's name and the text after it.
fn split_command(text: &str) -> (&str, &str) {
    let text = text.trim();
    let (name, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (name, rest.trim_start())
}

/// The text to open in the editor when `input` is `/prompt` or an alias of it. A quick command of
/// that name goes first.
pub(super) fn editor_draft(app: &App, input: &str) -> Option<String> {
    if !commands::is_slash_command(input, Some(&app.config)) {
        return None;
    }
    let quick_commands = &app.config.quick_commands;
    let command = match quick_commands.get(&commands::quick_command_key(input)) {
        Some(quick) if quick.kind.trim().eq_ignore_ascii_case("alias") => {
            format!("{} {}", quick.target.as_deref()?, split_command(input).1)
        }
        Some(_) => return None,
        None => input.to_string(),
    };
    let (name, text) = split_command(&command);
    (hermes_cli_ui::canonical_command(name) == "/prompt").then(|| text.to_string())
}

/// The columns for text in a message box of `box_width`: without the 2 borders and a column for a
/// cursor after the last character.
pub(super) fn input_text_width(box_width: u16) -> usize {
    usize::from(box_width).saturating_sub(3).max(1)
}

/// The columns that the screen gives `symbol`, which can be several characters, such as an emoji
/// and its variation mark. A control character shows as a space.
fn symbol_width(symbol: &str) -> usize {
    if symbol.contains(char::is_control) {
        return 1;
    }
    usize::from(symbol.cell_width())
}

/// The byte ranges of `input` that the message box shows as rows. A line that is too long breaks
/// before the word that passes `width`, or inside a word that is itself too long. A space may hang
/// past the end of a full row.
pub(super) fn input_rows(input: &str, width: usize) -> Vec<std::ops::Range<usize>> {
    let mut rows = Vec::new();
    let mut row = 0;
    let mut columns = 0;
    // The start of the current word and the columns before it in the row.
    let mut word = (0, 0);
    for (at, symbol) in input.grapheme_indices(true) {
        let end = at + symbol.len();
        if symbol.ends_with('\n') {
            rows.push(row..at);
            row = end;
            columns = 0;
            word = (row, 0);
            continue;
        }
        let size = symbol_width(symbol);
        let hangs = symbol == " " && columns == width;
        if columns > 0 && columns + size > width && !hangs {
            let (cut, used) = if columns - word.1 + size <= width {
                word
            } else {
                (at, columns)
            };
            rows.push(row..cut);
            row = cut;
            columns -= used;
            word = (row, 0);
        }
        columns += size;
        if symbol.starts_with(char::is_whitespace) {
            word = (end, columns);
        }
    }
    rows.push(row..input.len());
    rows
}

impl TuiState {
    /// The rows of the message box, `width` columns wide.
    pub(super) fn input_line_text(&self, width: usize) -> Vec<Line<'static>> {
        input_rows(&self.input, width)
            .into_iter()
            .map(|row| Line::from(self.input[row].replace(char::is_control, " ")))
            .collect()
    }

    /// The row and column of the cursor in the message box.
    pub(super) fn input_cursor(&self, width: usize) -> (usize, usize) {
        let cursor = Self::clamp_char_boundary(&self.input, self.cursor_position);
        let rows = input_rows(&self.input, width);
        let row = rows
            .iter()
            .rposition(|row| row.start <= cursor)
            .unwrap_or(0);
        let before = &self.input[rows[row].start..cursor];
        (row, before.graphemes(true).map(symbol_width).sum())
    }

    /// Where the cursor goes 1 row down or up in the box, as near to its column as that row allows.
    /// The last row has none below it, and the first has none above.
    pub(super) fn cursor_in_next_row(&self, down: bool) -> Option<usize> {
        let (row, column) = self.input_cursor(self.input_width);
        let next = if down { row + 1 } else { row.checked_sub(1)? };
        let mut rows = input_rows(&self.input, self.input_width)
            .into_iter()
            .skip(next);
        let row = rows.next()?;
        // The end of a row that wraps is the start of the one below it.
        let wraps = rows.next().is_some_and(|below| below.start == row.end);
        let mut last = row.start;
        let mut columns = 0;
        for (at, symbol) in self.input[row.clone()].grapheme_indices(true) {
            last = row.start + at;
            columns += symbol_width(symbol);
            if columns > column {
                return Some(last);
            }
        }
        Some(if wraps { last } else { row.end })
    }

    pub(super) fn box_text(&self) -> BoxText {
        let aside = self.set_aside.clone();
        (self.input.clone(), self.cursor_position, aside)
    }

    /// Keeps what an edit replaced, so that an undo brings it back.
    pub(super) fn remember_edit(&mut self, before: BoxText) {
        if before.0 == self.input && before.2.unsent == self.set_aside.unsent {
            return;
        }
        self.redo.clear();
        self.undo.push(before);
        let mut bytes = 0;
        let recent = self.undo.iter().rev().take(UNDO_LIMIT);
        let kept = recent
            .take_while(|(text, ..)| {
                bytes += text.len();
                bytes <= UNDO_BYTES
            })
            .count();
        self.undo.drain(..self.undo.len() - kept.max(1));
    }

    /// Adds text that came at once, either as a paste or as keys read together at `read_at`.
    pub(super) fn add_text(&mut self, event: TerminalEvent, app: &mut App, read_at: Instant) {
        if let TerminalEvent::Typed(text) = event {
            self.type_text(&text, app, read_at);
            persist_typed_composer_draft(app, self);
        } else if self.modal_active() {
            self.status_message = "Paste ignored while picker is open".to_string();
        } else if let TerminalEvent::Paste(text) = event {
            self.insert_paste_at_cursor(&text);
            persist_typed_composer_draft(app, self);
            self.status_message = format!("Pasted {} line(s)", text.lines().count().max(1));
        }
    }

    /// Adds text whose keys came together. In a picker it can only filter, as a pasted `d` or digit
    /// must not act on an entry.
    fn type_text(&mut self, text: &str, app: &mut App, read_at: Instant) {
        if let Some(modal) = self.modal.as_mut() {
            if !matches!(modal.kind, PickerKind::InteractiveQuestion { .. }) {
                modal.query.push_str(text);
                modal.refresh_filter();
            }
        } else if self.history_search_active {
            let before = self.box_text();
            self.history_search_query.push_str(text);
            self.show_history_match(app);
            self.remember_edit(before);
            self.unprime_esc();
        } else {
            self.insert_paste_at_cursor(text);
            self.refresh_completions_for_app(Some(app));
            return;
        }
        // The Enter at the end of a paste must not choose what it found.
        self.approvals.composer_filled(read_at);
    }

    /// The message to send after the editor closes, empty when there is none. A command waits in
    /// the box for Enter, and a failure keeps `input`, which opened the editor.
    pub(super) fn edited_prompt(
        &mut self,
        app: &App,
        input: &str,
        edited: Result<Option<String>, AgentError>,
    ) -> String {
        // Keys that come now were for the editor. A second or a held Ctrl+C must not close the chat,
        // and Enter must not send what is in the box.
        let closed = Instant::now();
        self.stopped_at = Some(closed);
        self.approvals.composer_filled(closed);
        let (kept, notice) = match edited {
            Ok(Some(text)) if !commands::is_slash_command(&text, Some(&app.config)) => return text,
            Ok(Some(text)) => (Some(text), "Press Enter to run this command".to_string()),
            Ok(None) => (None, "Empty prompt; nothing sent.".to_string()),
            Err(err) => (
                Some(input.to_string()),
                format!("Could not open prompt editor: {err}"),
            ),
        };
        if let Some(kept) = kept {
            self.put_before_message(kept);
        }
        self.status_message = notice;
        String::new()
    }

    /// Undoes or redoes the last edit if `key` asks for it. Returns whether it does.
    pub(super) fn handle_undo_key(&mut self, key: &KeyEvent, app: &mut App) -> bool {
        let (from, to) = match undo_or_redo(key) {
            Some(false) => (&mut self.undo, &mut self.redo),
            Some(true) => (&mut self.redo, &mut self.undo),
            None => return false,
        };
        let Some((input, cursor, aside)) = from.pop() else {
            return true;
        };
        to.push((
            std::mem::replace(&mut self.input, input),
            std::mem::replace(&mut self.cursor_position, cursor),
            std::mem::replace(&mut self.set_aside, aside),
        ));
        if self.input.is_empty() {
            self.cancel_rewind();
        }
        self.selection_anchor = None;
        self.refresh_completions_for_app(Some(app));
        true
    }

    /// Ends the edit of a picked prompt, as other text must not rewind the conversation.
    fn cancel_rewind(&mut self) {
        if self.backtrack_edit.take().is_some() {
            self.status_message = BACKTRACK_EDIT_CANCELLED.to_string();
        }
    }

    /// Shows `text` in the box. No completions open, as they would take the next Up or Down.
    pub(super) fn recall(&mut self, text: String) {
        self.set_aside.recalled = None;
        self.cursor_position = text.len();
        self.input = text;
        self.selection_anchor = None;
        self.completions.clear();
        self.completion_index = None;
    }

    /// Whether the text in the box would be lost without a draft: it is neither blank nor a sent
    /// prompt that nobody edited.
    fn shows_unsent_text(&self) -> bool {
        let recalled = self.set_aside.recalled.as_ref();
        !self.input.trim().is_empty() && recalled.is_none_or(|(_, sent)| **sent != *self.input)
    }

    /// Keeps unsent text that other text is about to replace. It returns with Down or after a send.
    fn set_text_aside(&mut self) {
        if self.shows_unsent_text() {
            self.set_aside.unsent.push(self.input.as_str().into());
        }
    }

    /// Starts afresh with `text` in the box. All other unsent text is part of `text` or saved.
    pub(super) fn start_afresh(&mut self, text: String) {
        self.set_aside.unsent.clear();
        self.recall(text);
        self.forget_edits();
    }

    /// Makes the box as it is now the oldest one that an undo can reach. Undo covers only the
    /// user's own edits, so it must not cross a change of session or a move to or from the queue.
    pub(super) fn forget_edits(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }

    /// Puts unsent text in the box and sets aside what was there. An undo must not lose the text.
    pub(super) fn put_before_message(&mut self, text: String) {
        self.set_text_aside();
        self.recall(text);
        self.forget_edits();
    }

    /// Shows a sent prompt, from which Up and Down go on at `index`, and sets unsent text aside.
    pub(super) fn recall_prompt(&mut self, prompt: &str, index: usize) {
        self.cancel_rewind();
        self.set_text_aside();
        self.recall(prompt.to_string());
        self.set_aside.recalled = Some((index, prompt.into()));
    }

    /// Up on the first row: shows the prompt before this one.
    pub(super) fn show_older_prompt(&mut self, app: &mut App) {
        let recalled = self.set_aside.recalled.as_ref();
        app.history_index = recalled.map_or(app.input_history.len(), |(index, _)| *index);
        if let Some(older) = app.history_prev().map(str::to_string) {
            self.recall_prompt(&older, app.history_index);
        }
    }

    /// Down on the last row: shows the prompt after this one. After the newest prompt come the
    /// texts that were set aside, in turn.
    pub(super) fn show_newer_prompt(&mut self, app: &mut App) {
        let picked = self.backtrack_edit.is_some();
        match &self.set_aside.recalled {
            Some((index, _)) if !picked => {
                app.history_index = *index;
                if let Some(newer) = app.history_next().map(str::to_string) {
                    self.recall_prompt(&newer, app.history_index);
                    return;
                }
            }
            // Nothing comes after unsent text or a prompt picked for editing.
            _ if self.set_aside.unsent.is_empty() => return,
            _ => {}
        }
        self.cancel_rewind();
        if self.shows_unsent_text() {
            self.set_aside.unsent.insert(0, self.input.as_str().into());
        }
        self.show_text_set_aside();
    }

    fn show_text_set_aside(&mut self) {
        let text = self.set_aside.unsent.pop();
        self.recall(text.as_deref().unwrap_or_default().to_string());
    }

    /// Whether `key` belongs to a running history search. A shortcut that means nothing there is
    /// ignored, as it must neither extend the query nor act on what was found.
    pub(super) fn handle_search_key(&mut self, key: &KeyEvent, app: &App) -> bool {
        if !self.history_search_active || is_submit_shortcut(key, &self.input) {
            return false;
        }
        let ctrl = key.modifiers == KeyModifiers::CONTROL;
        match key.code {
            KeyCode::Backspace => {
                self.history_search_query.pop();
            }
            KeyCode::Char('u') if ctrl => self.history_search_query.clear(),
            KeyCode::Char('r') if ctrl => self.end_history_search(),
            KeyCode::Char(_) => match typed_char(key) {
                Some(ch) => self.history_search_query.push(ch),
                None => return true,
            },
            _ => return false,
        }
        self.show_history_match(app);
        true
    }

    /// Ends the history search. What it found stays in the box.
    pub(super) fn end_history_search(&mut self) {
        self.history_search_active = false;
        self.history_search_query.clear();
    }

    /// Takes the message to send. Unsent text that was set aside goes back in the box, where a
    /// second Enter must not send it.
    pub(super) fn take_message(&mut self, app: &mut App) -> String {
        app.history_index = app.input_history.len();
        self.end_history_search();
        let before = self.box_text();
        let message = self.input.clone();
        self.show_text_set_aside();
        self.remember_edit(before);
        self.rest_if_filled(Instant::now());
        message
    }

    /// Makes Enter and Esc wait if there is text in the box after a send, a command or a picker, as
    /// a key that was meant for those must not act on it.
    pub(super) fn rest_if_filled(&mut self, now: Instant) {
        if !self.input.is_empty() {
            self.approvals.composer_filled(now);
        }
    }

    /// The texts of the box that are not sent yet: those set aside, then the one that shows.
    pub(super) fn unsent_box_texts(&self) -> impl Iterator<Item = &str> {
        let shown = self.shows_unsent_text().then_some(self.input.as_str());
        let aside = self.set_aside.unsent.iter().map(|text| &**text);
        aside.chain(shown)
    }

    /// Esc with text in the box. One press keeps the text, and the next in a row clears it.
    pub(super) fn clear_with_esc(&mut self) {
        self.backtrack_unprime();
        self.clear_primed = !self.clear_primed;
        let notice = if self.clear_primed {
            CLEAR_HINT
        } else {
            self.recall(String::new());
            CLEARED_NOTICE
        };
        self.status_message = notice.to_string();
    }

    /// Another key or a paste comes between 2 presses of Esc.
    pub(super) fn unprime_esc(&mut self) {
        self.backtrack_unprime();
        if std::mem::take(&mut self.clear_primed) && self.status_message == CLEAR_HINT {
            self.status_message.clear();
        }
    }
}
