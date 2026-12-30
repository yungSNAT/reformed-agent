// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// ---------------------------------------------------------------------------
// Approval prompt: shows a risky command in full and takes the answer
// ---------------------------------------------------------------------------
//
// Only one path allows a command: every row of it has been on the screen, the user moves from
// Refuse to Allow once, and then presses Enter. Everything else drops the request, which refuses
// the command: Esc, Ctrl+C, closing the app, a window too small to read it in and a call that
// stopped waiting. An answer goes down its own request's channel, so it cannot reach another.
//
// A prompt can appear whilst the user types, so a key counts as an answer only once the prompt
// is on the screen and the keyboard has then rested. Any other key takes the choice back to Refuse,
// and Enter must rest again once the screen shows Allow once selected, so typing cannot allow a
// command. Pasted text, repeats of a held key and keys with a modifier never count. What matters is
// when a key was read, not when the interface got to it, which can be much later.
//
// The key that closed a prompt can be pressed twice or held. Enter and Esc then do nothing until
// the keyboard has rested, so they neither send nor clear what is in the composer.

use std::collections::VecDeque;

use crossterm::event::KeyModifiers;
use hermes_tools::approval::detect_dangerous_command;

use super::*;
use crate::app::ApprovalRequest;
use crate::commands::format_bootstrap_text;
use crate::theme::RatatuiColors;

/// How long the keyboard must rest after a prompt is drawn before a key can answer it.
const REST: Duration = Duration::from_millis(500);
/// The shortest pause between 2 keys that answer. Keys that come faster are pasted or held, and
/// the keyboard must then rest again.
const KEY_GAP: Duration = Duration::from_millis(100);

/// When a list that has just opened may take Enter.
pub(crate) fn list_usable_from() -> Instant {
    Instant::now() + REST
}

/// Whether an Enter was meant for the command that opened a list, which nobody has read yet.
/// The pause then starts again, as the key may be held.
pub(crate) fn enter_is_early(usable_from: &mut Option<Instant>) -> bool {
    let early =
        usable_from.is_some_and(|from| from.checked_duration_since(Instant::now()).is_some());
    if early {
        *usable_from = Some(list_usable_from());
    }
    early
}

const MAX_COLS: u16 = 100;
const MIN_COLS: u16 = 48;
const MIN_ROWS: u16 = 12;
/// The side borders, and the margin that marks a wrapped row.
const SIDE_COLS: u16 = 4;
/// The top and bottom borders, the choices and the hint.
const FRAME_ROWS: usize = 4;

const TOO_SMALL: &str = "Command refused: the window is too small to show it";
const PASTE_IGNORED: &str = "Paste ignored whilst a command waits for your answer";

/// Commands that wait for an answer, oldest first. The first one is shown.
#[derive(Default)]
pub(super) struct ApprovalPrompts {
    queue: VecDeque<Prompt>,
    /// The screen shows a prompt.
    on_screen: bool,
    /// When a prompt left the screen, or Enter or Esc last came too soon after that.
    resting_from: Option<Instant>,
    /// Whether any key or paste starts the rest again, not only Enter and Esc.
    typing_restarts_rest: bool,
}

struct Prompt {
    request: ApprovalRequest,
    /// When the prompt and its choice reached the screen, or the last key after that. No key
    /// counts before.
    last_key: Option<Instant>,
    /// The keyboard has rested since the prompt was shown, or since keys came too fast.
    rested: bool,
    /// `Allow once` is selected, not `Refuse`.
    allow: bool,
    view: View,
}

/// What of a prompt has been on the screen, in rows as wrapped at `cols`.
#[derive(Default)]
struct View {
    cols: usize,
    rows: usize,
    page: usize,
    top: usize,
    /// How many rows, from the first and without a gap, have been drawn.
    read: usize,
}

impl ApprovalPrompts {
    pub(super) fn push(&mut self, request: ApprovalRequest) {
        self.queue.push_back(Prompt {
            request,
            last_key: None,
            rested: false,
            allow: false,
            view: View::default(),
        });
    }

    pub(super) fn waiting(&self) -> bool {
        !self.queue.is_empty()
    }

    /// A frame has reached the screen, with the oldest prompt if one waits.
    pub(super) fn shown(&mut self, now: Instant) {
        let was_on_screen = std::mem::replace(&mut self.on_screen, !self.queue.is_empty());
        if let Some(prompt) = self.queue.front_mut() {
            prompt.last_key.get_or_insert(now);
            self.typing_restarts_rest = false;
        } else if was_on_screen {
            self.resting_from = Some(now);
        }
    }

    /// Makes Enter and Esc wait until the keyboard has rested after `now`.
    pub(super) fn rest_keys(&mut self, now: Instant) {
        // `now` can be when a key was read, which must not end a later rest sooner.
        self.resting_from = self.resting_from.max(Some(now));
    }

    /// Makes Enter and Esc wait after a command put text in the composer. Typing starts the rest
    /// again, so that an Enter meant for the command or for new text does not send what came back.
    pub(super) fn composer_filled(&mut self, now: Instant) {
        self.rest_keys(now);
        self.typing_restarts_rest = true;
    }

    /// Whether the keyboard had rested at `read_at`. If not, the rest starts again.
    fn keys_rested(&mut self, read_at: Instant) -> bool {
        let rested = self
            .resting_from
            .is_none_or(|from| read_at.saturating_duration_since(from) >= REST);
        if !rested {
            self.rest_keys(read_at);
        }
        rested
    }

    fn drop_abandoned(&mut self) {
        self.queue.retain(|prompt| !prompt.request.is_abandoned());
    }

    fn on_key(&mut self, key: KeyEvent, read_at: Instant) {
        self.drop_abandoned();
        let Some(prompt) = self.queue.front_mut() else {
            return;
        };
        let plain = key.modifiers.is_empty()
            || (key.code == KeyCode::BackTab && key.modifiers == KeyModifiers::SHIFT);
        let answers = prompt.keyboard_rested(read_at) && plain && key.kind == KeyEventKind::Press;
        let view = &mut prompt.view;
        match key.code {
            KeyCode::Up => view.top = view.top.saturating_sub(1),
            KeyCode::Down => view.top = view.top.saturating_add(1),
            KeyCode::PageUp => view.top = view.top.saturating_sub(view.page),
            KeyCode::PageDown => view.top = view.top.saturating_add(view.page),
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab if answers => {
                prompt.allow = !prompt.allow && prompt.view.read_in_full();
                prompt.rested = !prompt.allow;
                if prompt.allow {
                    // Enter counts only once the screen shows this choice.
                    prompt.last_key = None;
                }
            }
            KeyCode::Enter if answers => self.confirm(),
            KeyCode::Esc if answers => {
                self.queue.pop_front();
            }
            // Too soon. The choice stays, and the keyboard must rest before the next one.
            KeyCode::Enter => {}
            _ => {
                prompt.allow = false;
                prompt.rested = false;
            }
        }
    }

    /// Takes the selected answer. Dropping a prompt refuses its command.
    fn confirm(&mut self) {
        if let Some(prompt) = self.queue.pop_front().filter(|prompt| prompt.allow) {
            prompt.request.allow_once();
        }
    }
}

impl Prompt {
    /// Whether a key read at `read_at` was pressed for this prompt, not typed ahead, pasted or held.
    fn keyboard_rested(&mut self, read_at: Instant) -> bool {
        let Some(last) = self.last_key else {
            return false;
        };
        self.last_key = Some(last.max(read_at));
        let pause = if self.rested { KEY_GAP } else { REST };
        self.rested = read_at.saturating_duration_since(last) >= pause;
        self.rested
    }

    /// Notes that the rows that fit `page` are drawn. Text wrapped anew must be read anew. No key
    /// from before this frame may use a choice that it changes or makes possible.
    fn drawn(&mut self, cols: usize, rows: usize, page: usize) {
        if self.view.cols != cols {
            self.allow = false;
            self.rested = false;
            self.last_key = None;
            self.view = View {
                cols,
                ..View::default()
            };
        }
        let was_read = self.view.read_in_full();
        let view = &mut self.view;
        view.rows = rows;
        view.page = page;
        view.top = view.top.min(rows.saturating_sub(page));
        if view.top <= view.read {
            view.read = view.read.max(rows.min(view.top + page));
        }
        if !was_read && view.read_in_full() {
            self.last_key = None;
        }
    }

    /// The choices, with the selected one marked, and what the keys do.
    fn footer(&self, colors: &RatatuiColors, base: Style) -> [Line<'static>; 2] {
        let choice = |label: &str, selected: bool| {
            if selected {
                let style = colors.selection_style().add_modifier(Modifier::BOLD);
                Span::styled(format!(" ▶ {label} "), style)
            } else {
                Span::styled(format!("   {label} "), base)
            }
        };
        let hint = if self.view.read_in_full() {
            "Tab choose • Enter confirm • Esc refuse".to_string()
        } else {
            let View { read, rows, .. } = self.view;
            format!("Read {read} of {rows} rows • ↓ PgDn • Esc refuse")
        };
        [
            Line::from(vec![
                choice("Refuse", !self.allow),
                choice("Allow once", self.allow),
            ]),
            Line::styled(hint, Style::default().fg(colors.status_bar_dim)),
        ]
    }
}

impl View {
    fn read_in_full(&self) -> bool {
        self.read >= self.rows
    }
}

/// Gives `event`, read at `read_at`, to the prompt, if one waits. Returns it when the interface must
/// act on it too.
pub(super) fn intercept(
    event: TerminalEvent,
    state: &mut TuiState,
    read_at: Instant,
) -> Option<TerminalEvent> {
    if state.approvals.queue.is_empty() {
        let must_rest = matches!(&event, TerminalEvent::Key(key)
            if key.code == KeyCode::Esc || is_submit_shortcut(key, &state.input));
        let counts = must_rest
            || state.approvals.typing_restarts_rest
                && matches!(
                    event,
                    TerminalEvent::Key(_) | TerminalEvent::Paste(_) | TerminalEvent::Typed(_)
                );
        let rested = !counts || state.approvals.keys_rested(read_at);
        return (!must_rest || rested).then_some(event);
    }
    match event {
        TerminalEvent::Key(key) if is_ctrl_c(&key) => {
            state.approvals.queue.clear();
            // With no turn to stop, Ctrl+C would close the app.
            state.processing.then_some(TerminalEvent::Key(key))
        }
        TerminalEvent::Key(key) => {
            state.approvals.on_key(key, read_at);
            None
        }
        // Each character counts as the key that typed it.
        TerminalEvent::Typed(text) => {
            for ch in text.chars() {
                let key = KeyEvent::from(KeyCode::Char(ch));
                state.approvals.on_key(key, read_at);
            }
            None
        }
        // A paste counts as a key that answers nothing.
        TerminalEvent::Paste(_) => {
            state.approvals.on_key(KeyCode::Null.into(), read_at);
            state.status_message = PASTE_IGNORED.to_string();
            None
        }
        TerminalEvent::Interrupt | TerminalEvent::Shutdown => {
            state.approvals.queue.clear();
            Some(event)
        }
        other => Some(other),
    }
}

/// Draws the oldest prompt over the frame, or refuses every command when it could not be read.
pub(super) fn render(frame: &mut Frame, state: &mut TuiState, theme: &Theme) {
    state.approvals.drop_abandoned();
    let waiting = state.approvals.queue.len();
    let Some(prompt) = state.approvals.queue.front_mut() else {
        return;
    };
    let area = frame.area();
    if area.width < MIN_COLS || area.height < MIN_ROWS {
        state.approvals.queue.clear();
        state.status_message = TOO_SMALL.to_string();
        return;
    }

    let colors = theme.colors.to_ratatui_colors();
    let width = area.width.min(MAX_COLS);
    let cols = usize::from(width.saturating_sub(SIDE_COLS));
    let rows = rows(&prompt.request, cols, &colors);
    let height = u16::try_from(rows.len().saturating_add(FRAME_ROWS))
        .unwrap_or(u16::MAX)
        .min(area.height);
    let popup = area.centered(Constraint::Length(width), Constraint::Length(height));
    let base = Style::default()
        .fg(colors.status_bar_text)
        .bg(colors.status_bar_bg);
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" Allow this command? 1 of {waiting} "))
        .style(base)
        .border_style(Style::default().fg(colors.status_bar_strong));
    let [body, choices, hint] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(block.inner(popup));

    let page = usize::from(body.height);
    prompt.drawn(cols, rows.len(), page);
    let shown: Vec<_> = rows.into_iter().skip(prompt.view.top).take(page).collect();
    let [choices_line, hint_line] = prompt.footer(&colors, base);

    frame.render_widget(Clear, popup);
    frame.render_widget(block, popup);
    frame.render_widget(Paragraph::new(shown), body);
    frame.render_widget(choices_line, choices);
    frame.render_widget(hint_line, hint);
    // The composer's cursor would show through.
    frame.set_cursor_position(choices.as_position());
}

/// Everything the call would run with, each value under its heading and wrapped at `cols`.
fn rows(request: &ApprovalRequest, cols: usize, colors: &RatatuiColors) -> Vec<Line<'static>> {
    let mut others = request.params.as_object().cloned().unwrap_or_default();
    // The tool ignores these unless they are text, so anything else stays with the settings.
    let mut take = |name: &str| {
        let text = others.get(name)?.as_str()?.to_string();
        others.remove(name);
        Some(text)
    };
    let command = take("command").unwrap_or_default();
    take("workdir");
    let input = take("stdin_data");
    let mut reasons: Vec<_> = [Some(&command), input.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|text| detect_dangerous_command(text))
        .map(|finding| finding.description)
        .collect();
    reasons.dedup();
    if reasons.is_empty() {
        reasons.push("it matches a rule for risky commands".to_string());
    }
    let mut sections = vec![
        ("Reason", reasons.join("\n")),
        ("Folder", request.folder.clone()),
        ("Command", command),
    ];
    sections.extend(input.map(|input| ("Input", input)));
    if !others.is_empty() {
        let settings: Vec<_> = others
            .iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect();
        sections.push(("Also sent with the call", settings.join("\n")));
    }

    let heading = Style::default()
        .fg(colors.accent)
        .add_modifier(Modifier::BOLD);
    let mut rows = Vec::new();
    for (name, text) in sections {
        rows.push(Line::styled(name, heading));
        for line in text.split('\n') {
            // A wrapped row is marked, so it cannot pass for a line of its own.
            let mut margin = "  ";
            for row in wrap(&format_bootstrap_text(line), cols) {
                rows.push(Line::from(format!("{margin}{row}")));
                margin = "↪ ";
            }
        }
    }
    rows
}

/// `text` cut into rows of at most `cols` columns, with every character kept.
fn wrap(text: &str, cols: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let wide = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + wide > cols {
            rows.push(std::mem::take(&mut row));
            used = 0;
        }
        row.push(ch);
        used += wide;
    }
    rows.push(row);
    rows
}

#[cfg(test)]
#[path = "tests/approval_prompt_contract.rs"]
mod tests;
