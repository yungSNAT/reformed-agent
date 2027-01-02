// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// The tool whose late result carries recovered sub-agent results.
const RECOVERED_RESULTS_TOOL: &str = "delegate_task";

/// The session budget held for 1 request. Dropped before it is settled, because the request was
/// stopped, broke off or was abandoned, it charges an estimate: the provider may bill for the
/// request, and the session must be able to go on.
struct BudgetReservation<'a> {
    agent: &'a AgentLoop,
    model: &'a str,
    messages: &'a [Message],
    tool_schemas: &'a [ToolSchema],
    /// The usage that the provider has reported so far.
    reported: Option<UsageStats>,
    /// The length of the reply so far.
    reply_chars: usize,
    open: bool,
}

/// Known-unbilled rejections: explicit auth/rate-limit/context errors and HTTP 4xx API
/// responses other than 408 (timeout) and 499 (client closed).
fn is_unbilled_rejection(error: &AgentError) -> bool {
    match error {
        AgentError::AuthFailed(_) | AgentError::RateLimited { .. } | AgentError::ContextTooLong => {
            true
        }
        AgentError::LlmApi(message) => message
            .split_once("API error ")
            .and_then(|(_, rest)| {
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                (digits.len() == 3)
                    .then(|| digits.parse::<u16>().ok())
                    .flatten()
            })
            .is_some_and(|code| (400..500).contains(&code) && !matches!(code, 408 | 499)),
        _ => false,
    }
}

impl BudgetReservation<'_> {
    fn settle(&mut self, usd: f64) -> Result<(), AgentError> {
        self.open = false;
        self.agent.charge_session_budget(usd).map(drop)
    }

    /// Settles a known-unbilled rejection at zero, or charges the estimate for uncertain errors.
    /// Returns `(error, settled)` so callers skip retries after a failed budget write.
    fn refuse(&mut self, error: AgentError) -> (AgentError, bool) {
        let outcome = if is_unbilled_rejection(&error) {
            self.settle(0.0)
        } else {
            self.settle_estimate()
        };
        match outcome {
            Ok(()) => (error, true),
            Err(unsettled) => (
                AgentError::Io(format!("{unsettled} (after: {error})")),
                false,
            ),
        }
    }

    /// Charges the estimate, which counts towards the limit for the rest of this run too.
    fn settle_estimate(&mut self) -> Result<(), AgentError> {
        if self.agent.session_budget().is_none() {
            self.open = false;
            return Ok(());
        }
        let usd = self.estimate_usd();
        self.settle(usd)?;
        self.agent
            .set_session_spent_usd(self.agent.session_spent_usd() + usd);
        Ok(())
    }

    fn estimate_usd(&self) -> f64 {
        // About 4 characters to a token.
        let tokens = |chars: usize| chars.div_ceil(4) as u64;
        let mut usage = self.reported.clone().unwrap_or_else(|| {
            let chars: usize = self
                .messages
                .iter()
                .map(|m| {
                    let content = m.content.as_deref().map_or(0, str::len);
                    let reasoning = m.reasoning_content.as_deref().map_or(0, str::len);
                    let calls = m.tool_calls.as_deref().map_or(0, |calls| {
                        calls
                            .iter()
                            .map(|c| c.function.name.len() + c.function.arguments.len())
                            .sum()
                    });
                    content + reasoning + calls
                })
                .sum();
            let tools = serde_json::to_string(self.tool_schemas).unwrap_or_default();
            UsageStats {
                prompt_tokens: tokens(chars + tools.len()),
                completion_tokens: 0,
                total_tokens: 0,
                estimated_cost: None,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            }
        });
        usage.completion_tokens = usage.completion_tokens.max(tokens(self.reply_chars));
        usage.total_tokens = usage.prompt_tokens + usage.completion_tokens;
        estimate_usage_cost_usd(&usage, self.model, &self.agent.config).unwrap_or(0.0)
    }
}

impl Drop for BudgetReservation<'_> {
    fn drop(&mut self) {
        if self.open {
            if let Err(error) = self.settle_estimate() {
                tracing::warn!(%error, "session spend is unconfirmed");
            }
        }
    }
}

impl AgentLoop {
    /// Reuse the prompt only for the conversation and settings that built it.
    /// Desktop sessions have their own id and no separate conversation id.
    pub fn hydrate_chat_system_prompt(
        config: &mut AgentConfig,
        hermes_home: &std::path::Path,
        conversation: Option<&str>,
    ) -> Result<(), AgentError> {
        use crate::session_persistence::{ChatPrompt, PromptSettings, SessionPersistence};

        config.stored_system_prompt = None;
        config.legacy_inline_prompt = None;
        let Some(id) = config
            .session_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        else {
            return Ok(());
        };
        let prompt = SessionPersistence::new(hermes_home).chat_system_prompt(
            id,
            conversation,
            PromptSettings {
                model: &config.model,
                personality: config.personality.as_deref(),
            },
        )?;
        match prompt {
            Some(ChatPrompt::Stored(text)) => config.stored_system_prompt = Some(text),
            Some(ChatPrompt::LegacyInline(text)) => config.legacy_inline_prompt = Some(text),
            None => {}
        }
        Ok(())
    }

    /// Load an explicitly resumed session by id, without checking chat settings.
    pub fn hydrate_stored_system_prompt_from_hermes_home(
        config: &mut AgentConfig,
        hermes_home: &std::path::Path,
    ) -> Result<(), AgentError> {
        let Some(ref sid) = config.session_id else {
            return Ok(());
        };
        if sid.trim().is_empty() {
            return Ok(());
        }
        let sp = crate::session_persistence::SessionPersistence::new(hermes_home);
        sp.ensure_db()?;
        if let Some(prompt) = sp.get_system_prompt(sid)? {
            config.stored_system_prompt = Some(prompt);
        }
        Ok(())
    }

    /// Build [`AgentResult`] messages for return / persistence (applies `persist_user_message` override).
    fn messages_for_persisted_result(
        &self,
        ctx: &ContextManager,
        persist_user_idx: Option<usize>,
        prefill_range: Option<Range<usize>>,
    ) -> Vec<Message> {
        let mut msgs = ctx.get_messages().to_vec();
        if let (Some(idx), Some(override_text)) = (
            persist_user_idx,
            self.config.persist_user_message.as_deref(),
        ) {
            // `idx` indexes the history before any compression; find that
            // message again if one has moved it. If one summarised it away,
            // there is no message left to override.
            // shortcut: found by value, so a later user message with the same
            // text would take the override instead; tracking the index through
            // each compression and checkpoint rollback would remove that.
            let idx = match ctx.compressed_transcripts().first() {
                None => Some(idx),
                Some(before) => before
                    .get(idx)
                    .and_then(|user| msgs.iter().rposition(|m| m == user)),
            };
            if let Some(msg) = idx.and_then(|i| msgs.get_mut(i)) {
                if msg.role == MessageRole::User {
                    msg.content = Some(override_text.to_string());
                }
            }
        }
        if let Some(range) = prefill_range {
            if range.start <= range.end && range.end <= msgs.len() {
                msgs.drain(range);
            }
        }
        msgs
    }

    fn named_tool_result_message(
        tool_call_id: impl Into<String>,
        tool_name: impl Into<String>,
        content: impl Into<String>,
    ) -> Message {
        Message::tool_result_with_name(tool_call_id, tool_name, content)
    }

    fn tool_result_message_from_execution(result: &ToolResult, tool_calls: &[ToolCall]) -> Message {
        tool_calls
            .iter()
            .find(|tc| tc.id == result.tool_call_id)
            .map(|tc| {
                // History stores the text and tool name, but no is_error bit.
                // Keep an unlabelled failure distinguishable from a skill body.
                if result.is_error
                    && is_complete_skill_view(
                        &tc.id,
                        &tc.function.name,
                        &tc.function.arguments,
                        &result.content,
                    )
                {
                    return Self::named_tool_result_message(
                        &result.tool_call_id,
                        &tc.function.name,
                        format!("Error: {}", result.content),
                    );
                }
                Self::named_tool_result_message(
                    &result.tool_call_id,
                    &tc.function.name,
                    &result.content,
                )
            })
            .unwrap_or_else(|| Message::tool_result(&result.tool_call_id, &result.content))
    }

    // Called from 11 exit points in the run loops, each passing its own loop
    // state; bundling that state into a struct would be a run-loop redesign.
    #[allow(clippy::too_many_arguments)]
    fn graceful_interrupt_result(
        &self,
        ctx: &mut ContextManager,
        total_turns: u32,
        tool_errors: &[hermes_core::ToolErrorRecord],
        accumulated_usage: Option<UsageStats>,
        session_cost_usd: f64,
        session_started_hooks_fired: bool,
        persist_user_idx: Option<usize>,
        prefill_range: Option<Range<usize>>,
    ) -> AgentResult {
        self.memory_on_session_end(ctx.get_messages());
        AgentResult {
            messages: self.messages_for_persisted_result(ctx, persist_user_idx, prefill_range),
            finished_naturally: false,
            total_turns,
            tool_errors: tool_errors.to_vec(),
            usage: accumulated_usage,
            interrupted: true,
            reply_cut_off: false,
            session_cost_usd: Some(session_cost_usd),
            session_started_hooks_fired,
            compressed_transcripts: ctx.take_compressed_transcripts(),
        }
    }

    /// Before a main model call, deliver the steer text sent since the last
    /// one, as upstream does: appended to the turn's latest tool result, the
    /// one slot that keeps roles alternating. Before the turn's first tool
    /// result it stays pending. `steers.turn_user` is the user message that
    /// opened the turn; user messages the loop adds itself, such as a
    /// finaliser's request to re-issue the answer, do not hide the tool
    /// results before them. The end-of-turn summary calls do not deliver. The
    /// text delivered is recorded in `steers`, as an auto-rollback to an
    /// earlier checkpoint must restore it.
    fn deliver_pending_steer(&self, ctx: &mut ContextManager, steers: &mut TurnSteers) {
        let Some(text) = self.interrupt.take_steer() else {
            return;
        };
        let messages = ctx.get_messages_mut();
        // shortcut: found by value, as in `messages_for_persisted_result`;
        // if compression summarised the opening message away, the whole
        // history is searched. Tracking its index through each compression
        // would remove that.
        let turn_start = steers
            .turn_user
            .as_ref()
            .and_then(|user| messages.iter().rposition(|message| message == user))
            .map_or(0, |at| at + 1);
        let tool_result = messages[turn_start..]
            .iter_mut()
            .rev()
            .find(|message| message.role == MessageRole::Tool);
        match tool_result {
            Some(message) => {
                message
                    .content
                    .get_or_insert_with(String::new)
                    .push_str(&format_steer_marker(&text));
                steers.delivered(text);
            }
            None => self.interrupt.restore_steer(text),
        }
    }

    /// Tell the cost guard what earlier runs of this session spent, so
    /// `max_cost_usd` caps the session rather than each run. A run's result
    /// still reports only its own spend. Negative or non-finite values count
    /// as nothing.
    pub fn set_session_spent_usd(&self, usd: f64) {
        let usd = if usd.is_finite() && usd > 0.0 {
            usd
        } else {
            0.0
        };
        self.session_spent_usd
            .store(usd.to_bits(), Ordering::Relaxed);
    }

    /// What the run that gave `result` spent, in US dollars. A failed run has no
    /// [`AgentResult`] to report its cost, so read it here before returning the error.
    pub fn run_cost_usd(&self, result: &Result<AgentResult, AgentError>) -> Option<f64> {
        match result {
            Ok(result) => result.session_cost_usd,
            Err(_) => Some(f64::from_bits(
                self.last_run_cost_usd.load(Ordering::Relaxed),
            )),
        }
    }

    pub(crate) fn session_spent_usd(&self) -> f64 {
        f64::from_bits(self.session_spent_usd.load(Ordering::Relaxed))
    }

    /// Keep priced runs of this named session in its transcript database.
    pub fn with_session_budget_root(mut self, root: std::path::PathBuf) -> Self {
        self.session_budget_root = Some(root);
        self
    }

    fn session_budget(&self) -> Option<(crate::SessionPersistence, &str)> {
        self.config.max_cost_usd?;
        let id = self
            .config
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())?;
        Some((
            crate::SessionPersistence::new(self.session_budget_root.as_ref()?),
            id,
        ))
    }

    /// Persist one completed request's token and prompt-cache usage for the session.
    fn record_request_usage(&self, provider: &str, model: &str, usage: Option<&UsageStats>) {
        let Some(usage) = usage else {
            return;
        };
        let Some(session_id) = self
            .config
            .session_id
            .as_deref()
            .filter(|id| !id.trim().is_empty())
        else {
            return;
        };
        let root = self.session_budget_root.clone().unwrap_or_else(|| {
            crate::context::resolve_hermes_home(self.config.hermes_home.as_deref())
        });
        let (_, model_name) = Self::provider_and_model(Some(provider), model);
        if let Err(error) = crate::SessionPersistence::new(&root).record_request_usage(
            session_id,
            provider,
            model_name,
            usage,
        ) {
            tracing::warn!(%error, "failed to record request usage");
        }
    }

    fn restore_session_budget(
        &self,
    ) -> Result<Option<crate::session_persistence::BudgetLock>, AgentError> {
        self.last_run_cost_usd.store(0, Ordering::Relaxed);
        let Some((store, id)) = self.session_budget() else {
            return Ok(None);
        };
        let lock = store.lock_session_budget(id)?;
        self.set_session_spent_usd(store.session_spend_usd(id)?);
        Ok(Some(lock))
    }

    fn begin_budget_request<'a>(
        &'a self,
        model: &'a str,
        messages: &'a [Message],
        tool_schemas: &'a [ToolSchema],
    ) -> Result<BudgetReservation<'a>, AgentError> {
        if let (Some(limit), Some((store, id))) = (self.config.max_cost_usd, self.session_budget())
        {
            let spent = store.session_spend_usd(id)?;
            if spent >= limit {
                return Err(AgentError::Config(format!(
                    "Cost guard tripped: session spend ${spent:.4} reached max_cost_usd ${limit:.4}."
                )));
            }
            store.begin_budget_request(id)?;
        }
        Ok(BudgetReservation {
            agent: self,
            model,
            messages,
            tool_schemas,
            reported: None,
            reply_chars: 0,
            open: true,
        })
    }

    fn charge_session_budget(&self, usd: f64) -> Result<f64, AgentError> {
        if let Some((store, id)) = self.session_budget() {
            store.charge_session(id, usd)?;
        }
        Ok(usd)
    }

    /// The reservation belongs to one dispatched attempt, including fallback requests.
    /// An interrupt drops the request, whose spend stays unconfirmed.
    ///
    /// A reply can name a version with no listed price. If the `requested` model costs more than
    /// the guess for that name, the reply takes the requested name, as a streamed reply always
    /// does, so a spend limit does not count too little.
    async fn metered_completion(
        &self,
        provider: &str,
        requested: &str,
        messages: &[Message],
        tool_schemas: &[ToolSchema],
        request: impl std::future::Future<Output = Result<LlmResponse, AgentError>>,
    ) -> Result<LlmResponse, AgentError> {
        if self.interrupt.is_interrupted() {
            return Err(AgentError::Interrupted { message: None });
        }
        // The price tables look a bare name up under the primary provider.
        let billed = |model: &str| {
            if self.is_primary_provider(provider) {
                model.to_string()
            } else {
                format!("{provider}:{model}")
            }
        };
        let billed_request = billed(requested);
        let requested = billed_request.as_str();
        let mut reservation = self.begin_budget_request(requested, messages, tool_schemas)?;
        let reply = tokio::select! {
            biased;
            reply = request => reply,
            () = self.interrupt.interrupted() => {
                return Err(AgentError::Interrupted { message: None });
            }
        };
        let mut response = match reply {
            Ok(response) => response,
            Err(error) => return Err(reservation.refuse(error).0),
        };
        response.model = billed(&response.model);
        let price = |model: &str| {
            let usage = response.usage.as_ref()?;
            estimate_usage_cost_usd(usage, model, &self.config)
        };
        let mut cost = price(&response.model);
        let requested_cost = price(requested);
        if requested_cost > cost && !has_listed_price(&response.model, &self.config) {
            tracing::debug!(reply = %response.model, requested, "no listed price for the reply's model");
            cost = requested_cost;
            response.model = requested.to_string();
        }
        self.record_request_usage(provider, &response.model, response.usage.as_ref());
        reservation.settle(cost.unwrap_or(0.0))?;
        Ok(response)
    }

    /// Create a new agent loop.
    pub fn new(
        config: AgentConfig,
        tool_registry: Arc<ToolRegistry>,
        llm_provider: Arc<dyn LlmProvider>,
    ) -> Self {
        let route_learning = Arc::new(Mutex::new(Self::load_route_learning_state(&config)));
        let code_index = Self::init_code_index(&config);
        let lsp_context = Self::build_lsp_context_config(&config);
        Self {
            config,
            tool_registry,
            llm_provider,
            interrupt: InterruptController::new(),
            memory_manager: None,
            plugin_manager: None,
            callbacks: Arc::new(AgentCallbacks::default()),
            delegate_depth: 0,
            primary_credential_pool: None,
            evolution_counters: Arc::new(Mutex::new(EvolutionCounters::default())),
            oauth_refresh_backoff: Arc::new(Mutex::new(HashMap::new())),
            sub_agent_orchestrator: None,
            code_index,
            lsp_context,
            route_learning,
            session_spent_usd: std::sync::atomic::AtomicU64::new(0),
            last_run_cost_usd: std::sync::atomic::AtomicU64::new(0),
            session_budget_root: None,
            last_turn_meter: Arc::new(Mutex::new(None)),
            skill_index_cache: Arc::new(Mutex::new(hermes_skills::SkillIndexCache::default())),
            compaction_refill_watch: Mutex::default(),
        }
    }

    /// Returns the most recent per-turn resource meter snapshot (C2C-1).
    pub fn last_turn_meter(&self) -> Option<crate::resource_meter::TurnResourceMeter> {
        self.last_turn_meter.lock().ok().and_then(|guard| *guard)
    }

    /// Formats the most recent per-turn resource meter when `display.turn_resource_meter` is enabled.
    pub fn format_last_turn_meter(&self) -> Option<String> {
        self.last_turn_meter()
            .and_then(|m| m.format_if_enabled(self.config.turn_resource_meter))
    }

    /// Records the finished turn's resource meter and emits it via status callback when enabled.
    pub(super) fn finalize_turn_meter(&self, meter: crate::resource_meter::TurnResourceMeter) {
        if let Ok(mut guard) = self.last_turn_meter.lock() {
            *guard = Some(meter);
        }
        if let Some(summary) = meter.format_if_enabled(self.config.turn_resource_meter) {
            self.emit_status("meter", &summary);
        }
    }

    /// Create a new agent loop with a shared interrupt controller.
    pub fn with_interrupt(
        config: AgentConfig,
        tool_registry: Arc<ToolRegistry>,
        llm_provider: Arc<dyn LlmProvider>,
        interrupt: InterruptController,
    ) -> Self {
        let route_learning = Arc::new(Mutex::new(Self::load_route_learning_state(&config)));
        let code_index = Self::init_code_index(&config);
        let lsp_context = Self::build_lsp_context_config(&config);
        Self {
            config,
            tool_registry,
            llm_provider,
            interrupt,
            memory_manager: None,
            plugin_manager: None,
            callbacks: Arc::new(AgentCallbacks::default()),
            delegate_depth: 0,
            primary_credential_pool: None,
            evolution_counters: Arc::new(Mutex::new(EvolutionCounters::default())),
            oauth_refresh_backoff: Arc::new(Mutex::new(HashMap::new())),
            sub_agent_orchestrator: None,
            code_index,
            lsp_context,
            route_learning,
            session_spent_usd: std::sync::atomic::AtomicU64::new(0),
            last_run_cost_usd: std::sync::atomic::AtomicU64::new(0),
            session_budget_root: None,
            last_turn_meter: Arc::new(Mutex::new(None)),
            skill_index_cache: Arc::new(Mutex::new(hermes_skills::SkillIndexCache::default())),
            compaction_refill_watch: Mutex::default(),
        }
    }

    fn init_code_index(config: &AgentConfig) -> Option<Arc<Mutex<CodeIndex>>> {
        if !config.code_index_enabled {
            return None;
        }
        let workspace_root = std::env::var("TERMINAL_CWD")
            .ok()
            .map(PathBuf::from)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        if !workspace_root.exists() {
            return None;
        }
        // No scan here: constructors run on async workers, and a full scan can
        // take seconds. `run` and `run_stream` refresh it on the blocking pool.
        let index = CodeIndex::default_for_workspace(workspace_root);
        Some(Arc::new(Mutex::new(index)))
    }

    /// Takes `kept`, an index an earlier agent filled, in place of this agent's own empty one
    /// when both cover the same folder with the same settings. Its next run then refreshes it,
    /// reading only files new or changed since, instead of reading every file. Returns the
    /// index this agent now uses, to keep for the next agent: its own when `kept` covers
    /// another folder or settings, or is in use (so this never waits for another agent's
    /// refresh), and `None` when it keeps no index.
    pub fn reuse_code_index(
        &mut self,
        kept: Option<Arc<Mutex<CodeIndex>>>,
    ) -> Option<Arc<Mutex<CodeIndex>>> {
        let own = self.code_index.clone()?;
        let reusable = kept.filter(|kept| {
            !Arc::ptr_eq(kept, &own)
                && match (kept.try_lock(), own.lock()) {
                    (Ok(mut kept), Ok(own)) if kept.same_scope(&own) => {
                        kept.expire();
                        true
                    }
                    _ => false,
                }
        });
        self.code_index = Some(reusable.unwrap_or(own));
        self.code_index.clone()
    }

    fn build_lsp_context_config(config: &AgentConfig) -> LspContextConfig {
        let mut cfg = LspContextConfig::from_env();
        cfg.enabled = cfg.enabled && config.lsp_context_enabled;
        cfg.max_chars = config.lsp_context_max_chars.max(400);
        cfg
    }

    fn load_route_learning_state(config: &AgentConfig) -> HashMap<String, RouteLearningStats> {
        if !smart_routing_learning_enabled() {
            return HashMap::new();
        }
        let path = route_learning_state_path(config);
        let raw = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(_) => return HashMap::new(),
        };
        let parsed: RouteLearningState = match serde_json::from_str(&raw) {
            Ok(state) => state,
            Err(err) => {
                let path_display = path.display();
                tracing::warn!(
                    path = %path_display,
                    error = %err,
                    "failed to parse route-learning state; starting empty"
                );
                return HashMap::new();
            }
        };
        let mut entries = parsed.entries;
        let now_ms = now_unix_ms();
        let _ = Self::prune_route_learning_locked(&mut entries, now_ms);
        entries
    }

    fn save_route_learning_state(&self, entries: &HashMap<String, RouteLearningStats>) {
        let path = route_learning_state_path(&self.config);
        let parent = path.parent().expect("route learning path has parent");
        if let Err(err) = std::fs::create_dir_all(parent) {
            let parent_display = parent.display();
            tracing::warn!(
                path = %parent_display,
                error = %err,
                "failed to create route-learning state directory"
            );
            return;
        }
        let body = RouteLearningState {
            schema_version: 1,
            saved_at_unix_ms: now_unix_ms(),
            entries: entries.clone(),
        };
        let serialized = serde_json::to_vec_pretty(&body)
            .expect("RouteLearningState serialization is infallible");
        if let Err(err) = hermes_config::atomic_write_bytes(&path, &serialized) {
            let path_display = path.display();
            tracing::warn!(
                path = %path_display,
                error = %err,
                "failed to write route-learning state"
            );
        }
    }

    fn route_learning_effective_stats(
        stats: &RouteLearningStats,
        now_ms: i64,
    ) -> Option<RouteLearningStats> {
        if stats.samples == 0 {
            return None;
        }
        let mut out = stats.clone();
        if out.updated_at_unix_ms <= 0 {
            return Some(out);
        }
        let age_ms = now_ms.saturating_sub(out.updated_at_unix_ms).max(0);
        let ttl_secs = smart_routing_learning_ttl_secs();
        if ttl_secs > 0 {
            let ttl_ms = ttl_secs.saturating_mul(1000);
            if age_ms >= ttl_ms {
                return None;
            }
        }
        let half_life_secs = smart_routing_learning_half_life_secs();
        if half_life_secs <= 0 || age_ms <= 0 {
            return Some(out);
        }
        let half_life_ms = (half_life_secs.saturating_mul(1000)) as f64;
        let decay = (0.5_f64)
            .powf((age_ms as f64) / half_life_ms)
            .clamp(0.0, 1.0);
        let baseline_success = 0.90;
        let baseline_latency = 1800.0;
        out.success_rate = baseline_success + (out.success_rate - baseline_success) * decay;
        out.avg_latency_ms = baseline_latency + (out.avg_latency_ms - baseline_latency) * decay;
        out.consecutive_failures = ((out.consecutive_failures as f64) * decay).round() as u32;
        out.samples = ((out.samples as f64) * decay).round().max(1.0) as u32;
        Some(out)
    }

    fn prune_route_learning_locked(
        map: &mut HashMap<String, RouteLearningStats>,
        now_ms: i64,
    ) -> bool {
        let before = map.len();
        map.retain(|_, stats| Self::route_learning_effective_stats(stats, now_ms).is_some());
        map.len() != before
    }

    /// Attach an in-process sub-agent orchestrator. When set, `delegate_task`
    /// tool calls are actually executed by the orchestrator instead of just
    /// returning a signal envelope. See
    /// [`crate::sub_agent_orchestrator::SubAgentOrchestrator`].
    pub fn with_sub_agent_orchestrator(
        mut self,
        orchestrator: Arc<crate::sub_agent_orchestrator::SubAgentOrchestrator>,
    ) -> Self {
        self.sub_agent_orchestrator = Some(orchestrator);
        self
    }

    /// Hand the model this session's sub-agent results that an earlier turn
    /// never received (it crashed, restarted or failed first). Delivery is at
    /// least once: a process that stops after the model saw them but before
    /// the run ends hands them over again next time. They arrive as a result
    /// of `delegate_task`, so only on a turn that offers that tool; otherwise
    /// they wait for a later turn. The pair goes just before the newest user
    /// message at or after `from`, so it closes the earlier turn and the
    /// current one starts with the user, as thinking modes expect; a run
    /// with no such message leaves them waiting too.
    fn add_recovered_sub_agent_results(
        &self,
        ctx: &mut ContextManager,
        tool_schemas: &[ToolSchema],
        from: usize,
    ) {
        let offered = tool_schemas
            .iter()
            .any(|t| t.name == RECOVERED_RESULTS_TOOL);
        let at = ctx
            .get_messages()
            .iter()
            .rposition(|m| m.role == MessageRole::User)
            .filter(|&i| i >= from);
        let Some(note) = self
            .sub_agent_orchestrator
            .as_ref()
            .and_then(|o| o.recover_undelivered(offered && at.is_some()))
        else {
            return;
        };
        self.emit_status(
            "lifecycle",
            "Recovered sub-agent results from an earlier turn that did not finish",
        );
        // As a tool call and its result, so a child's answer keeps the tool
        // role and no more trust than that.
        let id = format!("recovered_{}", uuid::Uuid::new_v4().simple());
        let call = ToolCall {
            id: id.clone(),
            function: hermes_core::FunctionCall {
                name: RECOVERED_RESULTS_TOOL.to_string(),
                arguments: r#"{"task":"results of earlier sub-agents"}"#.to_string(),
            },
            extra_content: None,
        };
        let mut assistant = Message::assistant_with_tool_calls(None, vec![call]);
        // Present but empty: a thinking provider expects the field echoed on
        // every earlier tool call, and this call had no reasoning. Request
        // bodies for other providers leave an empty one out.
        assistant.reasoning_content = Some(String::new());
        let result = Self::named_tool_result_message(id, RECOVERED_RESULTS_TOOL, note);
        let at = at.unwrap_or_default();
        ctx.get_messages_mut().splice(at..at, [assistant, result]);
    }

    /// A run that ended normally received its sub-agents' results; one that
    /// failed counts against handing them over again.
    fn note_sub_agent_results_delivered(&self, result: &Result<AgentResult, AgentError>) {
        let Some(orchestrator) = self.sub_agent_orchestrator.as_ref() else {
            return;
        };
        match result {
            Ok(_) => orchestrator.mark_delivered(),
            Err(_) => orchestrator.note_run_failed(),
        }
    }

    /// Attach the primary runtime credential pool (API key rotation).
    pub fn with_primary_credential_pool(mut self, pool: Arc<CredentialPool>) -> Self {
        self.primary_credential_pool = Some(pool);
        self
    }

    /// Set the memory manager.
    pub fn with_memory(mut self, mm: Arc<std::sync::Mutex<MemoryManager>>) -> Self {
        self.memory_manager = Some(mm);
        self
    }

    /// Set the plugin manager.
    pub fn with_plugins(mut self, pm: Arc<std::sync::Mutex<PluginManager>>) -> Self {
        self.plugin_manager = Some(pm);
        self
    }

    /// Set the callbacks.
    pub fn with_callbacks(mut self, cb: AgentCallbacks) -> Self {
        self.callbacks = Arc::new(cb);
        self
    }

    /// Set the delegate depth.
    pub fn with_delegate_depth(mut self, depth: u32) -> Self {
        self.delegate_depth = depth;
        self
    }

    /// Return a copy of this loop bound to `tool_registry`, dropping any
    /// inherited sub-agent orchestrator so delegated runs cannot use an older
    /// wider registry.
    pub fn clone_with_tool_registry(&self, tool_registry: Arc<ToolRegistry>) -> Self {
        Self {
            config: self.config.clone(),
            tool_registry,
            llm_provider: self.llm_provider.clone(),
            interrupt: self.interrupt.clone(),
            memory_manager: self.memory_manager.clone(),
            plugin_manager: self.plugin_manager.clone(),
            callbacks: self.callbacks.clone(),
            delegate_depth: self.delegate_depth,
            primary_credential_pool: self.primary_credential_pool.clone(),
            evolution_counters: self.evolution_counters.clone(),
            oauth_refresh_backoff: self.oauth_refresh_backoff.clone(),
            sub_agent_orchestrator: None,
            code_index: self.code_index.clone(),
            lsp_context: self.lsp_context.clone(),
            route_learning: self.route_learning.clone(),
            session_spent_usd: std::sync::atomic::AtomicU64::new(
                self.session_spent_usd.load(Ordering::Relaxed),
            ),
            last_run_cost_usd: std::sync::atomic::AtomicU64::new(0),
            session_budget_root: self.session_budget_root.clone(),
            last_turn_meter: Arc::new(Mutex::new(None)),
            skill_index_cache: Arc::new(Mutex::new(hermes_skills::SkillIndexCache::default())),
            // The CLI narrows tools mid-conversation: keep any pause.
            compaction_refill_watch: Mutex::new(self.refill_watch().clone()),
        }
    }
}
