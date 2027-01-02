// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Note repeated identical tool calls whose result has not changed.
//!
//! Waiting on a process repeats the same call and can return the same result
//! for several turns. The call still runs; on the third consecutive identical
//! call with an unchanged result, the tool result carries a note pointing it
//! out.

use super::{AgentLoop, RunLoopState};
use hermes_core::{ToolCall, ToolResult};

/// Consecutive identical calls with the same result before a note is added.
pub(crate) const NOTE_AFTER_IDENTICAL_CALLS: u32 = 3;

#[derive(Debug, Default)]
pub(crate) struct RepeatedCallTracker {
    last: Option<LastCall>,
}

#[derive(Debug)]
struct LastCall {
    tool: String,
    arguments: String,
    content: String,
    is_error: bool,
    count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepeatedCall {
    pub tool: String,
    pub count: u32,
}

impl RepeatedCallTracker {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Record a completed call. Returns the repetition once the same call with
    /// an unchanged result has run at least [`NOTE_AFTER_IDENTICAL_CALLS`] times.
    pub(crate) fn observe(
        &mut self,
        tool: &str,
        arguments: &str,
        content: &str,
        is_error: bool,
    ) -> Option<RepeatedCall> {
        let arguments = canonical_arguments(arguments);
        let unchanged = self.last.as_ref().is_some_and(|last| {
            last.tool == tool
                && last.arguments == arguments
                && last.content == content
                && last.is_error == is_error
        });
        if !unchanged {
            self.last = Some(LastCall {
                tool: tool.to_string(),
                arguments,
                content: content.to_string(),
                is_error,
                count: 1,
            });
            return None;
        }
        let last = self.last.as_mut()?;
        last.count = last.count.saturating_add(1);
        (last.count >= NOTE_AFTER_IDENTICAL_CALLS).then(|| RepeatedCall {
            tool: last.tool.clone(),
            count: last.count,
        })
    }
}

fn canonical_arguments(arguments: &str) -> String {
    serde_json::from_str::<serde_json::Value>(arguments)
        .ok()
        .and_then(|value| serde_json::to_string(&value).ok())
        .unwrap_or_else(|| arguments.trim().to_string())
}

pub(crate) fn repeated_call_note(tool: &str, count: u32) -> String {
    format!(
        "\n\n[Note: this is identical call #{count} to `{tool}` with the same arguments and an unchanged result. The call was not blocked; if you are waiting on a process, check its status or output instead of repeating this call.]"
    )
}

impl AgentLoop {
    pub(super) fn note_repeated_tool_results(
        state: &mut RunLoopState,
        tool_calls: &[ToolCall],
        results: &mut [ToolResult],
    ) {
        for result in results.iter_mut() {
            let Some(call) = tool_calls
                .iter()
                .find(|call| call.id == result.tool_call_id)
            else {
                continue;
            };
            let Some(repeated) = state.repeated_calls.observe(
                &call.function.name,
                &call.function.arguments,
                &result.content,
                result.is_error,
            ) else {
                continue;
            };
            tracing::debug!(
                tool = %call.function.name,
                count = repeated.count,
                "repeated identical tool call with unchanged result"
            );
            result
                .content
                .push_str(&repeated_call_note(&repeated.tool, repeated.count));
        }
    }
}
