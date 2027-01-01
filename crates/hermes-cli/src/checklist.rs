// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Curses-style interactive multi-select checklist.
//!
//! Ported from Python `hermes_cli/curses_ui.py`.
//! Provides an interactive multi-select list with keyboard navigation
//! (↑↓ navigate, Space toggle, Enter confirm, Esc cancel) and a
//! numbered text fallback for non-TTY terminals.

use std::collections::HashSet;
use std::io::{self, IsTerminal, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Instant;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use crossterm::{cursor, execute, terminal};
use ratatui::backend::IntoCrossterm;
use ratatui::style::{Modifier, Style};
use unicode_segmentation::UnicodeSegmentation;

use crate::theme::RatatuiColors;

/// Optional callback that renders a status line for the current selection.
type StatusFn<'a> = Option<&'a dyn Fn(&HashSet<usize>) -> String>;

/// True while an embedded picker owns terminal key input.
///
/// The TUI event pump must pause reads during this interval to avoid
/// concurrent consumers on the same crossterm input stream.
static EMBEDDED_PICKER_ACTIVE: AtomicBool = AtomicBool::new(false);
static TERMINAL_INPUT: Mutex<()> = Mutex::new(());
/// Set once an embedded picker has drawn over the TUI, which must then repaint every cell.
static DRAWN_OVER: AtomicBool = AtomicBool::new(false);

/// Return whether an embedded picker is currently active.
pub fn embedded_picker_active() -> bool {
    EMBEDDED_PICKER_ACTIVE.load(Ordering::SeqCst)
}

/// Whether a picker has drawn over the TUI since the last call.
pub(crate) fn take_drawn_over() -> bool {
    DRAWN_OVER.swap(false, Ordering::SeqCst)
}

fn lock_terminal_input() -> MutexGuard<'static, ()> {
    TERMINAL_INPUT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn tui_event_reader() -> Option<MutexGuard<'static, ()>> {
    if embedded_picker_active() {
        return None;
    }
    let reader = match TERMINAL_INPUT.try_lock() {
        Ok(reader) => reader,
        Err(TryLockError::Poisoned(error)) => error.into_inner(),
        Err(TryLockError::WouldBlock) => return None,
    };
    (!embedded_picker_active()).then_some(reader)
}

/// Keeps the TUI from reading keys whilst something else has the terminal.
pub(crate) struct EmbeddedPickerGuard {
    _reader: MutexGuard<'static, ()>,
}

impl EmbeddedPickerGuard {
    pub(crate) fn enter() -> Self {
        EMBEDDED_PICKER_ACTIVE.store(true, Ordering::SeqCst);
        // Wait for any TUI poll and its matching read before drawing the picker.
        Self {
            _reader: lock_terminal_input(),
        }
    }
}

impl Drop for EmbeddedPickerGuard {
    fn drop(&mut self) {
        DRAWN_OVER.store(true, Ordering::SeqCst);
        EMBEDDED_PICKER_ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// Result of a checklist interaction.
#[derive(Debug, Clone)]
pub struct ChecklistResult {
    /// Indices of selected items.
    pub selected: HashSet<usize>,
    /// Whether the user confirmed (Enter) or cancelled (Esc).
    pub confirmed: bool,
}

/// Result of a single-select interaction.
#[derive(Debug, Clone, Copy)]
pub struct SelectResult {
    /// Selected index.
    pub index: usize,
    /// Whether the user confirmed (Enter) or cancelled (Esc).
    pub confirmed: bool,
}

/// Run an interactive multi-select checklist in the terminal.
///
/// # Arguments
/// * `title` - Header line displayed above the checklist
/// * `items` - Display labels for each row
/// * `selected` - Indices that start checked (pre-selected)
/// * `status_fn` - Optional callback that returns a status string for the bottom row
///
/// # Returns
/// A `ChecklistResult` with the final selection and whether the user confirmed.
pub fn curses_checklist(
    title: &str,
    items: &[String],
    selected: &HashSet<usize>,
    status_fn: StatusFn<'_>,
) -> ChecklistResult {
    if items.is_empty() {
        return ChecklistResult {
            selected: selected.clone(),
            confirmed: true,
        };
    }

    if let Some(result) = atty_is_tty()
        .then(|| curses_checklist_inner(title, items, selected, status_fn).ok())
        .flatten()
    {
        return result;
    }
    numbered_fallback(title, items, selected, status_fn)
}

/// Run an interactive single-select list in the terminal.
///
/// Uses arrow keys (`↑↓` / `j``k`) and Enter to confirm. Esc cancels and
/// returns `confirmed = false` while keeping the initial index.
pub fn curses_select(title: &str, items: &[String], initial_index: usize) -> SelectResult {
    select_one(title, items, initial_index, SelectMode::Plain)
}

/// Type to filter a list, then confirm the highlighted choice with Enter.
/// Supply short names (same length as `items`) to keep fuzzy matches out of
/// descriptions. Piped input uses the same numbered choices as `curses_select`.
pub fn searchable_select(
    title: &str,
    items: &[String],
    names: Option<&[&str]>,
    initial_index: usize,
) -> SelectResult {
    select_one(title, items, initial_index, SelectMode::Searchable(names))
}

/// Run a single-select list inside an already-active TUI/raw-mode session.
///
/// Unlike `curses_select`, this does not enter/leave alternate-screen or toggle
/// raw mode. It only draws over the current terminal and restores cursor state.
pub fn curses_select_embedded(title: &str, items: &[String], initial_index: usize) -> SelectResult {
    select_one(title, items, initial_index, SelectMode::Embedded)
}

enum SelectMode<'a> {
    Plain,
    Searchable(Option<&'a [&'a str]>),
    Embedded,
}

fn select_one(
    title: &str,
    items: &[String],
    initial_index: usize,
    mode: SelectMode<'_>,
) -> SelectResult {
    if items.is_empty() {
        return SelectResult {
            index: 0,
            confirmed: false,
        };
    }
    let initial = initial_index.min(items.len().saturating_sub(1));
    if let Some(result) = atty_is_tty()
        .then(|| {
            let embedded = matches!(mode, SelectMode::Embedded);
            let _guard = embedded.then(EmbeddedPickerGuard::enter);
            let list = SelectList::new(items, initial, mode);
            curses_select_inner(title, list, !embedded).ok()
        })
        .flatten()
    {
        return result;
    }
    numbered_select_fallback(title, items, initial)
}

/// Check that the prompt has interactive input and output.
fn atty_is_tty() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal() && terminal::size().is_ok()
}

fn truncate_for_terminal(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    text.chars().take(max_chars).collect()
}

pub(crate) fn sanitize_display_text(text: &str) -> String {
    let replaced: String = text
        .chars()
        .map(|ch| match ch {
            '\n' | '\r' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    replaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The active skin's colours. This reads the settings, so each picker calls it
/// once when it opens and not on every redraw.
fn skin_colors() -> RatatuiColors {
    crate::skin_engine::resolve_theme(&crate::skin_engine::active_skin_name())
        .colors
        .to_ratatui_colors()
}

/// Write `text` in a style that sets both colours, so it stays readable on dark
/// and light terminals.
fn write_styled(out: &mut impl Write, style: Style, text: &str) -> io::Result<()> {
    write!(out, "{}", style.into_crossterm().apply(text))
}

fn render_note(out: &mut impl Write, colors: &RatatuiColors, text: &str) -> io::Result<()> {
    let style = Style::default()
        .fg(colors.status_bar_dim)
        .bg(colors.status_bar_bg);
    write_styled(out, style, text)
}

fn render_current_row(out: &mut impl Write, colors: &RatatuiColors, text: &str) -> io::Result<()> {
    let style = colors.selection_style();
    write_styled(out, style.add_modifier(Modifier::BOLD), text)
}

/// Draws the `shown` items below the header and marks the one at `cursor_pos`.
fn render_rows(
    out: &mut impl Write,
    colors: &RatatuiColors,
    shown: impl Iterator<Item = usize>,
    cursor_pos: usize,
    max_x: usize,
    label: impl Fn(usize) -> String,
) -> io::Result<()> {
    for (row, i) in shown.enumerate() {
        let current = i == cursor_pos;
        let arrow = if current { "❯" } else { " " };
        let text = truncate_for_terminal(&format!(" {arrow} {}", label(i)), max_x);
        execute!(out, cursor::MoveTo(0, (row + 3) as u16))?;
        if current {
            render_current_row(out, colors, &text)?;
        } else {
            write!(out, "{text}")?;
        }
    }
    Ok(())
}

fn render_header_line(
    stdout: &mut impl Write,
    colors: &RatatuiColors,
    y: u16,
    text: &str,
    max_x: usize,
) -> Result<(), io::Error> {
    let shown = truncate_for_terminal(text, max_x);
    execute!(stdout, cursor::MoveTo(0, y))?;
    let style = Style::default()
        .fg(colors.accent)
        .bg(colors.background)
        .add_modifier(Modifier::BOLD);
    write_styled(stdout, style, &shown)
}

fn render_select_hint(out: &mut impl Write, colors: &RatatuiColors, n: usize) -> io::Result<()> {
    let hint = format!("  ↑↓ navigate  ENTER confirm  ESC cancel  •  {n} option(s)");
    render_note(out, colors, &hint)
}

fn adjust_scroll(cursor_pos: usize, scroll_offset: &mut usize, visible_rows: usize) {
    if cursor_pos < *scroll_offset {
        *scroll_offset = cursor_pos;
    } else if cursor_pos >= *scroll_offset + visible_rows {
        *scroll_offset = cursor_pos.saturating_sub(visible_rows) + 1;
    }
}

fn step_checklist_key(
    code: Option<KeyCode>,
    item_count: usize,
    cursor_pos: &mut usize,
    chosen: &mut HashSet<usize>,
    initial_selected: &HashSet<usize>,
) -> Option<ChecklistResult> {
    match code? {
        KeyCode::Up | KeyCode::Char('k') => {
            *cursor_pos = if *cursor_pos == 0 {
                item_count - 1
            } else {
                *cursor_pos - 1
            };
        }
        KeyCode::Down | KeyCode::Char('j') => {
            *cursor_pos = (*cursor_pos + 1) % item_count;
        }
        KeyCode::Char(' ') => {
            if !chosen.remove(cursor_pos) {
                chosen.insert(*cursor_pos);
            }
        }
        KeyCode::Enter => {
            return Some(ChecklistResult {
                selected: chosen.clone(),
                confirmed: true,
            });
        }
        KeyCode::Esc | KeyCode::Char('q') => {
            return Some(ChecklistResult {
                selected: initial_selected.clone(),
                confirmed: false,
            });
        }
        _ => {}
    }
    None
}

/// Drops an Enter that came too early to be meant for this list.
fn without_early_enter(key: Option<KeyCode>, usable_from: &mut Option<Instant>) -> Option<KeyCode> {
    key.filter(|key| *key != KeyCode::Enter || !crate::tui::enter_is_early(usable_from))
}

fn step_select_key(
    code: Option<KeyCode>,
    item_count: usize,
    cursor_pos: &mut usize,
    initial_index: usize,
) -> Option<SelectResult> {
    match code? {
        KeyCode::Esc | KeyCode::Char('q') => {
            return Some(SelectResult {
                index: initial_index,
                confirmed: false,
            });
        }
        _ if item_count == 0 => return None,
        KeyCode::Up | KeyCode::Char('k') => {
            *cursor_pos = if *cursor_pos == 0 {
                item_count - 1
            } else {
                *cursor_pos - 1
            };
        }
        KeyCode::Down | KeyCode::Char('j') => {
            *cursor_pos = (*cursor_pos + 1) % item_count;
        }
        KeyCode::Enter => {
            return Some(SelectResult {
                index: *cursor_pos,
                confirmed: true,
            });
        }
        _ => {}
    }
    None
}

/// Inner implementation using crossterm raw mode.
fn curses_checklist_inner(
    title: &str,
    items: &[String],
    initial_selected: &HashSet<usize>,
    status_fn: StatusFn<'_>,
) -> Result<ChecklistResult, io::Error> {
    let mut chosen = initial_selected.clone();
    let mut cursor_pos: usize = 0;
    let mut scroll_offset: usize = 0;
    let colors = skin_colors();
    let mut stdout = io::stdout();

    enable_raw_mode()?;
    execute!(stdout, terminal::EnterAlternateScreen, cursor::Hide)?;

    let result = loop {
        let (cols, rows) = terminal::size().unwrap_or((80, 24));
        let max_x = cols as usize;
        let max_y = rows as usize;

        // Reserve rows: title, hint, spacing, footer/status
        let footer_rows = if status_fn.is_some() { 2 } else { 1 };
        let visible_rows = max_y.saturating_sub(4 + footer_rows);

        adjust_scroll(cursor_pos, &mut scroll_offset, visible_rows);

        // Clear and draw
        execute!(stdout, terminal::Clear(terminal::ClearType::All))?;

        let title_text = format!("✦ {title}");
        render_header_line(&mut stdout, &colors, 0, &title_text, max_x)?;
        execute!(stdout, cursor::MoveTo(0, 1))?;
        let sel_count = chosen.len();
        let hint = format!(
            "  ↑↓ navigate  SPACE toggle  ENTER confirm  ESC cancel  •  {sel_count} selected"
        );
        render_note(&mut stdout, &colors, &hint)?;

        // Items
        let shown = (scroll_offset..items.len()).take(visible_rows);
        let label = |i: usize| {
            let check = if chosen.contains(&i) { "✓" } else { " " };
            format!("[{check}] {}", sanitize_display_text(&items[i]))
        };
        render_rows(&mut stdout, &colors, shown, cursor_pos, max_x, label)?;

        // Status bar
        let page_hint = truncate_for_terminal(
            &format!(
                "items {}-{} of {}",
                scroll_offset + 1,
                (scroll_offset + visible_rows).min(items.len()),
                items.len()
            ),
            max_x,
        );
        execute!(stdout, cursor::MoveTo(0, (max_y.saturating_sub(1)) as u16))?;
        render_note(&mut stdout, &colors, &page_hint)?;

        if let Some(status_text) = status_fn.and_then(|sfn| {
            let text = sfn(&chosen);
            (!text.is_empty()).then_some(text)
        }) {
            let sx = max_x.saturating_sub(status_text.len() + 1) as u16;
            let sy = max_y.saturating_sub(2) as u16;
            let shown = truncate_for_terminal(&status_text, max_x);
            execute!(stdout, cursor::MoveTo(sx, sy))?;
            render_note(&mut stdout, &colors, &shown)?;
        }

        stdout.flush()?;

        if let Some(done) = step_checklist_key(
            event::read().ok().and_then(pressed_key),
            items.len(),
            &mut cursor_pos,
            &mut chosen,
            initial_selected,
        ) {
            break done;
        }
    };

    // Restore terminal
    execute!(stdout, cursor::Show, terminal::LeaveAlternateScreen)?;
    disable_raw_mode()?;

    Ok(result)
}

/// Text-based numbered fallback for non-TTY terminals.
fn numbered_fallback(
    title: &str,
    items: &[String],
    initial_selected: &HashSet<usize>,
    status_fn: StatusFn<'_>,
) -> ChecklistResult {
    let mut chosen = initial_selected.clone();

    println!("\n  {}", title);
    println!("  Toggle by number, Enter to confirm.\n");

    loop {
        for (i, label) in items.iter().enumerate() {
            let marker = if chosen.contains(&i) { "[✓]" } else { "[ ]" };
            let clean = truncate_for_terminal(&sanitize_display_text(label), 160);
            println!("  {} {:>2}. {}", marker, i + 1, clean);
        }

        if let Some(ref sfn) = status_fn {
            let status_text = sfn(&chosen);
            if !status_text.is_empty() {
                println!("\n  {}", status_text);
            }
        }

        println!();
        print!("  Toggle # (or Enter to confirm): ");
        io::stdout().flush().ok();

        let mut input = String::new();
        match io::stdin().read_line(&mut input) {
            Ok(_) => {
                let trimmed = input.trim();
                if trimmed.is_empty() {
                    return ChecklistResult {
                        selected: chosen,
                        confirmed: true,
                    };
                }
                if let Ok(idx) = trimmed.parse::<usize>() {
                    let idx = idx.saturating_sub(1);
                    if idx < items.len() {
                        if chosen.contains(&idx) {
                            chosen.remove(&idx);
                        } else {
                            chosen.insert(idx);
                        }
                    }
                }
            }
            Err(_) => {
                return ChecklistResult {
                    selected: initial_selected.clone(),
                    confirmed: false,
                };
            }
        }
        println!();
    }
}

struct SelectList<'a> {
    items: &'a [String],
    initial: usize,
    names: &'a [&'a str],
    query: Option<String>,
    rows: Vec<usize>,
    cursor: usize,
    offset: usize,
}

impl<'a> SelectList<'a> {
    fn new(items: &'a [String], initial: usize, mode: SelectMode<'a>) -> Self {
        Self {
            items,
            initial,
            names: match mode {
                SelectMode::Searchable(Some(names)) => names,
                _ => &[],
            },
            query: (!matches!(mode, SelectMode::Plain)).then(String::new),
            rows: (0..items.len()).collect(),
            cursor: initial,
            offset: 0,
        }
    }

    fn refilter_rows(
        items: &[String],
        names: &[&str],
        query: &str,
        initial: usize,
    ) -> (Vec<usize>, usize) {
        // A leading slash lets a search start with a navigation or quit key.
        let needle = query.strip_prefix('/').unwrap_or(query);
        let labels = items.iter().enumerate().map(|(i, item)| {
            if let Some(&name) = names.get(i) {
                (name, item.as_str())
            } else {
                (item.as_str(), "")
            }
        });
        let rows = crate::tui::ranked_picker_indices(needle, labels);
        let cursor = if needle.trim().is_empty() { initial } else { 0 };
        (rows, cursor)
    }

    fn edit_query(&mut self, key: KeyCode) -> bool {
        let Some(query) = &mut self.query else {
            return false;
        };
        match key {
            KeyCode::Char('j' | 'k' | 'q') if query.is_empty() => return false,
            KeyCode::Char(ch) if !ch.is_control() => query.push(ch),
            KeyCode::Backspace => {
                let Some((start, _)) = query.grapheme_indices(true).next_back() else {
                    return false;
                };
                query.truncate(start);
            }
            _ => return false,
        }
        (self.rows, self.cursor) = Self::refilter_rows(self.items, self.names, query, self.initial);
        true
    }

    fn step(&mut self, key: KeyCode) -> Option<SelectResult> {
        if self.edit_query(key) {
            return None;
        }
        let mut result =
            step_select_key(Some(key), self.rows.len(), &mut self.cursor, self.initial)?;
        if result.confirmed {
            result.index = *self.rows.get(result.index)?;
        }
        Some(result)
    }

    fn paste(&mut self, text: &str) {
        let Some(query) = &mut self.query else {
            return;
        };
        let before = query.len();
        query.extend(text.chars().filter(|ch| !ch.is_control()));
        if query.len() != before {
            (self.rows, self.cursor) =
                Self::refilter_rows(self.items, self.names, query, self.initial);
        }
    }

    fn step_event(
        &mut self,
        event: Event,
        usable_from: &mut Option<Instant>,
    ) -> Option<SelectResult> {
        match event {
            Event::Paste(text) => {
                self.paste(&text);
                None
            }
            other => without_early_enter(pressed_key(other), usable_from)
                .and_then(|code| self.step(code)),
        }
    }

    fn draw_status_lines(
        &self,
        stdout: &mut impl Write,
        colors: &RatatuiColors,
        max_x: usize,
    ) -> io::Result<bool> {
        if let Some(query) = &self.query {
            execute!(stdout, cursor::MoveTo(0, 2))?;
            render_note(stdout, colors, &search_line(query, max_x))?;
        }
        execute!(stdout, cursor::MoveTo(0, 1))?;
        let count = self.rows.len();
        if count == 0 {
            let hint = truncate_for_terminal("  No matches  Backspace edit  ESC cancel", max_x);
            render_note(stdout, colors, &hint)?;
            return Ok(false);
        }
        if self.query.is_some() && max_x < 60 {
            let hint = truncate_for_terminal("  ↑↓ move  ENTER confirm  ESC cancel", max_x);
            render_note(stdout, colors, &hint)?;
        } else {
            render_select_hint(stdout, colors, count)?;
        }
        Ok(true)
    }

    fn draw(
        &mut self,
        stdout: &mut impl Write,
        colors: &RatatuiColors,
        title: &str,
        size: (u16, u16),
    ) -> io::Result<()> {
        let (max_x, max_y) = (size.0 as usize, size.1 as usize);
        let visible_rows = max_y.saturating_sub(5);
        let count = self.rows.len();
        adjust_scroll(self.cursor, &mut self.offset, visible_rows);

        execute!(stdout, terminal::Clear(terminal::ClearType::All))?;
        let title_text = format!("✦ {title}");
        render_header_line(stdout, colors, 0, &title_text, max_x)?;
        if !self.draw_status_lines(stdout, colors, max_x)? {
            return Ok(());
        }

        let shown = (self.offset..count).take(visible_rows);
        let label = |i: usize| sanitize_display_text(&self.items[self.rows[i]]);
        render_rows(stdout, colors, shown, self.cursor, max_x, label)?;

        let footer = truncate_for_terminal(
            &format!(
                "showing {}-{} of {}",
                self.offset + 1,
                (self.offset + visible_rows).min(count),
                count
            ),
            max_x,
        );
        execute!(stdout, cursor::MoveTo(0, max_y.saturating_sub(1) as u16))?;
        render_note(stdout, colors, &footer)
    }
}

fn search_line(query: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthStr;

    if query.is_empty() {
        return truncate_for_terminal("Search: type to filter, / before j, k or q", width);
    }
    let prefix = if width < 10 { "" } else { "Search: " };
    let mut available = width - prefix.len();
    let mut start = query.len();
    for (index, grapheme) in query.grapheme_indices(true).rev() {
        let Some(rest) = available.checked_sub(grapheme.width()) else {
            break;
        };
        available = rest;
        start = index;
    }
    format!("{prefix}{}", &query[start..])
}

struct TerminalRestore {
    manage_terminal: bool,
}

impl Drop for TerminalRestore {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if self.manage_terminal {
            let _ = execute!(stdout, cursor::Show, terminal::LeaveAlternateScreen);
            let _ = disable_raw_mode();
        } else {
            let _ = execute!(stdout, cursor::Show);
        }
    }
}

fn curses_select_inner(
    title: &str,
    mut list: SelectList<'_>,
    manage_terminal: bool,
) -> Result<SelectResult, io::Error> {
    let colors = skin_colors();
    let mut stdout = io::stdout();
    let mut usable_from = None;

    let _restore = if manage_terminal {
        enable_raw_mode()?;
        let guard = TerminalRestore {
            manage_terminal: true,
        };
        execute!(stdout, terminal::EnterAlternateScreen, cursor::Hide)?;
        guard
    } else {
        let guard = TerminalRestore {
            manage_terminal: false,
        };
        execute!(stdout, cursor::Hide)?;
        guard
    };

    let result = loop {
        let size = terminal::size().unwrap_or((80, 24));
        list.draw(&mut stdout, &colors, title, size)?;
        stdout.flush()?;
        if !manage_terminal {
            usable_from.get_or_insert_with(crate::tui::list_usable_from);
        }

        if let Some(done) = event::read()
            .ok()
            .and_then(|ev| list.step_event(ev, &mut usable_from))
        {
            break done;
        }
    };

    Ok(result)
}

fn numbered_select_fallback(title: &str, items: &[String], initial_index: usize) -> SelectResult {
    println!("\n  {}", title);
    for (i, label) in items.iter().enumerate() {
        let marker = if i == initial_index { "*" } else { " " };
        let clean = truncate_for_terminal(&sanitize_display_text(label), 160);
        println!("  {} {:>2}. {}", marker, i + 1, clean);
    }
    println!();
    print!("  Choose # [{}] (Enter keeps default): ", initial_index + 1);
    io::stdout().flush().ok();

    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_ok() {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return SelectResult {
                index: initial_index,
                confirmed: true,
            };
        }
        if let Ok(choice) = trimmed.parse::<usize>() {
            let idx = choice.saturating_sub(1);
            if idx < items.len() {
                return SelectResult {
                    index: idx,
                    confirmed: true,
                };
            }
        }
    }

    SelectResult {
        index: initial_index,
        confirmed: false,
    }
}

/// The key a terminal event presses, if any. Windows also reports each
/// key's release, which must not move the cursor a second time.
fn pressed_key(event: Event) -> Option<KeyCode> {
    match event {
        Event::Key(KeyEvent {
            kind: KeyEventKind::Release,
            ..
        }) => None,
        Event::Key(key) => Some(match key.code {
            KeyCode::Char('\u{3}') => KeyCode::Esc,
            KeyCode::Char('c' | 'C') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                KeyCode::Esc
            }
            code => code,
        }),
        _ => None,
    }
}

#[cfg(test)]
#[path = "checklist_tests.rs"]
mod tests;

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "checklist_coverage_gen.rs"]
mod coverage_gen_checklist;
