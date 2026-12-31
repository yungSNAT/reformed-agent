// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// ---------------------------------------------------------------------------
// Queued messages: what the user sends whilst a reply runs
// ---------------------------------------------------------------------------
//
// Enter during a reply queues the message. A reply that ends normally sends the oldest one as the
// next turn. After Ctrl+C or a failed reply they wait until the user presses Enter on an empty
// composer. `/steer <text>`, or plain text when `display.busy_input_mode` is `steer`, goes to the
// running reply instead, and waits with the others if the reply ends before the agent reads it or
// does not leave it in the conversation. `/stop` stops the reply as Ctrl+C does, and `/agents` opens
// a list to look at. Other slash commands are refused and stay in the composer.
// A message that starts with a file path is not a command, so it waits like any other.
//
// The unsent draft of the session holds the redirects of a running reply, the waiting messages and
// the composer's text, so closing the app keeps them. A message belongs to the conversation it was typed in and never goes to
// another one.

use std::collections::VecDeque;

use crossterm::event::KeyModifiers;
use hermes_agent::STEER_MARKER_OPEN;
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
const REDIRECT_NOT_KEPT: &str =
    "This reply left your redirect out of the conversation. It waits first in line until you press Enter.";
const TAKEN_BACK: &str = "Message taken back for editing.";
const BACK_IN_COMPOSER: &str =
    "The conversation changed. The messages that waited are in the composer; nothing was sent.";
const LEFT_BEHIND: &str =
    "The messages that waited were not sent. They are the unsent draft of the earlier conversation.";
const NOT_SAVED: &str =
    "The messages that waited could not be saved. They are in the composer; nothing was sent.";

/// Messages that wait to be sent.
#[derive(Default)]
pub(super) struct QueuedMessages {
    /// Oldest first. `commands::is_slash_command` refuses commands here and picks them out again
    /// when a message is sent, so none of these can run as a command.
    waiting: VecDeque<String>,
    /// What the running reply accepted as redirects, oldest first. Only the conversation that the
    /// reply leaves can hold them, and a reply that fails leaves none.
    redirects: Vec<String>,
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

/// Enter whilst a reply runs: queues the message or redirects the reply. Commands are refused, but
/// for the list of sub-agents.
pub(super) fn submit_during_reply(app: &mut App, state: &mut TuiState) {
    if sub_agent_list::is_list_command(&state.input) {
        sub_agent_list::open(state, app);
        state.take_message(app);
        persist_tui_composer_draft(app, state);
        return;
    }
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
    if text.is_empty() || commands::is_slash_command(text, Some(&app.config)) {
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
        state.queued.redirects.push(text);
    } else {
        state.queued.waiting.push_back(text);
    }
    state.status_message = status.to_string();
    state.take_message(app);
    state.forget_edits();
    persist_tui_composer_draft(app, state);
}

/// Enter on `/stop` whilst a reply runs: stops the reply as Ctrl+C does and takes the command out of
/// the composer. Returns whether it did so.
pub(super) async fn submit_stop(
    app: &mut App,
    state: &mut TuiState,
    active_agent_task: &mut Option<JoinHandle<()>>,
    stream_events: &mut mpsc::UnboundedReceiver<Event>,
) -> bool {
    if !state.processing || !state.input.trim().eq_ignore_ascii_case("/stop") {
        return false;
    }
    state.take_message(app);
    let stopped = stop_running_turn(app, state, active_agent_task, stream_events).await;
    let now = Instant::now();
    state.stopped_at = Some(now);
    // A second Enter must not send the oldest waiting message or the text that came back.
    state.approvals.rest_keys(now);
    stopped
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

/// Forgets the redirects that the conversation of a finished `run` holds.
pub(super) fn forget_kept_redirects(state: &mut TuiState, run: &AgentResult) {
    let transcripts = run.compressed_transcripts.iter().flatten();
    let given: Vec<_> = transcripts
        .chain(&run.messages)
        .filter_map(|message| message.content.as_deref())
        .flat_map(|text| text.split(STEER_MARKER_OPEN).skip(1))
        .collect();
    let redirects = &mut state.queued.redirects;
    redirects.retain(|redirect| !given.iter().any(|text| text.contains(redirect)));
}

/// Notes the end of a reply. Only one that ended normally sends the next message.
pub(super) fn reply_ended(app: &mut App, state: &mut TuiState, normally: bool) {
    let requeued = requeue_unread_redirect(app, state);
    let returned = return_redirects(app, state, requeued);
    state.queued.release = normally && !returned;
}

/// Interrupts the reply. Returns whether a redirect that the agent had not read now waits.
pub(super) fn interrupt(app: &App, state: &mut TuiState) -> bool {
    // Closing passes here first, and the rest of it can take long enough to be cut short.
    state.draft_saver.save_typed();
    // An interrupt drops an unread redirect, so it is taken first.
    let requeued = requeue_unread_redirect(app, state);
    app.interrupt_controller.interrupt(None);
    requeued
}

/// Holds every message after Ctrl+C, even if the reply had just ended by itself.
pub(super) fn reply_stopped(app: &mut App, state: &mut TuiState, redirect_requeued: bool) {
    return_redirects(app, state, redirect_requeued);
    state.queued.release = false;
}

/// Puts the redirects that are left ahead of every message, and says what became of the redirects.
/// Returns whether any was left. The agent may have acted on those, so they must not go by
/// themselves.
fn return_redirects(app: &mut App, state: &mut TuiState, requeued: bool) -> bool {
    let left = std::mem::take(&mut state.queued.redirects);
    let returned = !left.is_empty();
    for text in left.into_iter().rev() {
        state.queued.waiting.push_front(text);
    }
    if returned {
        app.push_ui_assistant(REDIRECT_NOT_KEPT);
    } else if requeued {
        app.push_ui_assistant(REDIRECT_LATE);
    }
    persist_tui_composer_draft(app, state);
    returned
}

fn requeue_unread_redirect(app: &App, state: &mut TuiState) -> bool {
    let Some(text) = app.interrupt_controller.take_leftover_steer() else {
        return false;
    };
    // The unread text is the newest redirects, joined by line breaks.
    let redirects = &mut state.queued.redirects;
    let mut unread = text.as_str();
    while let Some(older) = redirects
        .last()
        .and_then(|newest| unread.strip_suffix(newest.as_str()))
    {
        redirects.pop();
        unread = older.trim_end_matches('\n');
    }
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
        || state.mode == InputMode::Normal
        || state.backtrack_edit.is_some()
    {
        return false;
    }
    let Some(message) = state.queued.waiting.pop_back() else {
        return false;
    };
    state.recall(message);
    state.forget_edits();
    state.status_message = TAKEN_BACK.to_string();
    persist_tui_composer_draft(app, state);
    true
}

/// The redirects of a running reply, the waiting messages and the composer's unsent text, as the
/// session's unsent draft holds them.
pub(super) fn unsent_text(state: &TuiState) -> String {
    let texts: Vec<_> = state
        .queued
        .redirects
        .iter()
        .chain(&state.queued.waiting)
        .map(String::as_str)
        .chain(state.unsent_box_texts())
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

/// What tells one conversation from another. `/reset` keeps the session id, so the user's
/// prompts count too.
pub(super) struct Conversation {
    pub(super) session_id: String,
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

    /// Whether this is `earlier`, unchanged or with turns added or undone.
    fn continues(&self, earlier: &Self) -> bool {
        let shared = self.prompts.len().min(earlier.prompts.len());
        self.session_id == earlier.session_id
            && self.prompts[..shared] == earlier.prompts[..shared]
            && self.prompts.is_empty() == earlier.prompts.is_empty()
    }
}

/// After a command: if the conversation is no longer `earlier`, empties the queue. The messages
/// stay in the draft of the session they were typed in, or go to the composer when that is the
/// composer's draft or was not saved.
pub(super) fn settle_conversation(
    app: &App,
    state: &mut TuiState,
    earlier: &Conversation,
    draft_saved: bool,
) {
    if state.queued.waiting.is_empty() || Conversation::of(app).continues(earlier) {
        return;
    }
    let same_session = app.session_id == earlier.session_id;
    let status = match (same_session, draft_saved) {
        (true, _) => BACK_IN_COMPOSER,
        (false, true) => LEFT_BEHIND,
        (false, false) => NOT_SAVED,
    };
    if same_session || !draft_saved {
        state.start_afresh(unsent_text(state));
    }
    state.queued = QueuedMessages::default();
    state.status_message = status.to_string();
    persist_tui_composer_draft(app, state);
}
