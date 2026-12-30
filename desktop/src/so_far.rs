// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The start of a reply that was already running when this app opened its chat. The gateway streams
//! only what comes after that, and sends the start in its `session.resume` answer.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;

use serde_json::Value;
use serde_json::json;

use crate::markdown;
use crate::markdown::MAX_INPUT_BYTES;
use crate::rpc::RpcClient;
use crate::rpc::RpcError;
use crate::sessions::ChatMessageView;
use crate::sessions::MessageRole;
use crate::sessions::MessageStatus;
use crate::sessions::bound_utf8;

/// The starts that one connection knows, by message id, until its stream has used them.
#[derive(Debug, Clone, Default)]
pub(crate) struct RepliesSoFar(Arc<Mutex<HashMap<String, String>>>);

impl RepliesSoFar {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, String>> {
        self.0.lock().expect("replies so far should lock")
    }

    /// Keeps the start of the reply that `answer` shows running. The client does this as it reads the
    /// answer, so that the stream knows the start before any later piece.
    pub(crate) fn note(&self, answer: &Value) {
        if let Some((id, start)) = started(answer).and_then(start_of) {
            self.lock().insert(id.to_owned(), start.to_owned());
        }
    }

    /// All that is known of a reply that has ended.
    pub(crate) fn finish(&self, message_id: &str, streamed: Option<Streamed>) -> String {
        let mut streamed = streamed.unwrap_or_default();
        if let Some(start) = self.lock().remove(message_id) {
            streamed.prepend(&start);
        }
        streamed.text
    }

    /// Adds a piece of a reply to `streamed`, behind the start if that is known by now. Returns
    /// `false` for a piece that the start already holds. The gateway counts `offset`, the place of
    /// the piece in its reply, in UTF-16 units.
    pub(crate) fn add(
        &self,
        message_id: &str,
        offset: Option<u64>,
        piece: &str,
        streamed: &mut Streamed,
    ) -> bool {
        let start = self.lock().remove(message_id);
        // Without a place, nothing says how much of the start is missing.
        if let Some(place) = offset.and_then(|units| usize::try_from(units).ok()) {
            if streamed.text.is_empty() {
                streamed.joined_at = place;
            }
            if let Some(start) = start {
                streamed.prepend(&start);
            }
            if place < streamed.joined_at + units(&streamed.text) {
                return false;
            }
        }
        let piece = bound_utf8(piece, MAX_INPUT_BYTES.saturating_sub(streamed.text.len()));
        streamed.text.push_str(piece);
        true
    }
}

/// What the stream has brought of a reply.
#[derive(Debug, Default)]
pub(crate) struct Streamed {
    /// How much of the reply came before `text`, in UTF-16 units.
    joined_at: usize,
    pub(crate) text: String,
}

impl Streamed {
    /// Puts the start of the reply in front. It can also hold some or all of `text`.
    fn prepend(&mut self, start: &str) {
        let missing = std::mem::take(&mut self.joined_at);
        if units(start) >= missing + units(&self.text) {
            start.clone_into(&mut self.text);
            return;
        }
        let mut seen = 0;
        let end = start
            .char_indices()
            .find(|(_, letter)| {
                seen += letter.len_utf16();
                seen > missing
            })
            .map_or(start.len(), |(at, _)| at);
        self.text.insert_str(0, &start[..end]);
        self.text
            .truncate(bound_utf8(&self.text, MAX_INPUT_BYTES).len());
    }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// What a running reply says so far. Its later pieces carry the same id.
pub(crate) fn running_reply(row: &Value) -> Option<ChatMessageView> {
    let (id, content) = start_of(row).filter(|_| row["status"] == "started")?;
    Some(ChatMessageView {
        id: id.to_owned(),
        role: MessageRole::Assistant,
        content: content.to_owned(),
        blocks: markdown::parse_blocks(content),
        status: MessageStatus::Streaming,
        admission_id: None,
    })
}

/// Opens a chat with `session.resume`, with the start of its reply if one is running.
pub(crate) async fn open_chat(client: &RpcClient, session_id: &str) -> Result<Value, RpcError> {
    let chat: Value = client
        .request("session.resume", json!({ "session_id": session_id }))
        .await?;
    // Without the start, the chat still opens.
    Ok(with_start(client, session_id, &chat).await.unwrap_or(chat))
}

/// Asks again for a chat whose reply runs. The gateway sends the start of a reply only to a client
/// that names the message being answered, which the first answer tells.
///
/// The connection gets the events of the chat from the first answer on. If the reply has ended since,
/// they would add it to a second answer that already has it, so that answer does not count.
pub(crate) async fn with_start(
    client: &RpcClient,
    session_id: &str,
    chat: &Value,
) -> Option<Value> {
    let running = started(chat).filter(|row| row["streamed_text"].is_null())?;
    let message = running["input_id"].as_str()?;
    let params = json!({ "session_id": session_id, "submission_id": message });
    let again: Value = client.request("session.resume", params).await.ok()?;
    let runs = started(&again).is_some_and(|row| row["admission_id"] == running["admission_id"]);
    runs.then_some(again)
}

/// The id of a reply and what it says so far.
fn start_of(row: &Value) -> Option<(&str, &str)> {
    let id = row["admission_id"].as_str().filter(|id| !id.is_empty())?;
    let text = bound_utf8(row["streamed_text"].as_str()?, MAX_INPUT_BYTES);
    (!text.trim().is_empty()).then_some((id, text))
}

fn started(chat: &Value) -> Option<&Value> {
    let mut pending = chat["pending"].as_array()?.iter();
    pending.find(|row| row["status"] == "started")
}

#[cfg(test)]
#[path = "so_far_tests.rs"]
mod tests;
