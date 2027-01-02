// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

// ---------------------------------------------------------------------------
// Event
// ---------------------------------------------------------------------------

/// Events that the TUI can process.
#[derive(Debug, Clone)]
pub enum Event {
    /// A keyboard key was pressed.
    Key(KeyEvent),
    /// The terminal was resized.
    Resize(u16, u16),
    /// An asynchronous message (e.g. from agent streaming).
    Message(String),
    /// Agent produced a streaming delta.
    StreamDelta(String),
    /// Agent produced a full stream chunk (including control metadata).
    StreamChunk(StreamChunk),
    /// Agent finished processing.
    AgentDone,
    /// Background agent run completed.
    AgentRunComplete {
        result: Result<AgentResult, String>,
        elapsed_secs: f64,
    },
    /// Background app-owned run completed. Used for slash commands and
    /// managed quorum/swarm turns that must mutate App state while keeping the
    /// render loop responsive.
    ManagedAppRunComplete {
        result: Result<Box<App>, String>,
        elapsed_secs: f64,
    },
    /// Interrupt signal (Ctrl+C).
    Interrupt,
    /// External shutdown signal (SIGINT/SIGTERM/SIGHUP).
    Shutdown,
    /// Mouse interaction.
    Mouse(MouseEvent),
    /// Terminal bracketed paste payload.
    Paste(String),
}

// ---------------------------------------------------------------------------
// InputMode
// ---------------------------------------------------------------------------

/// Current input mode for the TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    /// Normal mode: keys are interpreted as commands.
    Normal,
    /// Insert mode: keys are inserted into the input buffer.
    Insert,
    /// Command mode: entering a slash command with auto-completion.
    Command,
}

impl std::fmt::Display for InputMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InputMode::Normal => write!(f, "NORMAL"),
            InputMode::Insert => write!(f, "INSERT"),
            InputMode::Command => write!(f, "COMMAND"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewDensity {
    Compact,
    Detailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityLaneMode {
    Live,
    Cockpit,
}

#[derive(Debug, Clone)]
pub(super) enum PickerKind {
    ModelProvider,
    ModelForProvider { provider: String },
    Personality,
    Skin,
    InteractiveQuestion { prompt: String },
    Backtrack,
    SubAgents,
}

#[derive(Debug, Clone)]
pub(super) struct PickerItem {
    pub(super) label: String,
    pub(super) detail: String,
    pub(super) value: String,
}

/// Original row indices in match order for the modal and embedded pickers.
pub(crate) fn ranked_picker_indices<'a>(
    query: &str,
    rows: impl ExactSizeIterator<Item = (&'a str, &'a str)>,
) -> Vec<usize> {
    use std::cmp::Reverse;

    let needle = query.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return (0..rows.len()).collect();
    }
    let mut ranked = Vec::new();
    for (index, (label, detail)) in rows.enumerate() {
        let lower = label.to_ascii_lowercase();
        let score = if lower == needle {
            1200
        } else if lower.starts_with(&needle) {
            1000 - (lower.len().saturating_sub(needle.len()) as i32)
        } else if lower.contains(&needle) {
            850
        } else if detail.to_ascii_lowercase().contains(&needle) {
            700
        } else {
            let subseq = fuzzy_subsequence_score(&needle, &lower);
            if subseq <= 0 {
                continue;
            }
            500 + subseq
        };
        ranked.push((Reverse(score), label, index));
    }
    ranked.sort_unstable();
    ranked.into_iter().map(|(_, _, index)| index).collect()
}

#[derive(Debug, Clone)]
pub(super) struct PickerModal {
    pub(super) kind: PickerKind,
    pub(super) title: String,
    pub(super) query: String,
    pub(super) items: Vec<PickerItem>,
    pub(super) filtered_indices: Vec<usize>,
    pub(super) selected_filtered: usize,
    pub(super) page_size: usize,
    pub(super) allow_multi: bool,
    pub(super) selected_values: HashSet<String>,
}

impl PickerModal {
    pub(super) fn new(kind: PickerKind, title: impl Into<String>, items: Vec<PickerItem>) -> Self {
        let mut this = Self {
            kind,
            title: title.into(),
            query: String::new(),
            items,
            filtered_indices: Vec::new(),
            selected_filtered: 0,
            page_size: 10,
            allow_multi: false,
            selected_values: HashSet::new(),
        };
        this.refresh_filter();
        this
    }

    pub(super) fn refresh_filter(&mut self) {
        let rows = self
            .items
            .iter()
            .map(|item| (item.label.as_str(), item.detail.as_str()));
        self.filtered_indices = ranked_picker_indices(&self.query, rows);
        if self.filtered_indices.is_empty() {
            self.selected_filtered = 0;
        } else if self.selected_filtered >= self.filtered_indices.len() {
            self.selected_filtered = self.filtered_indices.len() - 1;
        }
    }

    pub(super) fn selected_item(&self) -> Option<&PickerItem> {
        let idx = self.filtered_indices.get(self.selected_filtered).copied()?;
        self.items.get(idx)
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        if self.filtered_indices.is_empty() {
            self.selected_filtered = 0;
            return;
        }
        let len = self.filtered_indices.len() as isize;
        let mut next = self.selected_filtered as isize + delta;
        while next < 0 {
            next += len;
        }
        next %= len;
        self.selected_filtered = next as usize;
    }

    pub(super) fn page_move(&mut self, pages: isize) {
        let step = self.page_size.max(1) as isize;
        self.move_selection(pages * step);
    }

    pub(super) fn visible_window(&self) -> (usize, usize) {
        if self.filtered_indices.is_empty() {
            return (0, 0);
        }
        let rows = self.page_size.max(1);
        let mut start = 0usize;
        if self.selected_filtered >= rows {
            start = self.selected_filtered + 1 - rows;
        }
        let end = (start + rows).min(self.filtered_indices.len());
        (start, end)
    }

    pub(super) fn toggle_selected(&mut self) {
        if !self.allow_multi {
            return;
        }
        if let Some(value) = self.selected_item().map(|item| item.value.clone()) {
            if !self.selected_values.insert(value.clone()) {
                self.selected_values.remove(&value);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum StreamCacheMode {
    #[default]
    Empty,
    Incremental,
    FullFallback,
}

#[derive(Debug, Clone, Default)]
pub(super) struct StreamRenderCache {
    pub(super) mode: StreamCacheMode,
    pub(super) style_fp: u64,
    pub(super) last_stream_len: usize,
    pub(super) parsed_prefix: String,
    pub(super) in_code_block: bool,
    pub(super) code_lang: String,
    pub(super) hidden_scaffold_lines: usize,
    pub(super) total_committed_logical: usize,
    pub(super) first_shown_committed: usize,
    pub(super) header_rows: usize,
    pub(super) trim_notice_rows: usize,
    pub(super) committed_visual_rows: usize,
    pub(super) shown_committed_row_counts: std::collections::VecDeque<usize>,
    pub(super) footer_rows: Vec<Line<'static>>,
}

impl StreamRenderCache {
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug, Clone, Default)]
pub(super) struct TranscriptCache {
    pub(super) history_fingerprint: u64,
    pub(super) history_style_fingerprint: u64,
    pub(super) width: u16,
    /// Cached rendered rows for committed history messages only.
    pub(super) lines: Vec<Line<'static>>,
    pub(super) total_messages: usize,
    pub(super) rendered_messages: usize,
    pub(super) message_fingerprints: Vec<u64>,
    /// Cached rendered rows for the volatile streaming block or empty placeholder.
    pub(super) stream_lines: Vec<Line<'static>>,
    pub(super) stream_fingerprint: u64,
    pub(super) stream_style_fingerprint: u64,
    pub(super) stream_len: usize,
    pub(super) stream_active: bool,
    pub(super) stream_has_history: bool,
    pub(super) stream_width: u16,
    pub(super) stream_render: StreamRenderCache,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ModalAction {
    None,
    Close,
    Confirm,
    DisconnectProvider,
}

// ---------------------------------------------------------------------------
// Tui
// ---------------------------------------------------------------------------

/// The terminal UI wrapper.
///
/// Owns the ratatui Terminal and provides methods for rendering,
/// event handling, and theme management.
pub struct Tui {
    /// The ratatui terminal backend.
    pub terminal: ratatui::Terminal<CrosstermBackend<Stdout>>,
    /// Channel receiver for control/UI events (keys, mouse, resize, app control).
    pub events: mpsc::UnboundedReceiver<Event>,
    /// Channel receiver for high-volume stream events (tokens/chunks).
    pub stream_events: mpsc::UnboundedReceiver<Event>,
    /// Channel sender for control/UI events.
    pub(super) event_sender: mpsc::UnboundedSender<Event>,
    /// Channel sender for stream events.
    pub(super) stream_sender: mpsc::UnboundedSender<Event>,
    /// The active color theme.
    pub(super) theme: Theme,
    /// Whether terminal cleanup has already run.
    pub(super) restored: bool,
    /// Whether mouse capture is currently enabled on the terminal backend.
    pub(super) mouse_capture_enabled: bool,
}

impl Tui {
    /// Create a new Tui instance, initializing the terminal.
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let backend = CrosstermBackend::new(Self::enter_screen()?);
        let terminal = ratatui::Terminal::new(backend)?;
        let (event_sender, event_receiver) = mpsc::unbounded_channel();
        let (stream_sender, stream_receiver) = mpsc::unbounded_channel();
        let requested_theme = crate::skin_engine::active_skin_name();
        Ok(Self {
            terminal,
            events: event_receiver,
            stream_events: stream_receiver,
            event_sender,
            stream_sender,
            theme: crate::skin_engine::resolve_theme(&requested_theme),
            restored: false,
            mouse_capture_enabled: false,
        })
    }

    /// Takes over the terminal; [`Self::restore`] gives it back.
    fn enter_screen() -> std::io::Result<Stdout> {
        enable_raw_mode()?;
        let mut stdout = std::io::stdout();
        stdout.execute(EnableBracketedPaste)?;
        stdout.execute(EnterAlternateScreen)?;
        // Do not ask for the Kitty keyboard protocol here. It reports Ctrl+C on a Cyrillic layout
        // as Ctrl+с, and crossterm drops the Latin letter.
        Ok(stdout)
    }

    /// Runs `program` with the whole terminal, then takes the terminal back. The next frame draws
    /// every cell.
    pub(super) fn hand_over<T>(
        &mut self,
        program: impl FnOnce() -> T,
    ) -> Result<T, Box<dyn std::error::Error>> {
        let _keys = crate::checklist::EmbeddedPickerGuard::enter();
        self.restore()?;
        let result = program();
        Self::enter_screen()?;
        self.restored = false;
        Ok(result)
    }

    pub fn set_mouse_capture(&mut self, enabled: bool) -> Result<(), Box<dyn std::error::Error>> {
        if self.mouse_capture_enabled == enabled {
            return Ok(());
        }
        if enabled {
            self.terminal.backend_mut().execute(EnableMouseCapture)?;
        } else {
            self.terminal.backend_mut().execute(DisableMouseCapture)?;
        }
        self.mouse_capture_enabled = enabled;
        Ok(())
    }

    /// Restore the terminal to its original state.
    pub fn restore(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if self.restored {
            return Ok(());
        }
        disable_raw_mode()?;
        if self.mouse_capture_enabled {
            self.terminal.backend_mut().execute(DisableMouseCapture)?;
            self.mouse_capture_enabled = false;
        }
        self.terminal.backend_mut().execute(DisableBracketedPaste)?;
        self.terminal.backend_mut().execute(LeaveAlternateScreen)?;
        self.terminal.show_cursor()?;
        let mut stdout = std::io::stdout();
        let _ = stdout.execute(ResetColor);
        let _ = stdout.flush();
        self.restored = true;
        Ok(())
    }

    /// Get a sender for injecting events (used by async tasks).
    pub fn event_sender(&self) -> mpsc::UnboundedSender<Event> {
        self.event_sender.clone()
    }

    /// Get a sender for injecting high-volume stream events.
    pub fn stream_sender(&self) -> mpsc::UnboundedSender<Event> {
        self.stream_sender.clone()
    }

    /// Set the active theme.
    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
    }

    /// Get a reference to the current theme.
    pub fn theme(&self) -> &Theme {
        &self.theme
    }
}

impl Drop for Tui {
    fn drop(&mut self) {
        if self.restored {
            return;
        }
        let _ = disable_raw_mode();
        let mut stdout = std::io::stdout();
        let _ = stdout.execute(DisableBracketedPaste);
        let _ = stdout.execute(DisableMouseCapture);
        let _ = stdout.execute(LeaveAlternateScreen);
        let _ = stdout.execute(ResetColor);
        let _ = stdout.execute(Show);
        let _ = stdout.flush();
        self.restored = true;
    }
}

pub(super) async fn abort_and_join_task(task: &mut Option<JoinHandle<()>>) {
    if let Some(handle) = task.take() {
        handle.abort();
        let _ = handle.await;
    }
}
