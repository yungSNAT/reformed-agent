// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Typed session listing, history loading, and streaming Markdown AST translation.

use std::collections::HashMap;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;

use crate::gateway::GatewayStatus;
use crate::markdown;
use crate::markdown::MAX_INPUT_BYTES;
use crate::markdown::MarkdownBlock;
use crate::onboarding::OnboardingStatus;
use crate::rpc::GatewayNotification;
use crate::so_far;

/// Tauri event name emitted for live streaming assistant tokens and disconnect notices.
pub const CHAT_STREAM_EVENT: &str = "desktop://chat-stream";
/// Default page size requested from `session.list`.
pub const DEFAULT_SESSION_LIMIT: u32 = 50;
/// Maximum page size allowed by `hermes-desktop-gateway` `session.list`.
pub const MAX_SESSION_LIMIT: u32 = 200;

const MAX_ACTIVE_STREAMS: usize = 32;
const MAX_TOOL_ID_BYTES: usize = 128;
const MAX_TOOL_NAME_BYTES: usize = 64;
// The gateway sends at most 200 and 400 characters, of up to 4 bytes each.
const MAX_TOOL_CONTEXT_BYTES: usize = 800;
const MAX_TOOL_RESULT_BYTES: usize = 1600;
/// What the agent streams before it sends a part of its reply again from the start.
const RECONNECT_NOTICE: &str = "[connection dropped mid tool-call; reconnecting...]";

/// Summary row for one stored session returned by `session.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub preview: String,
    #[serde(default)]
    pub started_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub message_count: usize,
    #[serde(default)]
    pub source: String,
}

/// Paginated session list returned by `list_sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListPage {
    pub sessions: Vec<SessionSummary>,
    pub next_offset: Option<usize>,
}

/// Transcript speaker role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    User,
    Assistant,
    System,
    Error,
}

/// Lifecycle state of one transcript message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageStatus {
    Streaming,
    Complete,
    Interrupted,
    Failed,
    /// A person's message that waits for an earlier reply to end.
    Queued,
}

/// Transcript message pre-rendered in Rust into XSS-safe Markdown AST blocks. A message from the
/// person has no blocks, because it is not read as Markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessageView {
    pub id: String,
    pub role: MessageRole,
    pub content: String,
    pub blocks: Vec<MarkdownBlock>,
    pub status: MessageStatus,
    /// Names the reply that a waiting message will get.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_id: Option<String>,
}

/// Full loaded session transcript returned by `load_session_history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHistory {
    pub session_id: String,
    pub messages: Vec<ChatMessageView>,
    pub message_count: usize,
    pub running: bool,
}

/// The status of a message whose arrival the gateway did not confirm.
pub(crate) const UNCONFIRMED: &str = "unconfirmed";
/// The status of a message that was not sent, because its chat still replies. The page keeps it.
const HELD: &str = "held";
/// As `HELD`, for a message whose chat waits for the reply in another chat.
const HELD_ELSEWHERE: &str = "held_elsewhere";

/// Receipt returned by `send_message`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendMessageAck {
    pub session_id: String,
    pub submission_id: String,
    pub admission_id: Option<String>,
    /// The gateway's own status, `unconfirmed`, `held` or `held_elsewhere`.
    pub status: String,
}

/// Confirmation returned by `cancel_turn`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelTurnAck {
    pub session_id: String,
    /// `false` when the reply had ended before the request arrived.
    pub cancelled: bool,
}

/// Combined state returned by `connect_gateway`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectOutcome {
    pub status: GatewayStatus,
    pub replay_epoch: String,
    pub sessions: Vec<SessionSummary>,
    pub next_offset: Option<usize>,
    pub active_session: Option<SessionHistory>,
    pub onboarding: OnboardingStatus,
}

/// Progress of one tool call, as far as the gateway reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolCallState {
    Running,
    Done,
    Failed,
}

/// Live streaming event emitted over Tauri IPC (`CHAT_STREAM_EVENT`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamEvent {
    ApprovalRequest {
        replay_epoch: String,
        session_id: String,
        request_id: String,
        command: String,
        folder: String,
        reasons: Vec<String>,
        settings: Option<String>,
    },
    ApprovalClosed {
        session_id: String,
        request_id: String,
    },
    MessageStart {
        session_id: String,
        message_id: String,
        seq: Option<u64>,
    },
    MessageDelta {
        session_id: String,
        message_id: String,
        /// The whole reply so far, because the page can miss a piece whilst it opens the chat.
        content: String,
        blocks: Vec<MarkdownBlock>,
        seq: Option<u64>,
    },
    MessageComplete {
        session_id: String,
        message_id: String,
        content: String,
        blocks: Vec<MarkdownBlock>,
        status: MessageStatus,
        error: Option<String>,
        warning: Option<String>,
        reply_saved: bool,
        seq: Option<u64>,
    },
    ToolCall {
        session_id: String,
        message_id: String,
        tool_id: String,
        name: String,
        context: String,
        state: ToolCallState,
        result: String,
    },
    GatewayDisconnected,
}

/// Clamps an optional `session.list` page size into `1..=MAX_SESSION_LIMIT`.
#[must_use]
pub fn clamp_session_limit(limit: Option<u32>) -> u32 {
    limit
        .unwrap_or(DEFAULT_SESSION_LIMIT)
        .clamp(1, MAX_SESSION_LIMIT)
}

/// Parses a `session.list` JSON-RPC result into a typed page.
pub fn parse_session_list(value: Value) -> Result<SessionListPage, String> {
    let mut page: SessionListPage = serde_json::from_value(value).map_err(|err| {
        format!("The gateway sent a list of chats that this app cannot read: {err}")
    })?;
    for session in &mut page.sessions {
        // A preview is 1 short line, which can end in the middle of the path.
        if let Some(end) = session.preview.find(&format!(" {IMAGE_PATH}")) {
            session.preview.truncate(end);
        }
    }
    Ok(page)
}

/// Parses a `session.resume` or `session.create` JSON-RPC result and renders every message but
/// the person's own through the Rust XSS-safe Markdown AST parser.
pub fn parse_session_history(fallback_id: &str, value: Value) -> Result<SessionHistory, String> {
    let session_id = value["session_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id)
        .to_owned();
    if session_id != fallback_id {
        return Err("The gateway returned a different session.".to_owned());
    }
    let running = value["running"].as_bool().unwrap_or(false);
    let raw_messages = value["messages"]
        .as_array()
        .ok_or_else(|| "The gateway opened this chat but did not send its messages.".to_owned())?;

    let mut messages = Vec::with_capacity(raw_messages.len());
    for (idx, row) in raw_messages.iter().enumerate() {
        let message = parse_message_row(idx, row);
        // The model can call a tool without writing anything, which leaves nothing to show.
        if message.role != MessageRole::Assistant || !message.content.trim().is_empty() {
            messages.push(message);
        }
    }
    let message_count = value["message_count"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(messages.len());
    let pending = value["pending"].as_array().into_iter().flatten();
    for admission in pending {
        // The prompt write may still be in flight. Only its actual history row
        // replaces the pending bubble, even if the previous prompt was identical.
        let saved = admission["status"] == "started"
            && admission["prompt_message_id"].as_u64().is_some_and(|id| {
                raw_messages
                    .last()
                    .is_some_and(|row| row["role"] == "user" && row["id"] == id)
            });
        let prompt = parse_pending_row(admission).filter(|_| !saved);
        for row in prompt.into_iter().chain(so_far::running_reply(admission)) {
            if !messages.iter().any(|known| known.id == row.id) {
                messages.push(row);
            }
        }
    }

    Ok(SessionHistory {
        session_id,
        messages,
        message_count,
        running,
    })
}

fn parse_message_row(idx: usize, row: &Value) -> ChatMessageView {
    let role = parse_role(row["role"].as_str().unwrap_or("assistant"));
    let raw_text = row["content"]
        .as_str()
        .or_else(|| row["text"].as_str())
        .unwrap_or_default();
    let bounded = bound_utf8(raw_text, MAX_INPUT_BYTES);
    // A person's own message shows as it was typed, so the page gets only its text.
    let (content, blocks) = if role == MessageRole::User {
        (shown_prompt(bounded), Vec::new())
    } else {
        (bounded.to_owned(), markdown::parse_blocks(bounded))
    };
    let id = row["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("msg-{idx}"), str::to_owned);

    ChatMessageView {
        id,
        role,
        content,
        blocks,
        status: MessageStatus::Complete,
        admission_id: None,
    }
}

/// A running or queued prompt absent from history. A separate notice covers unknown turns.
fn parse_pending_row(row: &Value) -> Option<ChatMessageView> {
    if !matches!(row["status"].as_str(), Some("started" | "queued")) {
        return None;
    }
    let admission_id = row["admission_id"].as_str().filter(|id| !id.is_empty());
    let id = row["input_id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .or(admission_id)?;
    // Without an admission, nothing would say that its reply has started.
    let waiting = admission_id.filter(|_| row["status"] == "queued");
    Some(ChatMessageView {
        id: format!("user-{id}"),
        role: MessageRole::User,
        content: shown_prompt(bound_utf8(row["text"].as_str()?, MAX_INPUT_BYTES)),
        blocks: Vec::new(),
        status: waiting.map_or(MessageStatus::Complete, |_| MessageStatus::Queued),
        admission_id: waiting.map(str::to_owned),
    })
}

/// How the gateway starts the line that names an image of a prompt.
const IMAGE_PATH: &str = "[Image attached at: ";

/// A person's own words. The gateway ends a prompt that has images with the path of each one, which
/// says nothing to a person, so their number stands in for them.
fn shown_prompt(text: &str) -> String {
    let Some((words, last)) = text.rsplit_once("\n\n") else {
        return text.to_owned();
    };
    if last.is_empty() || !last.lines().all(is_image_path) {
        return text.to_owned();
    }
    match last.lines().count() {
        1 => format!("{words}\n\nAttached: 1 image"),
        count => format!("{words}\n\nAttached: {count} images"),
    }
}

/// Whether the gateway wrote `line`. A person can write a similar one about a file of their own, so
/// the file must have the name that the gateway makes up.
fn is_image_path(line: &str) -> bool {
    line.strip_prefix(IMAGE_PATH)
        .and_then(|rest| rest.strip_suffix(']'))
        .and_then(|path| path.rsplit(['/', '\\']).next())
        .and_then(|name| name.strip_prefix("upload_"))
        .and_then(|name| name.split_once('.'))
        .is_some_and(|(id, _)| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn parse_role(raw: &str) -> MessageRole {
    match raw {
        "user" => MessageRole::User,
        "system" => MessageRole::System,
        "error" => MessageRole::Error,
        _ => MessageRole::Assistant,
    }
}

/// Parses a `prompt.submit` canonical admission receipt.
#[must_use]
pub fn parse_submit_ack(
    session_id: String,
    submission_id: String,
    value: &Value,
) -> SendMessageAck {
    let admission_id = value["admission_id"].as_str().map(str::to_owned);
    let status = value["status"].as_str().unwrap_or("started").to_owned();
    SendMessageAck {
        session_id,
        submission_id,
        admission_id,
        status,
    }
}

/// Says that a message was not sent, because the `replying` chat, its own or another, still replies.
pub(crate) fn held_ack(
    session_id: String,
    submission_id: String,
    replying: &str,
) -> SendMessageAck {
    let elsewhere = replying != session_id;
    let mut ack = parse_submit_ack(session_id, submission_id, &Value::Null);
    ack.status = if elsewhere { HELD_ELSEWHERE } else { HELD }.to_owned();
    ack
}

/// Extracts `(ready, reason, provider_configured)` from a `setup.status` JSON-RPC result.
#[must_use]
pub fn parse_setup_status(value: &Value) -> Option<(bool, String, bool)> {
    let ready = value.get("ready")?.as_bool()?;
    let reason = value
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or(if ready { "ready" } else { "no_model" })
        .to_owned();
    let provider_configured = value
        .get("provider_configured")
        .and_then(Value::as_bool)
        .unwrap_or(ready);
    Some((ready, reason, provider_configured))
}

/// Accumulates streaming assistant deltas and produces Rust-sanitised Markdown AST events.
#[derive(Debug, Default)]
pub struct StreamAccumulator {
    replay_epoch: String,
    in_flight: HashMap<String, so_far::Streamed>,
    active_turns: HashMap<String, String>,
    so_far: so_far::RepliesSoFar,
}

impl StreamAccumulator {
    /// Use the same epoch as the connection outcome, even if a card arrives first.
    pub(crate) fn for_connection(replay_epoch: String, so_far: so_far::RepliesSoFar) -> Self {
        Self {
            replay_epoch,
            so_far,
            ..Self::default()
        }
    }

    /// Translates one gateway notification into a WebView-safe `StreamEvent`.
    pub fn translate(&mut self, note: &GatewayNotification) -> Option<StreamEvent> {
        match note.kind.as_str() {
            "approval.request" => self.on_approval(note),
            "approval.closed" => Some(StreamEvent::ApprovalClosed {
                session_id: note.session_id.clone()?,
                request_id: note.payload["request_id"].as_str()?.to_owned(),
            }),
            "message.start" => Some(self.on_start(note)),
            "message.delta" => self.on_delta(note),
            "message.complete" => Some(self.on_complete(note)),
            "tool.start" | "tool.complete" => self.on_tool(note),
            _ => None,
        }
    }

    fn on_approval(&self, note: &GatewayNotification) -> Option<StreamEvent> {
        let payload = &note.payload;
        Some(StreamEvent::ApprovalRequest {
            replay_epoch: self.replay_epoch.clone(),
            session_id: note.session_id.clone()?,
            request_id: payload["request_id"].as_str()?.to_owned(),
            command: payload["command"].as_str()?.to_owned(),
            folder: payload["folder"].as_str()?.to_owned(),
            reasons: serde_json::from_value(payload["reasons"].clone()).ok()?,
            settings: serde_json::from_value(payload.get("settings")?.clone()).ok()?,
        })
    }

    fn ensure_capacity(&mut self, message_id: &str) {
        if self.in_flight.len() >= MAX_ACTIVE_STREAMS && !self.in_flight.contains_key(message_id) {
            self.in_flight.clear();
            self.active_turns.clear();
        }
    }

    fn remember_active_turn(&mut self, session_id: &str, message_id: &str) {
        if !session_id.is_empty() {
            self.active_turns
                .insert(session_id.to_owned(), message_id.to_owned());
        }
    }

    fn on_start(&mut self, note: &GatewayNotification) -> StreamEvent {
        let session_id = note.session_id.clone().unwrap_or_default();
        let message_id = resolve_message_id(note);
        self.ensure_capacity(&message_id);
        self.in_flight.entry(message_id.clone()).or_default();
        self.remember_active_turn(&session_id, &message_id);
        StreamEvent::MessageStart {
            session_id,
            message_id,
            seq: note.seq,
        }
    }

    /// Returns `None` for a piece that the page already has from opening the chat.
    fn on_delta(&mut self, note: &GatewayNotification) -> Option<StreamEvent> {
        let session_id = note.session_id.clone().unwrap_or_default();
        let message_id = resolve_message_id(note);
        let raw_delta = note.payload["text"].as_str().unwrap_or_default();
        let offset = note.payload["offset"].as_u64();
        self.ensure_capacity(&message_id);
        self.remember_active_turn(&session_id, &message_id);
        let streamed = self.in_flight.entry(message_id.clone()).or_default();
        let new = self.so_far.add(&message_id, offset, raw_delta, streamed);
        new.then(|| StreamEvent::MessageDelta {
            session_id,
            message_id,
            content: streamed.text.clone(),
            blocks: markdown::parse_blocks(&streamed.text),
            seq: note.seq,
        })
    }

    fn on_complete(&mut self, note: &GatewayNotification) -> StreamEvent {
        let session_id = note.session_id.clone().unwrap_or_default();
        let active_for_session = self.active_turns.remove(&session_id);
        let message_id = explicit_message_id(note)
            .or(active_for_session)
            .unwrap_or_else(|| format!("assistant-{}", note.seq.unwrap_or(0)));
        let streamed = self.in_flight.remove(&message_id);
        let accumulated = self.so_far.finish(&message_id, streamed);
        let wire_text = note.payload["text"]
            .as_str()
            .or_else(|| note.payload["content"].as_str())
            .filter(|text| !text.trim().is_empty());
        let final_text = match wire_text {
            Some(text) if !holds_whole_reply(&accumulated, text) => {
                bound_utf8(text, MAX_INPUT_BYTES).to_owned()
            }
            _ => accumulated,
        };
        let blocks = markdown::parse_blocks(&final_text);
        let status = parse_completion_status(note.payload["status"].as_str().unwrap_or("complete"));
        let error = note.payload["error"].as_str().map(str::to_owned);
        let warning = note.payload["warning"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let reply_saved = note.payload["reply_saved"].as_bool().unwrap_or(true);
        StreamEvent::MessageComplete {
            session_id,
            message_id,
            content: final_text,
            blocks,
            status,
            error,
            warning,
            reply_saved,
            seq: note.seq,
        }
    }

    /// Returns `None` for a call that names no reply or has no id to pair its 2 events.
    fn on_tool(&self, note: &GatewayNotification) -> Option<StreamEvent> {
        let session_id = note.session_id.clone().unwrap_or_default();
        let message_id =
            explicit_message_id(note).or_else(|| self.active_turns.get(&session_id).cloned())?;
        let field = |name: &str, max_bytes: usize| {
            note.payload[name]
                .as_str()
                .map(|text| bound_utf8(text, max_bytes).to_owned())
        };
        let tool_id = field("tool_id", MAX_TOOL_ID_BYTES).filter(|id| !id.is_empty())?;
        let (state, result) = if note.kind == "tool.start" {
            (ToolCallState::Running, String::new())
        } else if let Some(error) = field("error", MAX_TOOL_RESULT_BYTES) {
            (ToolCallState::Failed, error)
        } else {
            let summary = field("summary", MAX_TOOL_RESULT_BYTES).unwrap_or_default();
            let failed = note.payload["is_error"].as_bool();
            let state = if failed.unwrap_or_else(|| reports_failure(&summary)) {
                ToolCallState::Failed
            } else {
                ToolCallState::Done
            };
            (state, summary)
        };
        Some(StreamEvent::ToolCall {
            session_id,
            message_id,
            tool_id,
            name: field("name", MAX_TOOL_NAME_BYTES).unwrap_or_default(),
            context: field("context", MAX_TOOL_CONTEXT_BYTES).unwrap_or_default(),
            state,
            result,
        })
    }
}

/// Whether the text streamed for a reply can stand as the whole reply. The gateway completes a
/// reply with `last_part`, which leaves out what the model wrote before its last tool call.
fn holds_whole_reply(streamed: &str, last_part: &str) -> bool {
    let tail = last_part.trim();
    streamed.trim_end().ends_with(tail) && !streamed.contains(RECONNECT_NOTICE)
}

/// Whether the result of a finished tool call says that the tool failed, for a gateway that does
/// not send `is_error`.
///
/// The result can be cut short, so this looks for the text of an `error` key instead of parsing
/// JSON. Quotation marks inside a JSON string are escaped, so quoted text cannot match.
fn reports_failure(summary: &str) -> bool {
    summary.starts_with("Error:")
        || (summary.starts_with('{')
            && summary.contains(r#""error":""#)
            && !summary.contains(r#""error":"""#))
}

pub(crate) fn explicit_message_id(note: &GatewayNotification) -> Option<String> {
    note.admission_id
        .as_deref()
        .or_else(|| note.payload["admission_id"].as_str())
        .or_else(|| note.payload["turn_id"].as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn resolve_message_id(note: &GatewayNotification) -> String {
    explicit_message_id(note).unwrap_or_else(|| format!("assistant-{}", note.seq.unwrap_or(0)))
}

fn parse_completion_status(raw: &str) -> MessageStatus {
    match raw {
        "complete" => MessageStatus::Complete,
        "interrupted" => MessageStatus::Interrupted,
        _ => MessageStatus::Failed,
    }
}

pub(crate) fn bound_utf8(text: &str, max_bytes: usize) -> &str {
    let end = text.floor_char_boundary(max_bytes.min(text.len()));
    &text[..end]
}

#[cfg(test)]
#[path = "sessions_tests.rs"]
mod tests;
