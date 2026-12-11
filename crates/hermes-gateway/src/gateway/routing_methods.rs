/// RAII guard that clears active turn state and releases the fence permit if a
/// caller cancels `route_message` mid-turn.
struct ActiveTurnGuard {
    busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
    session_key: String,
    permit: Option<SessionFencePermit>,
    active: bool,
}

impl ActiveTurnGuard {
    fn new(
        busy_sessions: Arc<RwLock<BusySessionCoordinator>>,
        session_key: String,
        permit: SessionFencePermit,
    ) -> Self {
        Self {
            busy_sessions,
            session_key,
            permit: Some(permit),
            active: true,
        }
    }

    async fn complete(mut self, outcome: ProcessingOutcome) -> SessionFencePermit {
        self.active = false;
        let mut busy = self.busy_sessions.write().await;
        busy.complete_active(&self.session_key, outcome);
        self.permit
            .take()
            .expect("active turn guard holds permit until completion")
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let permit = self.permit.take();
        if let Ok(mut busy) = self.busy_sessions.try_write() {
            busy.complete_active(&self.session_key, ProcessingOutcome::Cancelled);
            drop(permit);
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let busy_sessions = Arc::clone(&self.busy_sessions);
            let session_key = self.session_key.clone();
            handle.spawn(async move {
                let mut busy = busy_sessions.write().await;
                busy.complete_active(&session_key, ProcessingOutcome::Cancelled);
                drop(permit);
            });
        }
    }
}

enum RouteStep {
    Done,
    SwapReplay(IncomingMessage),
    CompletedTurn { error: Option<GatewayError> },
}

enum ClaimedTurn {
    Handled,
    SwapReplay(IncomingMessage),
    Active(ActiveTurnGuard),
}

#[derive(Clone, Copy)]
struct TurnClaimRequest<'a> {
    incoming: &'a IncomingMessage,
    session_key: &'a str,
    turn_text: &'a str,
}

impl Gateway {
    /// DM check → session lookup → agent loop → response.
    pub async fn route_message(&self, incoming: &IncomingMessage) -> Result<(), GatewayError> {
        self.route_message_from_sender(incoming, IncomingSender::human())
            .await
    }

    /// Route an incoming message with platform-provided sender metadata.
    ///
    /// Runs the per-session drain in the caller's task because `Gateway` has no
    /// owned handle behind `&self`; caller cancellation drops [`ActiveTurnGuard`]
    /// to clear `active`, preserve leftover steer ahead of queued messages, and
    /// release the session permit without leaking it.
    async fn pop_next_drain_event(
        &self,
        owned_permit: &Option<SessionFencePermit>,
        drained_turns: usize,
    ) -> Option<IncomingMessage> {
        let permit_key = owned_permit.as_ref()?.session_key().to_string();
        let next = {
            let mut busy = self.busy_sessions.write().await;
            busy.pop_next_pending(&permit_key)
        }?;
        if drained_turns > 0 && drained_turns.is_multiple_of(DRAIN_YIELD_INTERVAL) {
            tokio::task::yield_now().await;
        }
        Some(Self::busy_event_to_incoming(next))
    }

    pub async fn route_message_from_sender(
        &self,
        incoming: &IncomingMessage,
        sender: IncomingSender,
    ) -> Result<(), GatewayError> {
        let mut current = incoming.clone();
        let mut owned_permit: Option<SessionFencePermit> = None;
        let mut replayed = false;
        let mut drained_turns: usize = 0;
        let mut first_error: Option<GatewayError> = None;

        loop {
            match self
                .route_message_once_from_sender(&current, sender, replayed, &mut owned_permit)
                .await
            {
                Ok(RouteStep::SwapReplay(next)) => {
                    current = next;
                    replayed = true;
                    continue;
                }
                Ok(RouteStep::CompletedTurn { error }) => {
                    if let Some(err) = error {
                        first_error.get_or_insert(err);
                    }
                    drained_turns += 1;
                }
                Ok(RouteStep::Done) => {}
                Err(err) => {
                    first_error.get_or_insert(err);
                }
            }
            let Some(next) = self.pop_next_drain_event(&owned_permit, drained_turns).await else {
                break;
            };
            current = next;
            replayed = true;
        }
        drop(owned_permit);
        first_error.map_or(Ok(()), Err)
    }

    async fn admit_session_with_lifecycle(
        &self,
        incoming: &IncomingMessage,
        session_key: &str,
    ) -> Result<SessionAdmission, GatewayError> {
        let registry = self.hook_registry.read().await.clone();
        let mut admission = self
            .session_manager
            .admit_session(
                &incoming.platform,
                &incoming.chat_id,
                &incoming.user_id,
                self.browser_retirer.as_ref(),
            )
            .await
            .map_err(|error| GatewayError::Platform(error.to_owned()))?;
        if let Some(registry) = registry {
            let transition =
                std::mem::replace(&mut admission.transition, SessionTransition::Existing);
            if !matches!(transition, SessionTransition::Existing) {
                let incoming = incoming.clone();
                let session_key = session_key.to_string();
                // Once admission commits, the full hook sequence survives a cancelled route.
                let _ = tokio::spawn(async move {
                    Self::run_admission_lifecycle(&registry, &incoming, &session_key, transition)
                        .await;
                })
                .await;
            }
        }
        Ok(admission)
    }

    async fn send_busy_ack_if_enabled(
        &self,
        incoming: &IncomingMessage,
        ack: Option<String>,
    ) -> Result<(), GatewayError> {
        if self.config.display.busy_ack_enabled() {
            if let Some(ack) = ack {
                self.send_message_threaded(
                    &incoming.platform,
                    &incoming.chat_id,
                    &ack,
                    None,
                    Self::reply_thread_id(incoming),
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn step_turn_admission(
        &self,
        req: TurnClaimRequest<'_>,
        permit: Option<SessionFencePermit>,
        from_owned: bool,
    ) -> TurnAdmission {
        let event = Self::incoming_to_busy_event(req.incoming, req.turn_text);
        let mode = self.busy_input_mode();
        let mut busy = self.busy_sessions.write().await;
        match permit {
            Some(permit) if from_owned => busy.enter_owned_turn_with_permit(permit, event, mode),
            Some(permit) => busy.enter_turn_with_permit(permit, event, mode),
            None => busy.try_enter_turn(req.session_key, event, mode),
        }
    }

    fn take_matching_owned_permit(
        owned_permit: &mut Option<SessionFencePermit>,
        session_key: &str,
    ) -> Option<SessionFencePermit> {
        if owned_permit
            .as_ref()
            .is_some_and(|p| p.session_key() == session_key)
        {
            owned_permit.take()
        } else {
            None
        }
    }

    async fn claim_turn_for_session(
        &self,
        req: TurnClaimRequest<'_>,
        owned_permit: &mut Option<SessionFencePermit>,
        admission: &mut SessionAdmission,
    ) -> Result<ClaimedTurn, GatewayError> {
        let mut waited_permit = Self::take_matching_owned_permit(owned_permit, req.session_key);
        let mut from_owned = waited_permit.is_some();
        loop {
            let step = self
                .step_turn_admission(req, waited_permit.take(), from_owned)
                .await;
            from_owned = false;
            match step {
                TurnAdmission::Handled(decision) => {
                    self.send_busy_ack_if_enabled(req.incoming, decision.ack)
                        .await?;
                    return Ok(ClaimedTurn::Handled);
                }
                TurnAdmission::Acquired {
                    permit,
                    swapped_event,
                } => {
                    if let Some(front) = swapped_event {
                        let _ = owned_permit.get_or_insert(permit);
                        return Ok(ClaimedTurn::SwapReplay(Self::busy_event_to_incoming(*front)));
                    }
                    let guard = ActiveTurnGuard::new(
                        Arc::clone(&self.busy_sessions),
                        req.session_key.to_string(),
                        permit,
                    );
                    return Ok(ClaimedTurn::Active(guard));
                }
                TurnAdmission::Contended(waiter) => {
                    waited_permit = Some(waiter.wait().await);
                    *admission = self
                        .admit_session_with_lifecycle(req.incoming, req.session_key)
                        .await?;
                }
            }
        }
    }

    async fn route_message_once_from_sender(
        &self,
        incoming: &IncomingMessage,
        sender: IncomingSender,
        replayed: bool,
        owned_permit: &mut Option<SessionFencePermit>,
    ) -> Result<RouteStep, GatewayError> {
        let access_policy = self.platform_access_policy(&incoming.platform).await;
        let is_slash_command = incoming.text.trim_start().starts_with('/');
        if let Some(policy) = access_policy.as_ref() {
            let source_authorized = {
                let dm_manager = self.dm_manager.read().await;
                dm_manager.is_authorized_source(
                    &incoming.platform,
                    &incoming.user_id,
                    &incoming.chat_id,
                    incoming.is_dm,
                )
            };
            let bypasses_user_allowlist =
                source_authorized || policy.allows_sender_without_user_allowlist(incoming, sender);
            if !incoming.is_dm {
                if policy.is_channel_ignored(&incoming.chat_id) {
                    debug!(
                        platform = incoming.platform,
                        chat_id = incoming.chat_id,
                        "Group message denied: channel is ignored by platform policy"
                    );
                    return Ok(RouteStep::Done);
                }
                if !policy.is_channel_allowed(&incoming.chat_id) {
                    debug!(
                        platform = incoming.platform,
                        chat_id = incoming.chat_id,
                        "Group message denied: channel not in platform allowlist"
                    );
                    return Ok(RouteStep::Done);
                }
                match policy.group_mode {
                    GroupAccessMode::Disabled => {
                        debug!(
                            platform = incoming.platform,
                            user_id = incoming.user_id,
                            "Group traffic denied by platform policy"
                        );
                        return Ok(RouteStep::Done);
                    }
                    GroupAccessMode::Allowlist => {
                        if !bypasses_user_allowlist
                            && !policy.is_user_allowed(&incoming.user_id)
                            && !policy.is_group_chat_authorized(&incoming.chat_id)
                        {
                            self.warn_fail_closed_default_once(&incoming.platform, policy)
                                .await;
                            debug!(
                                platform = incoming.platform,
                                user_id = incoming.user_id,
                                "Group message denied: user not in allowlist"
                            );
                            return Ok(RouteStep::Done);
                        }
                    }
                    GroupAccessMode::Open => {}
                }
            }
            if is_slash_command
                && policy.slash_requires_allowlist
                && policy.has_allowlist()
                && !bypasses_user_allowlist
                && !policy.is_user_allowed(&incoming.user_id)
            {
                self.warn_fail_closed_default_once(&incoming.platform, policy)
                    .await;
                debug!(
                    platform = incoming.platform,
                    user_id = incoming.user_id,
                    "Slash command denied: user not in platform allowlist"
                );
                return Ok(RouteStep::Done);
            }
        }

        // Recorded before the mute check, so a message dropped whilst muted is
        // still suppressed if the platform redelivers it after the unmute.
        // Replayed messages from the busy queue were already accepted once.
        if !replayed && self.should_suppress_duplicate(incoming).await {
            // Outside the macro, which evaluates fields only when logging.
            let message_id = incoming.message_id.as_deref().unwrap_or_default();
            debug!(
                platform = incoming.platform,
                chat_id = incoming.chat_id,
                message_id,
                "Duplicate platform message redelivery suppressed"
            );
            return Ok(RouteStep::Done);
        }

        // A muted chat drops fresh ordinary messages before any reply (the DM
        // pairing challenge included) or session work. A follow-up drained
        // from the busy queue was already accepted.
        let mute_key = crate::chat_mute::chat_key(&incoming.platform, &incoming.chat_id);
        if !is_slash_command
            && !replayed
            && crate::chat_mute::is_muted(
                &hermes_config::hermes_home(),
                &mute_key,
                crate::chat_mute::now(),
            )
        {
            debug!(chat = %mute_key, "Message dropped: chat is muted");
            return Ok(RouteStep::Done);
        }

        // 1. Check DM authorization if this is a direct message
        if incoming.is_dm {
            let dm_manager = self.dm_manager.read().await;
            let decision = dm_manager
                .handle_dm(&incoming.user_id, &incoming.platform)
                .await;

            match decision {
                DmDecision::Allow => {
                    // Proceed
                }
                DmDecision::Pair { message } => {
                    // Send pairing message and return
                    if let Some(msg) = message {
                        self.send_message(&incoming.platform, &incoming.chat_id, &msg, None)
                            .await?;
                    }
                    return Ok(RouteStep::Done);
                }
                DmDecision::Deny => {
                    debug!(
                        user_id = incoming.user_id,
                        platform = incoming.platform,
                        "DM denied for unauthorized user"
                    );
                    return Ok(RouteStep::Done);
                }
            }
        }

        let session_key = self.session_manager.compose_session_key(
            &incoming.platform,
            &incoming.chat_id,
            &incoming.user_id,
        );
        let slash_command = is_slash_command.then(|| {
            let text = Self::normalize_slash_command_text(&incoming.text);
            let result = handle_command(&text);
            (text, result)
        });
        let slash_command = match slash_command {
            Some((text, result @ GatewayCommandResult::ResetSession(_)))
                if !self
                    .config
                    .quick_commands
                    .contains_key(&Self::quick_command_key(&text)) =>
            {
                // An explicit reset is its own session transition. Running
                // policy admission first can discard the same session twice.
                self.execute_slash_command(incoming, &session_key, &text, result, None, None)
                    .await?;
                return Ok(RouteStep::Done);
            }
            command => command,
        };

        // 2. Get or create session
        let mut admission = self
            .admit_session_with_lifecycle(incoming, &session_key)
            .await?;

        let mut agent_text_override: Option<String> = None;

        // Direct slash commands are executed without acquiring a turn permit.
        // Forwarded prompts (skills, /approve retry, ForwardPrompt) fall through
        // to the unified turn-claim gate before enrichment or history mutation.
        if let Some((text, result)) = slash_command {
            match self
                .execute_slash_command(
                    incoming,
                    &session_key,
                    &text,
                    result,
                    admission.browser.as_ref(),
                    Some(admission.generation.clone()),
                )
                .await?
            {
                SlashCommandOutcome::Handled => return Ok(RouteStep::Done),
                SlashCommandOutcome::ForwardToAgent { message } => {
                    agent_text_override = Some(message);
                }
            }
        }

        let agent_text = agent_text_override.as_deref().unwrap_or(&incoming.text);
        let turn_guard = match self
            .claim_turn_for_session(
                TurnClaimRequest {
                    incoming,
                    session_key: &session_key,
                    turn_text: agent_text,
                },
                owned_permit,
                &mut admission,
            )
            .await?
        {
            ClaimedTurn::Handled => return Ok(RouteStep::Done),
            ClaimedTurn::SwapReplay(next) => return Ok(RouteStep::SwapReplay(next)),
            ClaimedTurn::Active(guard) => guard,
        };

        let enriched_text =
            self.enrich_message_with_transcription(&self.enrich_message_with_vision(agent_text));
        self.maybe_apply_smart_model_routing(&session_key, &enriched_text)
            .await;

        // Append and snapshot together so a delayed turn cannot enter the
        // replacement conversation or receive its messages.
        let Some(messages) = self
            .session_manager
            .update_turn_messages(&session_key, &admission.generation, |messages| {
                messages.push(Message::user(enriched_text));
                messages.clone()
            })
            .await
        else {
            let permit = turn_guard.complete(ProcessingOutcome::Cancelled).await;
            let _ = owned_permit.get_or_insert(permit);
            return Ok(RouteStep::Done);
        };
        self.bump_input_usage(&session_key, agent_text.chars().count())
            .await;

        let reaction_plan = Self::reaction_lifecycle_plan(incoming, access_policy.as_ref());
        let reaction_adapter = if reaction_plan.is_some() {
            self.get_adapter(&incoming.platform).await
        } else {
            None
        };
        if let (Some(adapter), Some(message_id), Some(plan)) = (
            &reaction_adapter,
            incoming.message_id.as_deref(),
            reaction_plan,
        ) {
            if let Err(err) = adapter
                .add_reaction(&incoming.chat_id, message_id, plan.start)
                .await
            {
                debug!(
                    platform = incoming.platform,
                    chat_id = incoming.chat_id,
                    message_id = message_id,
                    "Failed to add start reaction: {}",
                    err
                );
            }
        }

        let turn_started = std::time::Instant::now();
        let processing_result = if self.config.streaming_enabled {
            self.route_streaming(
                incoming,
                messages,
                &session_key,
                admission.browser,
                &admission.generation,
            )
            .await
        } else {
            self.route_non_streaming(
                incoming,
                messages,
                &session_key,
                admission.browser,
                &admission.generation,
            )
            .await
        };
        // A command approval is good only for the turn that retries it.
        self.session_manager
            .with_current_generation(&session_key, Some(admission.generation), || {
                hermes_tools::gateway_approval::end_turn(&session_key, turn_started);
            })
            .await;

        if let (Some(adapter), Some(message_id), Some(plan)) = (
            &reaction_adapter,
            incoming.message_id.as_deref(),
            reaction_plan,
        ) {
            if let Err(err) = adapter
                .remove_reaction(&incoming.chat_id, message_id, plan.start)
                .await
            {
                debug!(
                    platform = incoming.platform,
                    chat_id = incoming.chat_id,
                    message_id = message_id,
                    "Failed to remove start reaction: {}",
                    err
                );
            }
            let emoji = if processing_result.is_ok() {
                plan.success
            } else {
                plan.error
            };
            if let Err(err) = adapter
                .add_reaction(&incoming.chat_id, message_id, emoji)
                .await
            {
                debug!(
                    platform = incoming.platform,
                    chat_id = incoming.chat_id,
                    message_id = message_id,
                    "Failed to add completion reaction: {}",
                    err
                );
            }
        }

        let outcome = if processing_result.is_ok() {
            ProcessingOutcome::Success
        } else {
            ProcessingOutcome::Failure
        };
        let permit = turn_guard.complete(outcome).await;
        let _ = owned_permit.get_or_insert(permit);
        if let Err(error) = &processing_result {
            self.send_processing_error_notification(incoming, error)
                .await;
        }
        Ok(RouteStep::CompletedTurn {
            error: processing_result.err(),
        })
    }

    async fn warn_fail_closed_default_once(&self, platform: &str, policy: &PlatformAccessPolicy) {
        let Some(message) = policy.fail_closed_default_warning(platform) else {
            return;
        };
        let key = format!("{}:{message}", platform.trim().to_ascii_lowercase());
        let mut warned = self.fail_closed_default_warnings.write().await;
        if warned.insert(key) {
            warn!(platform = %platform, "{}", message);
        }
    }

    async fn send_processing_error_notification(
        &self,
        incoming: &IncomingMessage,
        original_error: &GatewayError,
    ) -> bool {
        let detail: String = original_error.to_string().chars().take(300).collect();
        let notice = format!(
            "Sorry, I encountered an error ({}).\n{}\nTry again or use /reset to start a fresh session.",
            Self::gateway_error_variant_name(original_error),
            detail
        );

        match self
            .send_message_threaded(
                &incoming.platform,
                &incoming.chat_id,
                &notice,
                Some(ParseMode::Plain),
                Self::reply_thread_id(incoming),
            )
            .await
        {
            Ok(()) => true,
            Err(notify_error) => {
                error!(
                    platform = %incoming.platform,
                    chat_id = %incoming.chat_id,
                    original_error = %original_error,
                    notify_error = %notify_error,
                    "failed to send gateway error notification"
                );
                false
            }
        }
    }

    fn gateway_error_variant_name(error: &GatewayError) -> &'static str {
        match error {
            GatewayError::ConnectionFailed(_) => "ConnectionFailed",
            GatewayError::SendFailed(_) => "SendFailed",
            GatewayError::Platform(_) => "Platform",
            GatewayError::Auth(_) => "Auth",
            GatewayError::RateLimited { .. } => "RateLimited",
            GatewayError::SessionExpired(_) => "SessionExpired",
        }
    }

    fn quick_command_key(raw: &str) -> String {
        raw.trim()
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .replace('-', "_")
    }

    fn split_slash_command(input: &str) -> (String, String) {
        let trimmed = input.trim();
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let cmd = parts.next().unwrap_or(trimmed).to_string();
        let args = Self::normalize_slash_command_arg_dashes(parts.next().unwrap_or_default())
            .trim()
            .to_string();
        (cmd, args)
    }

    fn normalize_slash_command_text(input: &str) -> String {
        let (cmd, args) = Self::split_slash_command(input);
        if args.is_empty() {
            cmd
        } else {
            format!("{cmd} {args}")
        }
    }

    fn normalize_slash_command_arg_dashes(args: &str) -> String {
        let mut normalized = args.to_string();
        for dash in ['\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}', '\u{2212}'] {
            normalized = normalized.replace(&format!("{dash}{dash}"), "--");
        }
        for dash in ['\u{2012}', '\u{2013}', '\u{2015}', '\u{2212}'] {
            normalized = normalized.replace(dash, "-");
        }
        normalized.replace('\u{2014}', "--")
    }

    async fn run_quick_exec(
        name: &str,
        command: &str,
        timeout_secs: u64,
    ) -> Result<String, GatewayError> {
        let child = tokio::process::Command::new("sh")
            .env_clear()
            .envs(hermes_core::subprocess_env::hermes_subprocess_env(false))
            .arg("-c")
            .arg(command)
            .kill_on_drop(true)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .suppress_windows_console()
            .output();
        let output = match tokio::time::timeout(Duration::from_secs(timeout_secs), child).await {
            Ok(result) => result.map_err(|e| {
                GatewayError::Platform(format!("quick command `{name}` failed: {e}"))
            })?,
            Err(_) => {
                return Ok(format!(
                    "Quick command `{name}` timed out after {timeout_secs}s."
                ));
            }
        };

        let stdout = String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string();
        if !stdout.trim().is_empty() {
            return Ok(stdout);
        }
        let stderr = String::from_utf8_lossy(&output.stderr)
            .trim_end()
            .to_string();
        if !stderr.trim().is_empty() {
            return Ok(stderr);
        }
        Ok("Quick command completed with no output.".to_string())
    }

    async fn resolve_quick_command(&self, input: &str) -> Result<Option<String>, GatewayError> {
        let (cmd, args) = Self::split_slash_command(input);
        let key = Self::quick_command_key(&cmd);
        let Some(quick) = self.config.quick_commands.get(&key).cloned() else {
            return Ok(None);
        };

        match quick.kind.trim().to_ascii_lowercase().as_str() {
            "exec" => {
                let Some(command) = quick.command.as_deref().filter(|v| !v.trim().is_empty())
                else {
                    return Ok(Some(format!(
                        "Quick command `{key}` has no command defined."
                    )));
                };
                Ok(Some(
                    Self::run_quick_exec(&key, command, quick.timeout_secs()).await?,
                ))
            }
            "alias" => {
                let Some(target) = quick.target.as_deref().filter(|v| !v.trim().is_empty()) else {
                    return Ok(Some(format!(
                        "Quick command `{key}` has no target defined."
                    )));
                };
                let mut rewritten = target.trim().to_string();
                if !args.is_empty() {
                    rewritten.push(' ');
                    rewritten.push_str(&args);
                }
                Ok(match handle_command(&rewritten) {
                    GatewayCommandResult::Reply(text)
                    | GatewayCommandResult::ShowHelp(text)
                    | GatewayCommandResult::Unknown(text)
                    | GatewayCommandResult::ResetSession(text)
                    | GatewayCommandResult::ToggleVerbose(text)
                    | GatewayCommandResult::ToggleYolo(text)
                    | GatewayCommandResult::ToggleReasoning(text)
                    | GatewayCommandResult::ShowUsage(text)
                    | GatewayCommandResult::ShowStatus(text)
                    | GatewayCommandResult::ShowVersion(text)
                    | GatewayCommandResult::CompressContext(text)
                    | GatewayCommandResult::StopAgent(text) => Some(text),
                    GatewayCommandResult::QueuePrompt { prompt } => Some(format!(
                        "🧵 Queued follow-up for the active session: {prompt}"
                    )),
                    GatewayCommandResult::SteerPrompt { prompt } => {
                        Some(format!("🧭 Steering instruction accepted: {prompt}"))
                    }
                    GatewayCommandResult::SwitchModel { request } => {
                        Some(format!("🔀 Model switch alias parsed: {}", request.model))
                    }
                    GatewayCommandResult::SwitchFast { reply, .. }
                    | GatewayCommandResult::SwitchPersonality { reply, .. }
                    | GatewayCommandResult::SetTitle { reply, .. }
                    | GatewayCommandResult::SetHome { reply, .. } => Some(reply),
                    _ => Some(format!("Quick command `{key}` routed to `{rewritten}`.")),
                })
            }
            other => Ok(Some(format!(
                "Quick command `{key}` has unsupported type `{other}`."
            ))),
        }
    }
}
