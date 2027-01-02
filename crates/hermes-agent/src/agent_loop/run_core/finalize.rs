// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

impl AgentLoop {
    /// Handles a turn whose assistant response has no tool calls.
    /// Returns `Some(AgentResult)` when the loop finishes naturally, or `None`
    /// when a continuation / finalizer / objective-guard retry was injected.
    /// A `cut` reply, one still stopped by the output limit, is kept and marked instead: the
    /// retries judge a whole answer.
    async fn handle_no_tool_calls_turn(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
        assistant_msg: &Message,
        history_includes_tool: bool,
        cut: bool,
    ) -> Option<AgentResult> {
        if !cut && self.maybe_retry_codex_ack(state, assistant_msg, history_includes_tool) {
            return None;
        }
        Self::restore_fallback_visible_text(state, assistant_msg);
        if !cut && self.maybe_retry_finalizers(state, assistant_msg) {
            return None;
        }
        state.reset_finalizer_retries();
        let mut result = self.finish_naturally(state, mode, assistant_msg).await;
        if cut {
            result.finished_naturally = false;
            result.reply_cut_off = true;
            self.emit_status("error", AgentResult::CUT_REPLY_NOTICE);
        }
        Some(result)
    }

    fn maybe_retry_codex_ack(
        &self,
        state: &mut RunLoopState,
        assistant_msg: &Message,
        history_includes_tool: bool,
    ) -> bool {
        if !state.tool_schemas.is_empty()
            && state.codex_ack_continuations < 2
            && looks_like_codex_intermediate_ack(
                &state.task_hint,
                assistant_msg.content.as_deref().unwrap_or(""),
                history_includes_tool,
            )
        {
            state.codex_ack_continuations += 1;
            state
                .ctx
                .add_message(Message::user(CODEX_CONTINUE_USER_MESSAGE));
            return true;
        }
        false
    }

    fn restore_fallback_visible_text(state: &mut RunLoopState, assistant_msg: &Message) {
        if !Self::assistant_visible_text_after_think_blocks(assistant_msg) {
            if let Some(fallback) = state.last_content_with_tools.take() {
                if let Some(last) = state.ctx.get_messages_mut().last_mut() {
                    last.content = Some(fallback);
                }
            }
        }
    }

    fn maybe_retry_finalizers(&self, state: &mut RunLoopState, assistant_msg: &Message) -> bool {
        let content = assistant_msg.content.as_deref().unwrap_or_default();
        self.maybe_retry_action_execution_finalizer(state, content)
    }

    fn maybe_retry_action_execution_finalizer(
        &self,
        state: &mut RunLoopState,
        content: &str,
    ) -> bool {
        if !state.finalizers_apply
            || !finalizer_action_execution_requires_retry(
                state.ctx.get_messages(),
                content,
                state.finalizer_action_execution_retries,
            )
        {
            return false;
        }
        state.finalizer_action_execution_retries =
            state.finalizer_action_execution_retries.saturating_add(1);
        self.emit_status(
            "lifecycle",
            "Detected intent narration without execution evidence; forcing action run.",
        );
        state.ctx.add_message(Message::system(
            "[SYSTEM] Execution contract: this request requires concrete execution now.\n\
             Requirements:\n\
             - run the relevant tool calls in this turn (do not only describe intent)\n\
             - if blocked, output `BLOCKED:` with exact command/tool error and next probe\n\
             - include at least one evidence line (`cmd=...` or `file=...`) in the final response.",
        ));
        state.ctx.add_message(Message::user(
            "Execute now. Do not narrate intent; return concrete evidence or explicit BLOCKED state.",
        ));
        true
    }

    async fn finish_naturally(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
        assistant_msg: &Message,
    ) -> AgentResult {
        tracing::debug!("No tool calls in response, finishing naturally");
        if let Err(err) = self.append_objective_runtime_ledger(
            state.ctx.get_messages(),
            assistant_msg.content.as_deref().unwrap_or_default(),
            state.total_turns,
        ) {
            self.emit_status(
                "lifecycle",
                &format!("Objective runtime ledger append skipped: {}", err),
            );
        }
        let msgs = state.ctx.get_messages();
        let (u, a) = extract_last_user_assistant(msgs);
        self.memory_sync(&u, &a, &state.session_id, msgs);
        self.spawn_background_review(state.total_turns, &state.ctx, state.review_memory_at_end);
        self.memory_on_session_end(state.ctx.get_messages());
        Self::flush_ending_memory().await;
        state.replay.record(
            "session_end",
            serde_json::json!({
                "reason": "finished_naturally",
                "total_turns": state.total_turns,
                "session_cost_usd": state.run_cost_usd(self),
            }),
        );
        state
            .turn_meter
            .set_elapsed(state.run_meter_start.elapsed());
        let meter = std::mem::replace(
            &mut state.turn_meter,
            crate::resource_meter::TurnResourceMeter::new(),
        );
        self.finalize_turn_meter(meter);
        mode.unmute_if_muted();
        let mut result = self.stopped_result(state);
        result.finished_naturally = true;
        result
    }
}
