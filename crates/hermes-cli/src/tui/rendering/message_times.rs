// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! When each message arrived, for the `/timestamps` labels.

use jiff::{civil::Date, tz::TimeZone, Timestamp};

use super::*;

/// What tells one shown message from another: who wrote it, and its text and calls. The agent can
/// shorten a tool's result later, so only the call it answers counts.
pub(in crate::tui) type MessageKey = (u8, u64);

const USER: u8 = hermes_core::MessageRole::User as u8;

fn message_time_keys_from<'a>(messages: impl IntoIterator<Item = &'a Message>) -> Vec<MessageKey> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    messages
        .into_iter()
        .filter(|msg| msg.role != hermes_core::MessageRole::System)
        .map(|msg| {
            let text = msg.content.as_ref().filter(|_| msg.tool_call_id.is_none());
            let calls = msg.tool_calls.iter().flatten().map(|call| &call.id);
            let mut hasher = DefaultHasher::new();
            (text, &msg.tool_call_id, calls.collect::<Vec<_>>()).hash(&mut hasher);
            (msg.role as u8, hasher.finish())
        })
        .collect()
}

/// The keys of the messages that are shown, which system messages are not.
#[cfg(test)]
pub(in crate::tui) fn message_time_keys(messages: &[Message]) -> Vec<MessageKey> {
    message_time_keys_from(messages)
}

/// The time of day, with the date in front of an earlier day's.
pub(in crate::tui) fn time_label(at: Timestamp, today: Date) -> String {
    let at = at.to_zoned(TimeZone::system());
    let format = if at.date() == today {
        "%H:%M:%S"
    } else {
        "%Y-%m-%d %H:%M"
    };
    at.strftime(format).to_string()
}

/// Take up a new day, as the lines drawn before it have labels without a date. True if it is new.
pub(in crate::tui) fn start_day(state: &mut TuiState, today: Date) -> bool {
    let is_new = std::mem::replace(&mut state.labels_day, today) != today;
    if is_new {
        state.transcript_cache = TranscriptCache::default();
    }
    is_new
}

/// Give the messages with the keys `now` their times. One of the first `kept` that has not moved
/// keeps its time from `before`. If only new messages follow, those get `arrived`. After any other
/// change a time could belong to another message, so new messages get none and neither does one
/// with an equal further on in `before`: either of the two may be the one that is left.
fn carry_times(
    before: &[(MessageKey, Option<Timestamp>)],
    kept: usize,
    now: Vec<MessageKey>,
    arrived: Option<Timestamp>,
) -> Vec<(MessageKey, Option<Timestamp>)> {
    let same = before
        .iter()
        .zip(&now)
        .take_while(|((old, _), new)| old == *new)
        .count();
    let only_added = same == before.len();
    now.into_iter()
        .enumerate()
        .map(|(at, key)| {
            let time = if at < same.min(kept)
                && (only_added || before[at + 1..].iter().all(|(old, _)| *old != key))
            {
                before[at].1
            } else {
                arrived.filter(|_| only_added)
            };
            (key, time)
        })
        .collect()
}

/// The agent can add to the prompt it was sent, such as the text of an `@file`. It is still the same
/// message, so give it the key it has now. If the old text is also there, it was not changed.
fn follow_the_last_prompt(before: &mut [(MessageKey, Option<Timestamp>)], now: &[MessageKey]) {
    let last = before.iter().rposition(|(key, _)| key.0 == USER);
    let Some((at, new)) = last.and_then(|at| Some((at, now.get(at)?))) else {
        return;
    };
    if new.0 == USER && !now.contains(&before[at].0) {
        before[at].0 = *new;
    }
}

fn stamp_new_messages_from<'a>(
    state: &mut TuiState,
    transcript: impl IntoIterator<Item = &'a Message>,
) {
    let keys = message_time_keys_from(transcript);
    follow_the_last_prompt(&mut state.message_times, &keys);
    let arrived = Some(Timestamp::now());
    state.message_times = carry_times(&state.message_times, usize::MAX, keys, arrived);
}

pub(in crate::tui) fn stamp_new_messages(state: &mut TuiState, transcript: &[Message]) {
    stamp_new_messages_from(state, transcript);
}

pub(super) fn stamp_new_messages_refs(state: &mut TuiState, transcript: &[&Message]) {
    stamp_new_messages_from(state, transcript.iter().copied());
}

/// Forget the times of messages that a command sent or loaded again.
pub(in crate::tui) fn forget_redone_times(state: &mut TuiState, app: &mut App) {
    let Some(from) = app.history_redone_from.take() else {
        return;
    };
    let transcript = app.transcript_message_refs();
    let kept =
        message_time_keys_from(transcript[..from.min(transcript.len())].iter().copied()).len();
    let keys = message_time_keys_from(transcript.iter().copied());
    state.message_times = carry_times(&state.message_times, kept, keys, None);
    // The drawn lines hold the old times.
    state.transcript_cache = TranscriptCache::default();
}

#[cfg(test)]
#[path = "../tests/message_times_contract.rs"]
mod tests;
