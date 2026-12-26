// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Asks for the rest of a text reply that was cut at the model's output limit.

use super::*;

/// The user row that asks for the rest of a cut reply. It never stays in the history. The rest is
/// joined with nothing added, so it must bring any space or line break the cut lost.
pub(super) const CONTINUE_CUT_REPLY: &str = "[System: Your previous response was cut off before it finished. Continue exactly where you left off, starting with the very next character, even if it is a space or line break. Do not restart or repeat prior text.]";

/// Whether `messages` ask for the rest of a cut reply, so its first spaces belong to the join.
pub(crate) fn asks_for_rest(messages: &[Message]) -> bool {
    messages.iter().any(|message| {
        let text = message.content.as_deref().unwrap_or_default();
        message.role == MessageRole::User && text.starts_with(CONTINUE_CUT_REPLY)
    })
}

/// Whether more text can be added to a cut reply: not inside open reasoning, and not when it
/// holds a tool call written as text, whose arguments a join could change.
pub(super) fn can_continue_text(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    ["think", "redacted_thinking", "reasoning"]
        .iter()
        .all(|tag| text.rfind(&format!("<{tag}")) <= text.rfind(&format!("</{tag}")))
        && !["<tool_call", "<tool_use", "<function_calls", "```tool_call"]
            .iter()
            .any(|mark| text.contains(mark))
}

impl AgentLoop {
    /// Set up a request for the rest of a text reply cut at the output limit. Returns false when
    /// `r` must stand as it is; `added` says whether the last request added visible text.
    pub(super) fn ask_for_rest(
        &self,
        state: &mut RunLoopState,
        r: &LlmResponse,
        added: bool,
        inner_cut: &mut u32,
    ) -> bool {
        let max_requests = self.config.truncated_tool_call_max_retries;
        let has_tools = r.message.tool_calls.as_ref().is_some_and(|c| !c.is_empty());
        if r.finish_reason.as_deref() != Some("length")
            || has_tools
            || !added
            || !can_continue_text(r.message.content.as_deref().unwrap_or_default())
            || *inner_cut >= max_requests
            || self.spend_cap_reached(state)
        {
            return false;
        }
        *inner_cut += 1;
        self.emit_status(
            "lifecycle",
            &format!("Reply cut off, asking for the rest ({inner_cut}/{max_requests})"),
        );
        state.ctx.add_message(r.message.clone());
        state.ctx.add_message(Message::user(CONTINUE_CUT_REPLY));
        state.cut_reply = Some(r.clone());
        true
    }

    /// `message` as text only, without tool calls declared or written as text.
    pub(super) fn without_tool_calls(message: Message) -> Message {
        let (mut message, _, _) = Self::coerce_textual_tool_calls(message);
        message.tool_calls = None;
        message.anthropic_content_blocks = None;
        message
    }

    pub(super) fn spend_cap_reached(&self, state: &RunLoopState) -> bool {
        let spent_usd = self.session_spent_usd() + state.session_cost_usd;
        self.config
            .max_cost_usd
            .is_some_and(|limit| spent_usd >= limit)
    }
}
