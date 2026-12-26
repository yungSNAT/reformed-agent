// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Interactive live-refresh event loop and pure key state machine.

use std::io::{self, Stdout};
use std::path::Path;
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, Show};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::ExecutableCommand;
use hermes_core::AgentError;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::Terminal;

use super::render::draw_board;
use super::source::{compute_source_fingerprint, load_view, sanitize_text};
use super::{LoadedView, ViewOptions};

/// Mutable UI state for the read-only board viewer.
#[derive(Debug, Clone)]
pub(crate) struct LiveState {
    pub options: ViewOptions,
    pub loaded: LoadedView,
    pub interactive: bool,
    pub row_offset: usize,
    pub col_offset: usize,
    pub max_row_offset: usize,
    pub max_col_offset: usize,
    pub last_error: Option<String>,
}

impl LiveState {
    pub(crate) fn new(options: ViewOptions, loaded: LoadedView, interactive: bool) -> Self {
        Self {
            options,
            loaded,
            interactive,
            row_offset: 0,
            col_offset: 0,
            max_row_offset: 0,
            max_col_offset: 0,
            last_error: None,
        }
    }

    pub(crate) fn cycle_board(&mut self, forward: bool) {
        let count = self.loaded.boards.len();
        if count <= 1 {
            return;
        }
        // Positions 0..count are individual boards; position `count` is All Boards.
        let total = count + 1;
        let current = if self.loaded.all_boards_mode {
            count
        } else {
            self.loaded.current_index
        };
        let next = if forward {
            (current + 1) % total
        } else {
            (current + total - 1) % total
        };
        if next == count {
            self.loaded.all_boards_mode = true;
            self.options.all_boards = true;
            self.options.board = None;
            self.options.board_source = None;
        } else {
            self.loaded.all_boards_mode = false;
            self.loaded.current_index = next;
            self.options.all_boards = false;
            self.options.board = Some(self.loaded.boards[next].id.clone());
            self.options.board_source = Some(self.loaded.boards[next].source_kind);
        }
        self.row_offset = 0;
        self.col_offset = 0;
    }

    pub(crate) fn apply_reload(&mut self, reloaded: Result<Option<LoadedView>, AgentError>) {
        match reloaded {
            Ok(Some(fresh)) => {
                self.loaded = fresh;
                self.last_error = None;
            }
            Ok(None) => {}
            Err(err) => {
                self.last_error = Some(sanitize_text(&err.to_string()));
            }
        }
    }
}

/// Outcome of handling one keyboard event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyAction {
    Continue,
    Refresh,
    Quit,
}

/// Pure key reducer tested directly without a TTY.
pub(crate) fn apply_key_event(state: &mut LiveState, key: KeyEvent) -> KeyAction {
    if key.kind == KeyEventKind::Release {
        return KeyAction::Continue;
    }
    let is_repeat = key.kind == KeyEventKind::Repeat;
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c' | 'C'))
    {
        return KeyAction::Quit;
    }
    match key.code {
        KeyCode::Char('q') | KeyCode::Esc if !is_repeat => KeyAction::Quit,
        KeyCode::Char('r') if !is_repeat => KeyAction::Refresh,
        other => {
            apply_navigation_or_filter(state, other, is_repeat);
            KeyAction::Continue
        }
    }
}

fn apply_navigation_or_filter(state: &mut LiveState, code: KeyCode, is_repeat: bool) {
    match code {
        KeyCode::Char('j') | KeyCode::Down => {
            if state.row_offset < state.max_row_offset {
                state.row_offset += 1;
            }
        }
        KeyCode::Char('k') | KeyCode::Up => {
            state.row_offset = state.row_offset.saturating_sub(1);
        }
        KeyCode::Char('l') | KeyCode::Right => {
            if state.col_offset < state.max_col_offset {
                state.col_offset += 1;
            }
        }
        KeyCode::Char('h') | KeyCode::Left => {
            state.col_offset = state.col_offset.saturating_sub(1);
        }
        KeyCode::Char('g') if !is_repeat => state.row_offset = 0,
        KeyCode::Tab | KeyCode::Char(']') if !is_repeat => state.cycle_board(true),
        KeyCode::BackTab | KeyCode::Char('[') if !is_repeat => state.cycle_board(false),
        KeyCode::Char('a') if !is_repeat => state.options.archived = !state.options.archived,
        KeyCode::Char('e') if !is_repeat => {
            state.options.filter = state.options.filter.cycle_next();
            state.col_offset = 0;
        }
        _ => {}
    }
}

/// Generic live-refresh loop testable over `TestBackend` with injected events.
pub(crate) fn run_loop_with<B, P, R>(
    terminal: &mut Terminal<B>,
    state: &mut LiveState,
    mut poll_next: P,
    mut reload: R,
) -> Result<(), AgentError>
where
    B: Backend,
    P: FnMut(Duration) -> Result<Option<Event>, AgentError>,
    R: FnMut(&ViewOptions, bool, bool) -> Result<Option<LoadedView>, AgentError>,
{
    let interval = Duration::from_millis(state.options.interval_ms);
    let mut last_refresh = Instant::now();
    loop {
        terminal
            .draw(|frame| draw_board(frame, state))
            .map_err(|err| AgentError::Io(format!("draw kanban viewer failed: {err}")))?;
        let remaining = interval.saturating_sub(last_refresh.elapsed());
        if let Some(Event::Key(key)) = poll_next(remaining)? {
            match apply_key_event(state, key) {
                KeyAction::Quit => return Ok(()),
                KeyAction::Refresh => {
                    let had_err = state.last_error.is_some();
                    state.apply_reload(reload(&state.options, true, had_err));
                    last_refresh = Instant::now();
                }
                KeyAction::Continue => {}
            }
        }
        if last_refresh.elapsed() >= interval {
            let had_err = state.last_error.is_some();
            state.apply_reload(reload(&state.options, false, had_err));
            last_refresh = Instant::now();
        }
    }
}

/// RAII terminal guard so raw mode, alternate screen and cursor always restore on exit.
struct TerminalGuard {
    raw_mode: bool,
    alt_screen: bool,
    cursor_hidden: bool,
}

impl TerminalGuard {
    fn enter() -> Result<(Self, Terminal<CrosstermBackend<Stdout>>), AgentError> {
        enable_raw_mode()
            .map_err(|err| AgentError::Io(format!("enable raw mode failed: {err}")))?;
        let mut guard = Self {
            raw_mode: true,
            alt_screen: false,
            cursor_hidden: false,
        };
        let mut stdout = io::stdout();
        stdout
            .execute(EnterAlternateScreen)
            .map_err(|err| AgentError::Io(format!("enter alternate screen failed: {err}")))?;
        guard.alt_screen = true;
        stdout
            .execute(Hide)
            .map_err(|err| AgentError::Io(format!("hide cursor failed: {err}")))?;
        guard.cursor_hidden = true;
        let terminal = Terminal::new(CrosstermBackend::new(stdout))
            .map_err(|err| AgentError::Io(format!("create terminal failed: {err}")))?;
        Ok((guard, terminal))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if self.cursor_hidden {
            let _ = stdout.execute(Show);
        }
        if self.alt_screen {
            let _ = stdout.execute(LeaveAlternateScreen);
        }
        if self.raw_mode {
            let _ = disable_raw_mode();
        }
    }
}

/// Reload from disk only when forced, recovering from an error, or file stamps changed.
pub(crate) fn reload_if_changed(
    home: &Path,
    opts: &ViewOptions,
    last_fp: &mut super::source::SourceFingerprint,
    force: bool,
    had_error: bool,
) -> Result<Option<LoadedView>, AgentError> {
    let current_fp = compute_source_fingerprint(home, opts);
    if !force && !had_error && current_fp == *last_fp {
        return Ok(None);
    }
    let loaded = load_view(home, opts)?;
    *last_fp = current_fp;
    Ok(Some(loaded))
}

/// Run the live-refresh terminal Kanban viewer on stdout's interactive TTY.
pub(crate) fn run_interactive_tui(home: &Path, opts: ViewOptions) -> Result<(), AgentError> {
    let mut last_fp = compute_source_fingerprint(home, &opts);
    let loaded = load_view(home, &opts)?;
    let mut state = LiveState::new(opts, loaded, true);
    let (_guard, mut terminal) = TerminalGuard::enter()?;
    run_loop_with(
        &mut terminal,
        &mut state,
        |timeout| {
            let ready = event::poll(timeout)
                .map_err(|err| AgentError::Io(format!("poll terminal events failed: {err}")))?;
            if !ready {
                return Ok(None);
            }
            event::read()
                .map(Some)
                .map_err(|err| AgentError::Io(format!("read terminal event failed: {err}")))
        },
        |current_opts, force, had_err| {
            reload_if_changed(home, current_opts, &mut last_fp, force, had_err)
        },
    )
}
