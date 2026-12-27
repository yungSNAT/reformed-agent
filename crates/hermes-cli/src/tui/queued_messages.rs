// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// ---------------------------------------------------------------------------
// Queued messages: what the user sends whilst a reply runs
// ---------------------------------------------------------------------------
//
// Enter during a reply queues the message. A reply that ends normally sends the oldest one as the
// next turn. After Ctrl+C or a failed reply they wait until the user presses Enter on an empty
// composer. `/steer <text>`, or plain text when `display.busy_input_mode` is `steer`, goes to the
// running reply instead, and waits with the others if the reply ends before the agent reads it.
//
// The unsent draft of the session holds the waiting messages and the composer's text, so closing
// the app keeps them. A message belongs to the conversation it was typed in and never goes to
// another one.

use std::collections::VecDeque;

use crossterm::event::KeyModifiers;
use hermes_core::MessageRole;

use super::*;

const PREVIEW_CHARS: usize = 20;

const STILL_PROCESSING: &str = "Still processing previous request… wait for completion.";
const QUEUED: &str = "Your message waits. It is sent when this reply ends.";
const REDIRECTED: &str =
    "The agent reads this after its next tool call. If it makes none, it is your next message.";
const REDIRECT_REFUSED: &str = "This reply cannot be redirected, so your message waits.";
const REDIRECT_LATE: &str =
    "The reply ended before the agent read your redirect. It is now your next message.";
const TAKEN_BACK: &str = "Message taken back for editing.";
const BACK_IN_COMPOSER: &str =
    "The conversation changed. The messages that waited are in the composer; nothing was sent.";
const LEFT_BEHIND: &str =
    "The messages that waited were not sent. They are the unsent draft of the earlier conversation.";

/// Messages that wait to be sent.
#[derive(Default)]
pub(super) struct QueuedMessages {
    /// Oldest first. None starts with `/`, so none can run as a command.
    waiting: VecDeque<String>,
    /// The oldest message may be sent now.
    release: bool,
}

impl QueuedMessages {
    /// Lets the oldest message go. Returns `false` when none waits.
    pub(super) fn send_oldest(&mut self) -> bool {
        self.release = !self.waiting.is_empty();
        self.release
    }
}

/// Enter whilst a reply runs: queues the message or redirects the reply. Commands are refused.
pub(super) fn submit_during_reply(app: &App, state: &mut TuiState) {
    let typed = state.input.trim();
    let (text, redirect) = match typed.split_once(char::is_whitespace) {
        Some((command, text))
            if command.eq_ignore_ascii_case("/steer")
                && !text.trim().eq_ignore_ascii_case("clear") =>
        {
            (text.trim(), true)
        }
        // Any other mode, `interrupt` included, queues.
        _ => (
            typed,
            app.config.display.normalized_busy_input_mode() == "steer",
        ),
    };
    if text.is_empty() || text.starts_with('/') {
        state.status_message = STILL_PROCESSING.to_string();
        return;
    }
    let text = text.to_string();
    // In a managed turn, a quorum voter could take the redirect and the others would miss it.
    let redirected =
        redirect && state.managed_prompt.is_none() && app.interrupt_controller.steer(&text);
    let status = match (redirected, redirect) {
        (true, _) => REDIRECTED,
        (false, true) => REDIRECT_REFUSED,
        (false, false) => QUEUED,
    };
    if redirected {
        state.push_activity(format!("↪ redirect: {}", preview(&text)));
    } else {
        state.queued.waiting.push_back(text);
    }
    state.status_message = status.to_string();
    state.input.clear();
    state.cursor_position = 0;
    state.completions.clear();
    state.completion_index = None;
    persist_tui_composer_draft(app, state);
}

/// Sends the oldest message as the next turn, if it may go. It keeps its place if the turn cannot
/// start.
pub(super) fn send_next(
    app: &mut App,
    state: &mut TuiState,
    stream_tx: mpsc::UnboundedSender<Event>,
) -> Option<JoinHandle<()>> {
    if !std::mem::take(&mut state.queued.release) {
        return None;
    }
    let message = state.queued.waiting.pop_front()?;
    let task = start_turn(app, state, &message, stream_tx);
    if task.is_none() {
        state.queued.waiting.push_front(message);
    }
    persist_tui_composer_draft(app, state);
    task
}

/// Notes the end of a reply. Only one that ended normally sends the next message.
pub(super) fn reply_ended(app: &mut App, state: &mut TuiState, normally: bool) {
    if requeue_unread_redirect(app, state) {
        app.push_ui_assistant(REDIRECT_LATE);
    }
    state.queued.release = normally;
}

/// Interrupts the reply. Returns whether a redirect that the agent had not read now waits.
pub(super) fn interrupt(app: &App, state: &mut TuiState) -> bool {
    // An interrupt drops an unread redirect, so it is taken first.
    let requeued = requeue_unread_redirect(app, state);
    app.interrupt_controller.interrupt(None);
    requeued
}

/// Holds every message after Ctrl+C, even if the reply had just ended by itself.
pub(super) fn reply_stopped(app: &mut App, state: &mut TuiState, redirect_requeued: bool) {
    if redirect_requeued {
        app.push_ui_assistant(REDIRECT_LATE);
    }
    state.queued.release = false;
}

fn requeue_unread_redirect(app: &App, state: &mut TuiState) -> bool {
    let Some(text) = app.interrupt_controller.take_leftover_steer() else {
        return false;
    };
    state.queued.waiting.push_front(text);
    persist_tui_composer_draft(app, state);
    true
}

/// With an empty composer, Ctrl+X takes back the newest message. Returns whether `key` did so.
pub(super) fn handle_key(key: KeyEvent, app: &App, state: &mut TuiState) -> bool {
    if key.modifiers != KeyModifiers::CONTROL
        || key.code != KeyCode::Char('x')
        || !state.input.is_empty()
        || state.history_search_active
        || state.backtrack_edit.is_some()
    {
        return false;
    }
    let Some(message) = state.queued.waiting.pop_back() else {
        return false;
    };
    state.input = message;
    state.cursor_position = state.input.len();
    state.status_message = TAKEN_BACK.to_string();
    persist_tui_composer_draft(app, state);
    true
}

/// The waiting messages and the composer's text, as the session's unsent draft holds them.
pub(super) fn unsent_text(state: &TuiState) -> String {
    let typed = Some(&state.input).filter(|text| !text.trim().is_empty());
    let texts: Vec<_> = state
        .queued
        .waiting
        .iter()
        .chain(typed)
        .map(String::as_str)
        .collect();
    texts.join("\n\n")
}

/// The line on the composer's border: how many messages wait, the next one and the keys.
pub(super) fn summary(state: &TuiState) -> Option<String> {
    let count = state.queued.waiting.len();
    let next = preview(state.queued.waiting.front()?);
    Some(if state.processing {
        format!(" {count} waiting: {next} • Ctrl+X edit last ")
    } else {
        format!(" {count} not sent: {next} • Enter sends • Ctrl+X edit last ")
    })
}

fn preview(text: &str) -> String {
    let words: Vec<_> = text.split_whitespace().take(PREVIEW_CHARS).collect();
    truncate_chars(&words.join(" "), PREVIEW_CHARS)
}

/// What tells one conversation from another. `/reset` and `/load` keep the session id, so the
/// user's prompts count too.
pub(super) struct Conversation {
    session_id: String,
    prompts: Vec<Option<String>>,
}

impl Conversation {
    pub(super) fn of(app: &App) -> Self {
        Self {
            session_id: app.session_id.clone(),
            prompts: app
                .messages
                .iter()
                .filter(|message| message.role == MessageRole::User)
                .map(|message| message.content.clone())
                .collect(),
        }
    }

    /// Whether this is `earlier` with turns added or undone.
    fn continues(&self, earlier: &Self) -> bool {
        self.session_id == earlier.session_id
            && !self.prompts.is_empty()
            && self
                .prompts
                .iter()
                .zip(&earlier.prompts)
                .all(|(now, then)| now == then)
    }
}

/// After a command: if the conversation is no longer `earlier`, empties the queue. The messages
/// stay in the draft of the session they were typed in.
pub(super) fn settle_conversation(app: &App, state: &mut TuiState, earlier: &Conversation) {
    if state.queued.waiting.is_empty() || Conversation::of(app).continues(earlier) {
        return;
    }
    let status = if app.session_id == earlier.session_id {
        state.input = unsent_text(state);
        state.cursor_position = state.input.len();
        BACK_IN_COMPOSER
    } else {
        LEFT_BEHIND
    };
    state.queued = QueuedMessages::default();
    state.status_message = status.to_string();
    persist_tui_composer_draft(app, state);
}
