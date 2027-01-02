// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

enum ToolStepOutcome {
    Continue,
    Return(Result<AgentResult, AgentError>),
}

tokio::task_local! {
    static COMPLETED_TOOLS: (Arc<AgentCallbacks>, std::cell::RefCell<Vec<Message>>);
}

impl AgentLoop {
    /// Recover completed tool batches if the turn fails or a stop drops the run.
    /// Successful turns already return those messages in the agent result.
    pub async fn with_tool_recovery<T, E>(
        &self,
        turn: impl std::future::Future<Output = Result<T, E>>,
        completed: &mut Vec<Message>,
    ) -> Result<T, E> {
        let saved = (Arc::clone(&self.callbacks), std::cell::RefCell::default());
        COMPLETED_TOOLS
            .scope(saved, async {
                let result = turn.await;
                if result.is_err() {
                    *completed = COMPLETED_TOOLS.with(|(_, rows)| rows.take());
                }
                result
            })
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_tool_turn(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
        assistant_msg: &Message,
        assistant_idx: usize,
        response: &LlmResponse,
        turn_governor_runtime: &GovernorRuntimeState,
        raw_tool_calls: Vec<ToolCall>,
    ) -> ToolStepOutcome {
        state.codex_ack_continuations = 0;
        if Self::refuse_cut_off_calls(state, response, &raw_tool_calls, assistant_idx) {
            mode.update_housekeeping_mute(&raw_tool_calls, assistant_msg);
            return ToolStepOutcome::Continue;
        }
        let Some(mut tool_calls) = self.prepare_turn_tool_calls(
            &raw_tool_calls,
            &mut state.ctx,
            assistant_idx,
            &mut state.repo_review_budget_state,
        ) else {
            return ToolStepOutcome::Continue;
        };
        mode.update_housekeeping_mute(&tool_calls, assistant_msg);

        if let Some(outcome) = self.validate_tool_names(state, &tool_calls, assistant_idx) {
            return outcome;
        }
        if let Some(outcome) = self.validate_tool_json_args(state, &mut tool_calls, assistant_idx) {
            return outcome;
        }
        self.apply_tool_request_middleware_to_calls(&mut tool_calls, state.total_turns);
        self.reset_evolution_counters_for_calls(&tool_calls);
        self.cap_delegates(&mut tool_calls);
        Self::sync_stored_tool_calls(&mut state.ctx, assistant_idx, &tool_calls);
        if tool_calls.is_empty() {
            state.ctx.add_message(Message::system(
                "[SYSTEM] This turn's delegate_task calls were dropped because delegation is unavailable. Continue without delegating.",
            ));
            return ToolStepOutcome::Continue;
        }

        self.fire_pre_tool_hooks_and_callbacks(state, &tool_calls);
        if self.interrupt.take_interrupt_graceful().is_some() {
            Self::sync_stored_tool_calls(&mut state.ctx, assistant_idx, &[]);
            return ToolStepOutcome::Return(Ok(state.graceful_interrupt(self)));
        }

        let (results, turn_tool_error_count) = self
            .run_and_record_tool_batch(state, &tool_calls, response, turn_governor_runtime)
            .await;
        // Calls that a stop skipped are not failures to roll back.
        if !self.interrupt.is_interrupted()
            && self.maybe_rollback_after_tool_errors(state, turn_tool_error_count)
        {
            return ToolStepOutcome::Continue;
        }
        self.commit_tool_results_and_guards(
            state,
            mode,
            assistant_idx,
            &tool_calls,
            results,
            turn_tool_error_count,
        )
        .await
    }

    /// Answers every call of a reply that was cut off inside one, whose retries are spent: that
    /// call would run without the rest. Checked before anything fills in or repairs arguments.
    fn refuse_cut_off_calls(
        state: &mut RunLoopState,
        response: &LlmResponse,
        calls: &[ToolCall],
        assistant_idx: usize,
    ) -> bool {
        let unfinished = calls.iter().enumerate().any(|(n, call)| {
            let arguments = &call.function.arguments;
            // An earlier blank one is a call that takes none.
            arguments_end_early(arguments) || (n + 1 == calls.len() && arguments.trim().is_empty())
        });
        if !unfinished || !can_cut_a_call(response.finish_reason.as_deref()) {
            return false;
        }
        let mut calls = Self::deduplicate_tool_calls(calls);
        let mut results = Vec::with_capacity(calls.len());
        for call in &mut calls {
            // The history keeps arguments that parse.
            let _ = Self::normalize_tool_call_arguments(call);
            results.push(Self::named_tool_result_message(
                call.id.clone(),
                call.function.name.clone(),
                "Not run: the reply was cut off inside a tool call. Send less in one call.",
            ));
        }
        Self::sync_stored_tool_calls(&mut state.ctx, assistant_idx, &calls);
        // Calls without a name are dropped, and the message may have gone with them.
        if !results.is_empty() {
            state.insert_tool_results(assistant_idx, results);
        }
        true
    }

    fn validate_tool_names(
        &self,
        state: &mut RunLoopState,
        tool_calls: &[ToolCall],
        assistant_idx: usize,
    ) -> Option<ToolStepOutcome> {
        let invalid: Vec<String> = tool_calls
            .iter()
            .filter(|tc| {
                !state
                    .advertised_tool_names
                    .contains(tc.function.name.as_str())
            })
            .map(|tc| tc.function.name.clone())
            .collect();
        if invalid.is_empty() {
            state.invalid_tool_retries = 0;
            return None;
        }
        state.invalid_tool_retries = state.invalid_tool_retries.saturating_add(1);
        self.emit_status(
            "lifecycle",
            &format!(
                "Invalid tool call detected — retrying ({}/{})",
                state.invalid_tool_retries, self.config.invalid_tool_call_max_retries
            ),
        );
        if state.invalid_tool_retries >= self.config.invalid_tool_call_max_retries {
            self.emit_status(
                "error",
                &format!(
                    "Max invalid tool retries reached ({})",
                    self.config.invalid_tool_call_max_retries
                ),
            );
            state.ctx.add_message(Message::system(format!(
                "Max invalid tool retries reached ({}). Last invalid tool: {}",
                self.config.invalid_tool_call_max_retries, invalid[0]
            )));
            Self::sync_stored_tool_calls(&mut state.ctx, assistant_idx, &[]);
            self.memory_on_session_end(state.ctx.get_messages());
            return Some(ToolStepOutcome::Return(Ok(self.stopped_result(state))));
        }
        self.record_invalid_tool_name_results(state, tool_calls, assistant_idx);
        Some(ToolStepOutcome::Continue)
    }

    fn record_invalid_tool_name_results(
        &self,
        state: &mut RunLoopState,
        tool_calls: &[ToolCall],
        assistant_idx: usize,
    ) {
        let mut results = Vec::with_capacity(tool_calls.len());
        for tc in tool_calls {
            let content = if self.tool_registry.get(&tc.function.name).is_none() {
                format!(
                    "Tool '{}' does not exist. Available tools: {}",
                    tc.function.name, state.advertised_tool_names_display
                )
            } else if !state
                .advertised_tool_names
                .contains(tc.function.name.as_str())
            {
                format!(
                    "Tool '{}' is not enabled in this session. Available tools: {}",
                    tc.function.name, state.advertised_tool_names_display
                )
            } else {
                "Skipped: another tool call in this turn used an invalid name. Please retry this tool call.".to_string()
            };
            results.push(Self::named_tool_result_message(
                tc.id.clone(),
                tc.function.name.clone(),
                content,
            ));
        }
        state.insert_tool_results(assistant_idx, results);
    }

    fn validate_tool_json_args(
        &self,
        state: &mut RunLoopState,
        tool_calls: &mut [ToolCall],
        assistant_idx: usize,
    ) -> Option<ToolStepOutcome> {
        let mut invalid_json_args: Vec<(String, String)> = Vec::new();
        for tc in tool_calls.iter_mut() {
            if let Err(e) = Self::normalize_tool_call_arguments(tc) {
                invalid_json_args.push((tc.function.name.clone(), e));
            }
        }
        if invalid_json_args.is_empty() {
            state.invalid_json_retries = 0;
            return None;
        }
        state.invalid_json_retries = state.invalid_json_retries.saturating_add(1);
        if state.invalid_json_retries < self.config.invalid_tool_json_max_retries {
            self.emit_status(
                "lifecycle",
                &format!(
                    "Invalid tool JSON arguments — retrying ({}/{})",
                    state.invalid_json_retries, self.config.invalid_tool_json_max_retries
                ),
            );
            state.ctx.get_messages_mut().truncate(assistant_idx);
            return Some(ToolStepOutcome::Continue);
        }
        self.emit_status(
            "lifecycle",
            &format!(
                "Max invalid JSON retries reached ({}); returning tool errors",
                self.config.invalid_tool_json_max_retries
            ),
        );
        state.invalid_json_retries = 0;
        Self::record_invalid_json_results(state, tool_calls, &invalid_json_args, assistant_idx);
        Some(ToolStepOutcome::Continue)
    }

    fn record_invalid_json_results(
        state: &mut RunLoopState,
        tool_calls: &[ToolCall],
        invalid_json_args: &[(String, String)],
        assistant_idx: usize,
    ) {
        let mut results = Vec::with_capacity(tool_calls.len());
        for tc in tool_calls {
            let content = if let Some((_, err)) = invalid_json_args
                .iter()
                .find(|(name, _)| name == &tc.function.name)
            {
                format!(
                    "Error: Invalid JSON arguments. {}. For tools with no required parameters, use an empty object: {{}}. Please retry with valid JSON.",
                    err
                )
            } else {
                "Skipped: other tool call in this response had invalid JSON.".to_string()
            };
            results.push(Self::named_tool_result_message(
                tc.id.clone(),
                tc.function.name.clone(),
                content,
            ));
        }
        state.insert_tool_results(assistant_idx, results);
    }

    fn reset_evolution_counters_for_calls(&self, tool_calls: &[ToolCall]) {
        for tc in tool_calls {
            if let Ok(mut c) = self.evolution_counters.lock() {
                match tc.function.name.as_str() {
                    "memory" => c.turns_since_memory = 0,
                    "skill_manage" => c.iters_since_skill = 0,
                    _ => {}
                }
            }
        }
    }

    fn fire_pre_tool_hooks_and_callbacks(&self, state: &mut RunLoopState, tool_calls: &[ToolCall]) {
        for tc in tool_calls {
            state.turn_meter.record_tool_call();
            let tc_ctx = serde_json::json!({
                "tool": &tc.function.name,
                "turn": state.total_turns,
            });
            self.invoke_hook(HookType::PreToolCall, &tc_ctx);
            if self.callbacks.on_tool_start.is_some() || self.callbacks.on_tool_call_start.is_some()
            {
                let args: Value =
                    serde_json::from_str(&tc.function.arguments).unwrap_or(Value::Null);
                if let Some(ref cb) = self.callbacks.on_tool_start {
                    cb(&tc.function.name, &args);
                }
                if let Some(ref cb) = self.callbacks.on_tool_call_start {
                    cb(&tc.id, &tc.function.name, &args);
                }
            }
        }
    }

    async fn run_and_record_tool_batch(
        &self,
        state: &mut RunLoopState,
        tool_calls: &[ToolCall],
        response: &LlmResponse,
        turn_governor_runtime: &GovernorRuntimeState,
    ) -> (Vec<ToolResult>, u32) {
        let contextlattice_connect_intent =
            detect_contextlattice_connect_intent(state.ctx.get_messages());
        let tool_span = tracing::info_span!(
            "hermes.tool_batch",
            turn = state.total_turns,
            tool_count = tool_calls.len(),
            tool_concurrency = tracing::field::Empty,
            tool_time_ms = tracing::field::Empty,
            errors = tracing::field::Empty,
            error_rate = tracing::field::Empty
        );
        let tool_start = Instant::now();
        let tool_governor = governor_for_turn(
            &self.config,
            &state.ctx,
            tool_calls.len(),
            Some(turn_governor_runtime),
        );
        let remaining_budget = self
            .config
            .max_cost_usd
            .map(|limit| (limit - self.session_spent_usd() - state.session_cost_usd).max(0.0));
        let results = self
            .execute_tool_calls(
                tool_calls,
                state.total_turns,
                tool_governor.tool_concurrency,
                &state.tool_schemas,
                contextlattice_connect_intent,
                remaining_budget,
                response.usage.as_ref().map(|u| u.prompt_tokens),
                crate::sub_agent_orchestrator::summary_budget::compaction_room(&state.ctx),
                &mut state.tool_errors,
            )
            .await;
        self.charge_sub_agent_spend();
        let tool_elapsed = tool_start.elapsed().as_millis() as u64;
        let err_count = self.record_tool_batch_metrics(
            state,
            tool_calls.len(),
            tool_governor.tool_concurrency,
            tool_elapsed,
            &results,
            tool_span,
        );
        (results, err_count)
    }

    fn record_tool_batch_metrics(
        &self,
        state: &mut RunLoopState,
        tool_count: usize,
        tool_concurrency: usize,
        tool_elapsed: u64,
        results: &[ToolResult],
        tool_span: tracing::Span,
    ) -> u32 {
        state.total_tool_time_ms += tool_elapsed;
        let err_count = results.iter().filter(|r| r.is_error).count() as u32;
        let err_rate = err_count as f64 / results.len().max(1) as f64;
        push_window_f64(
            &mut state.governor_tool_error_window,
            err_rate,
            state.governor_window_limit,
        );
        state.governor_consecutive_error_turns = if err_count > 0 {
            state.governor_consecutive_error_turns.saturating_add(1)
        } else {
            0
        };
        tool_span.record("tool_concurrency", tool_concurrency);
        tool_span.record("tool_time_ms", tool_elapsed);
        tool_span.record("errors", err_count);
        tool_span.record("error_rate", err_rate);
        tool_span.in_scope(|| {
            tracing::info!(
                target: "hermes.langfuse",
                turn = state.total_turns,
                tool_count,
                tool_concurrency,
                tool_time_ms = tool_elapsed,
                errors = err_count,
                error_rate = err_rate,
                "tool batch"
            );
        });
        drop(tool_span);
        state.replay.record(
            "tool_batch",
            serde_json::json!({
                "turn": state.total_turns,
                "tool_count": tool_count,
                "tool_concurrency": tool_concurrency,
                "tool_time_ms": tool_elapsed,
                "errors": err_count,
                "error_rate": err_rate,
            }),
        );
        update_repo_review_budget_state_from_results(
            &mut state.repo_review_budget_state,
            state.ctx.get_messages(),
            results,
        );
        err_count
    }

    fn maybe_rollback_after_tool_errors(
        &self,
        state: &mut RunLoopState,
        turn_tool_error_count: u32,
    ) -> bool {
        if self.config.rollback_on_tool_error_threshold == 0
            || turn_tool_error_count < self.config.rollback_on_tool_error_threshold
        {
            return false;
        }
        let Some(snapshot) = state.last_checkpoint_messages.clone() else {
            return false;
        };
        *state.ctx.get_messages_mut() = snapshot;
        state.steers.rolled_back(&self.interrupt);
        state.ctx.add_message(Message::system(format!(
            "Auto-rollback: {} tool call(s) failed in one turn. Restored latest checkpoint and continuing.",
            turn_tool_error_count
        )));
        true
    }

    fn completed_tool_calls(
        ctx: &mut ContextManager,
        assistant_idx: usize,
        tool_calls: &[ToolCall],
        results: &[ToolResult],
    ) -> Option<Vec<ToolCall>> {
        if results.len() >= tool_calls.len() {
            return None;
        }
        let completed: Vec<ToolCall> = tool_calls
            .iter()
            .filter(|tc| results.iter().any(|r| r.tool_call_id == tc.id))
            .cloned()
            .collect();
        Self::sync_stored_tool_calls(ctx, assistant_idx, &completed);
        Some(completed)
    }

    async fn commit_tool_results_and_guards(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
        assistant_idx: usize,
        tool_calls: &[ToolCall],
        mut results: Vec<ToolResult>,
        turn_tool_error_count: u32,
    ) -> ToolStepOutcome {
        let completed =
            Self::completed_tool_calls(&mut state.ctx, assistant_idx, tool_calls, &results);
        let active_calls = completed.as_deref().unwrap_or(tool_calls);
        self.notify_post_tool_results(active_calls, &results, state.total_turns);
        self.notify_memory_writes(active_calls, &results);
        self.notify_delegations(active_calls, &results);
        budget::enforce_budget_for_calls(
            &mut results,
            active_calls,
            &self.config.budget,
            self.config.session_id.as_deref(),
        );
        self.apply_budget_pressure_to_tool_results(state.total_turns, &mut results);
        let stop_after =
            self.append_tool_results_to_context(state, assistant_idx, active_calls, results);
        if stop_after {
            return ToolStepOutcome::Return(Ok(state.graceful_interrupt(self)));
        }
        if self.spend_cap_reached(state) {
            return ToolStepOutcome::Return(Ok(self.cost_capped_result(state)));
        }
        if should_trip_tool_loop_guard(
            state.governor_consecutive_error_turns,
            active_calls.len(),
            turn_tool_error_count,
        ) {
            return ToolStepOutcome::Return(
                self.trip_tool_loop_guard(state, mode, active_calls.len(), turn_tool_error_count)
                    .await,
            );
        }
        self.finalize_tool_turn_housekeeping(state, mode, active_calls);
        ToolStepOutcome::Continue
    }

    fn append_tool_results_to_context(
        &self,
        state: &mut RunLoopState,
        assistant_idx: usize,
        tool_calls: &[ToolCall],
        results: Vec<ToolResult>,
    ) -> bool {
        let stop_after = self.interrupt.take_interrupt_graceful().is_some();
        let lsp_note = self.lsp_context_note(tool_calls, &results);
        let mut messages = Vec::with_capacity(results.len());
        for result in results {
            state.replay.record(
                "tool_result",
                serde_json::json!({
                    "turn": state.total_turns,
                    "tool_call_id": result.tool_call_id,
                    "is_error": result.is_error,
                    "content_preview": result.content.chars().take(240).collect::<String>(),
                }),
            );
            messages.push(Self::tool_result_message_from_execution(
                &result, tool_calls,
            ));
        }
        if !messages.is_empty() {
            let _ = COMPLETED_TOOLS.try_with(|(owner, rows)| {
                if Arc::ptr_eq(owner, &self.callbacks) {
                    let mut rows = rows.borrow_mut();
                    rows.push(state.ctx.get_messages()[assistant_idx].clone());
                    rows.extend_from_slice(&messages);
                }
            });
            state.insert_tool_results(assistant_idx, messages);
        }
        if let Some(note) = lsp_note {
            state.ctx.add_message(Message::system(note));
        }
        stop_after
    }

    fn finalize_tool_turn_housekeeping(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
        tool_calls: &[ToolCall],
    ) {
        if !self.config.count_execute_code_turns
            && !tool_calls.is_empty()
            && tool_calls
                .iter()
                .all(|tc| tc.function.name == "execute_code")
        {
            state.total_turns = state.total_turns.saturating_sub(1);
        }
        mode.emit_turn_break();
        self.emit_background_review_metrics(state.total_turns, &state.ctx);
        self.emit_context_pressure_warning_if_needed(
            &state.ctx,
            &mut state.context_pressure_warned_at,
            &mut state.context_pressure_last_warn_at,
            &mut state.context_pressure_last_warn_percent,
        );
        self.auto_compress_if_over_threshold(&mut state.ctx);
    }

    async fn trip_tool_loop_guard(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
        total_calls: usize,
        turn_tool_error_count: u32,
    ) -> Result<AgentResult, AgentError> {
        let guard_message = format!(
            "Tool-loop guard tripped after {} consecutive error turn(s); latest turn failed {}/{} tool call(s).",
            state.governor_consecutive_error_turns, turn_tool_error_count, total_calls
        );
        self.emit_status("lifecycle", &guard_message);
        state.replay.record(
            "tool_loop_guard",
            serde_json::json!({
                "turn": state.total_turns,
                "consecutive_error_turns": state.governor_consecutive_error_turns,
                "failed_calls": turn_tool_error_count,
                "total_calls": total_calls,
            }),
        );
        let summary = self
            .handle_tool_loop_guard_summary(
                &mut state.ctx,
                state.governor_consecutive_error_turns,
                turn_tool_error_count,
                total_calls,
            )
            .await;
        mode.unmute_if_muted();
        match summary {
            Ok(summary) => state.ctx.add_message(summary),
            Err(_) if self.interrupt.take_interrupt_graceful().is_some() => {
                return Ok(state.graceful_interrupt(self));
            }
            Err(error) => return Err(error),
        }
        self.memory_on_session_end(state.ctx.get_messages());
        Ok(self.stopped_result(state))
    }
}
