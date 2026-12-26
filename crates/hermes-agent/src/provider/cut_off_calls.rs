// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Notices a streamed reply that ended inside a tool call without an HTTP error, as happens when
//! the connection closes on a body that gave no length.

use std::collections::BTreeMap;

use hermes_core::{AgentError, StreamChunk};
use serde::de::IgnoredAny;

/// The tool calls of 1 streamed reply, by index.
#[derive(Default)]
pub(crate) struct StreamedCalls {
    arguments: BTreeMap<u32, String>,
    finished: bool,
}

impl StreamedCalls {
    pub(crate) fn note(&mut self, chunk: &StreamChunk) {
        let reason = chunk.finish_reason.as_deref();
        self.finished |= reason.is_some_and(|reason| !reason.is_empty());
        let calls = chunk.delta.as_ref().and_then(|d| d.tool_calls.as_ref());
        for call in calls.into_iter().flatten() {
            let arguments = self.arguments.entry(call.index).or_default();
            if let Some(more) = call.function.as_ref().and_then(|f| f.arguments.as_ref()) {
                arguments.push_str(more);
            }
        }
    }

    /// For a stream that ended without its end marker: the error to end it with when a call was
    /// cut off. It counts as a dropped connection, so the call does not run on part of its
    /// arguments. Text without an end marker stands, as some providers send none.
    pub(crate) fn cut_off(&self) -> Result<(), AgentError> {
        let whole = |arguments: &String| serde_json::from_str::<IgnoredAny>(arguments).is_ok();
        if self.finished || self.arguments.values().all(whole) {
            return Ok(());
        }
        Err(AgentError::LlmApi(
            "the connection closed inside a tool call".into(),
        ))
    }
}
