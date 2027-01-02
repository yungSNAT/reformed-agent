// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// Mutable per-run state shared across all phases of the unified agent loop.
struct RunLoopState {
    ctx: ContextManager,
    tool_errors: Vec<hermes_core::ToolErrorRecord>,
    session_id: String,
    task_hint: String,
    tool_schemas: Vec<ToolSchema>,
    finalizers_apply: bool,
    advertised_tool_names: HashSet<String>,
    advertised_tool_names_display: String,
    session_started_hooks_fired: bool,
    prefill_range: Option<std::ops::Range<usize>>,
    steers: TurnSteers,
    persist_user_idx: Option<usize>,
    codex_ack_continuations: u32,
    review_memory_at_end: bool,
    replay: ReplayRecorder,
    max_turns_limit: Option<u32>,
    total_turns: u32,
    run_meter_start: Instant,
    turn_meter: crate::resource_meter::TurnResourceMeter,
    total_api_time_ms: u64,
    total_tool_time_ms: u64,
    accumulated_usage: Option<UsageStats>,
    session_cost_usd: f64,
    spent_before_run_usd: f64,
    cost_warned: bool,
    forced_runtime_route: Option<TurnRuntimeRoute>,
    last_checkpoint_messages: Option<Vec<Message>>,
    invalid_tool_retries: u32,
    invalid_json_retries: u32,
    truncated_tool_call_retries: u32,
    last_content_with_tools: Option<String>,
    context_pressure_warned_at: f64,
    context_pressure_last_warn_at: Option<Instant>,
    context_pressure_last_warn_percent: f64,
    governor_llm_latency_window: VecDeque<u64>,
    governor_tool_error_window: VecDeque<f64>,
    governor_consecutive_error_turns: u32,
    repo_review_budget_state: RepoReviewBudgetState,
    objective_guard_retries: u32,
    finalizer_evidence_retries: u32,
    finalizer_output_quality_retries: u32,
    finalizer_action_execution_retries: u32,
    finalizer_web_research_retries: u32,
    finalizer_google_workspace_retries: u32,
    finalizer_task_focus_retries: u32,
    finalizer_repo_research_plan_retries: u32,
    governor_window_limit: usize,
    /// A text reply cut at the output limit whilst its rest is asked for. The last 2 history
    /// rows are then this reply and that request.
    cut_reply: Option<LlmResponse>,
    repeated_calls: RepeatedCallTracker,
}

struct RunLoopInit {
    ctx: ContextManager,
    session_id: String,
    task_hint: String,
    tool_schemas: Vec<ToolSchema>,
    finalizers_apply: bool,
    advertised_tool_names: HashSet<String>,
    advertised_tool_names_display: String,
    session_started_hooks_fired: bool,
    prefill_range: Option<std::ops::Range<usize>>,
    steers: TurnSteers,
    persist_user_idx: Option<usize>,
    review_memory_at_end: bool,
    replay: ReplayRecorder,
    max_turns_limit: Option<u32>,
    spent_before_run_usd: f64,
}

impl RunLoopState {
    fn new(init: RunLoopInit) -> Self {
        Self {
            ctx: init.ctx,
            tool_errors: Vec::new(),
            session_id: init.session_id,
            task_hint: init.task_hint,
            tool_schemas: init.tool_schemas,
            finalizers_apply: init.finalizers_apply,
            advertised_tool_names: init.advertised_tool_names,
            advertised_tool_names_display: init.advertised_tool_names_display,
            session_started_hooks_fired: init.session_started_hooks_fired,
            prefill_range: init.prefill_range,
            steers: init.steers,
            persist_user_idx: init.persist_user_idx,
            codex_ack_continuations: 0,
            review_memory_at_end: init.review_memory_at_end,
            replay: init.replay,
            max_turns_limit: init.max_turns_limit,
            total_turns: 0,
            run_meter_start: Instant::now(),
            turn_meter: crate::resource_meter::TurnResourceMeter::new(),
            total_api_time_ms: 0,
            total_tool_time_ms: 0,
            accumulated_usage: None,
            session_cost_usd: 0.0,
            spent_before_run_usd: init.spent_before_run_usd,
            cost_warned: false,
            forced_runtime_route: None,
            last_checkpoint_messages: None,
            invalid_tool_retries: 0,
            invalid_json_retries: 0,
            truncated_tool_call_retries: 0,
            last_content_with_tools: None,
            context_pressure_warned_at: 0.0,
            context_pressure_last_warn_at: None,
            context_pressure_last_warn_percent: 0.0,
            governor_llm_latency_window: VecDeque::new(),
            governor_tool_error_window: VecDeque::new(),
            governor_consecutive_error_turns: 0,
            repo_review_budget_state: RepoReviewBudgetState::default(),
            objective_guard_retries: 0,
            finalizer_evidence_retries: 0,
            finalizer_output_quality_retries: 0,
            finalizer_action_execution_retries: 0,
            finalizer_web_research_retries: 0,
            finalizer_google_workspace_retries: 0,
            finalizer_task_focus_retries: 0,
            finalizer_repo_research_plan_retries: 0,
            governor_window_limit: governor_window_size(),
            cut_reply: None,
            repeated_calls: RepeatedCallTracker::new(),
        }
    }

    /// Take back the reply being continued, dropping it and the request for its rest from the
    /// history.
    fn take_cut_reply(&mut self) -> Option<LlmResponse> {
        let cut = self.cut_reply.take()?;
        let messages = self.ctx.get_messages_mut();
        messages.truncate(messages.len().saturating_sub(2));
        Some(cut)
    }

    /// Put the reply being continued, if any, in front of `message`. Returns whether there was
    /// one. Nothing goes between the texts: the limit can cut inside a word, number or JSON string,
    /// and the user has already seen them streamed that way.
    fn join_cut_reply(&mut self, message: &mut Message) -> bool {
        let Some(LlmResponse { message: cut, .. }) = self.take_cut_reply() else {
            return false;
        };
        let head = cut.content.unwrap_or_default();
        // Signed thinking is refused once an earlier row is gone, as the request for the rest is.
        message.anthropic_content_blocks = None;
        let rest = message.content.as_deref().unwrap_or_default();
        message.content = Some(head + rest);
        if let Some(reasoning) = cut.reasoning_content {
            // Each request reasons afresh, so these are 2 thoughts, not one that was cut.
            message.reasoning_content = Some(match message.reasoning_content.take() {
                Some(rest) => format!("{reasoning}\n{rest}"),
                None => reasoning,
            });
        }
        true
    }

    /// Add what the user saw of a failed request for the rest to the reply being continued.
    fn extend_cut_reply(&mut self, seen: &str) {
        if let Some(cut) = self.cut_reply.as_mut() {
            cut.message
                .content
                .get_or_insert_with(String::new)
                .push_str(seen);
        }
    }

    fn run_cost_usd(&self, agent: &AgentLoop) -> f64 {
        // What requests without a reported cost were charged.
        self.session_cost_usd + (agent.session_spent_usd() - self.spent_before_run_usd)
    }

    fn graceful_interrupt(&mut self, agent: &AgentLoop) -> AgentResult {
        let mut reply = Message::assistant("");
        if self.join_cut_reply(&mut reply) {
            self.ctx.add_message(reply);
        }
        let cost = self.run_cost_usd(agent);
        agent.graceful_interrupt_result(
            &mut self.ctx,
            self.total_turns,
            &self.tool_errors,
            self.accumulated_usage.clone(),
            cost,
            self.session_started_hooks_fired,
            self.persist_user_idx,
            self.prefill_range.clone(),
        )
    }

    /// Store `results` straight after the assistant message at `assistant_idx`.
    /// A policy or plugin note may follow that message by now, and
    /// OpenAI-compatible APIs reject a message between a tool call and its result.
    fn insert_tool_results(
        &mut self,
        assistant_idx: usize,
        results: impl IntoIterator<Item = Message>,
    ) {
        let messages = self.ctx.get_messages_mut();
        let at = assistant_idx + 1;
        messages.splice(at..at, results);
    }

    fn reset_finalizer_retries(&mut self) {
        self.finalizer_evidence_retries = 0;
        self.finalizer_output_quality_retries = 0;
        self.finalizer_action_execution_retries = 0;
        self.finalizer_web_research_retries = 0;
        self.finalizer_google_workspace_retries = 0;
        self.finalizer_task_focus_retries = 0;
        self.finalizer_repo_research_plan_retries = 0;
    }
}

impl AgentLoop {
    fn stopped_result(&self, state: &mut RunLoopState) -> AgentResult {
        AgentResult {
            messages: self.messages_for_persisted_result(
                &state.ctx,
                state.persist_user_idx,
                state.prefill_range.clone(),
            ),
            finished_naturally: false,
            total_turns: state.total_turns,
            tool_errors: std::mem::take(&mut state.tool_errors),
            usage: state.accumulated_usage.take(),
            interrupted: false,
            reply_cut_off: false,
            session_cost_usd: Some(state.run_cost_usd(self)),
            session_started_hooks_fired: state.session_started_hooks_fired,
            compressed_transcripts: state.ctx.take_compressed_transcripts(),
        }
    }
}
