// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// Typed execution mode for the unified agent loop driver.
///
/// Encapsulates streaming-only state (scrubber, housekeeping mute, turn-break
/// delimiters, and streaming-first LLM collection) without scattering streaming
/// conditionals through the core turn driver.
enum RunMode {
    Blocking,
    Streaming(StreamDriver),
}

struct StreamDriver {
    stream_mute: Arc<AtomicBool>,
    stream_needs_break: Arc<AtomicBool>,
    stream_scrubber: Arc<Mutex<StreamingContextScrubber>>,
    streamed_text: StreamedText,
    attempt: Arc<Mutex<AttemptText>>,
    on_chunk: Box<dyn Fn(StreamChunk) + Send + Sync>,
}

/// The reply text 1 streamed request has sent to the caller.
#[derive(Default)]
struct AttemptText {
    chars: usize,
    /// A turn break was still to be written when the request started.
    break_pending: bool,
    /// The run sends no more text: the caller shows the finished reply instead.
    ended: bool,
}

/// Sent by the stream collector when it starts a reply again after a dropped connection.
fn withdraw_text_chunk() -> StreamChunk {
    StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: None,
            tool_calls: None,
            extra: Some(serde_json::json!({"control": "withdraw_text"})),
        }),
        finish_reason: None,
        usage: None,
    }
}

fn is_text_withdrawal(delta: &hermes_core::StreamDelta) -> bool {
    delta
        .extra
        .as_ref()
        .is_some_and(|extra| extra["control"] == "withdraw_text")
}

enum LlmAttemptOutcome {
    Response(LlmResponse),
    EarlyReturn(Result<AgentResult, AgentError>),
    /// The request was refused as too long, and the user saw no reply text from it.
    TooLong(AgentError),
}

impl LlmAttemptOutcome {
    fn failed(err: AgentError, text_shown: bool) -> Self {
        if !text_shown
            && !matches!(err, AgentError::Io(_))
            && (matches!(err, AgentError::ContextTooLong)
                || classify_error(&err.to_string()) == ErrorClass::ContextOverflow)
        {
            return Self::TooLong(err);
        }
        Self::EarlyReturn(Err(err))
    }
}

impl StreamDriver {
    fn new(
        raw_emit: Box<dyn Fn(StreamChunk) + Send + Sync>,
        streamed_text: StreamedText,
    ) -> Self {
        let stream_mute = Arc::new(AtomicBool::new(false));
        let stream_needs_break = Arc::new(AtomicBool::new(false));
        let stream_scrubber = Arc::new(Mutex::new(StreamingContextScrubber::new()));
        let mute_for_emit = stream_mute.clone();
        let break_for_emit = stream_needs_break.clone();
        let scrubber_for_emit = stream_scrubber.clone();
        let attempt = Arc::new(Mutex::new(AttemptText::default()));
        let attempt_for_emit = attempt.clone();
        let counted_emit = move |mut chunk: StreamChunk| {
            if let Some(text) = chunk.delta.as_mut().and_then(|delta| delta.content.take()) {
                let mut attempt = attempt_for_emit.lock().unwrap_or_else(|e| e.into_inner());
                if !attempt.ended {
                    attempt.chars += text.chars().count();
                    chunk.delta.as_mut().expect("held the text").content = Some(text);
                }
            }
            raw_emit(chunk);
        };
        let on_chunk: Box<dyn Fn(StreamChunk) + Send + Sync> =
            Box::new(move |chunk: StreamChunk| {
                emit_scrubbed_stream_chunk(
                    chunk,
                    &counted_emit,
                    &mute_for_emit,
                    &break_for_emit,
                    &scrubber_for_emit,
                );
            });
        Self {
            stream_mute,
            stream_needs_break,
            stream_scrubber,
            streamed_text,
            attempt,
            on_chunk,
        }
    }

    fn begin_attempt(&self) {
        let mut attempt = self.attempt.lock().unwrap_or_else(|e| e.into_inner());
        attempt.chars = 0;
        attempt.break_pending = self.stream_needs_break.load(Ordering::Acquire);
    }

    /// Takes back the text of the request that has just been dropped, before it is sent again.
    fn withdraw_text(&self) {
        // It can still hold text that looked like the start of a tag.
        *self
            .stream_scrubber
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = StreamingContextScrubber::new();
        let chars = {
            let mut attempt = self.attempt.lock().unwrap_or_else(|e| e.into_inner());
            self.stream_needs_break
                .store(attempt.break_pending, Ordering::Release);
            let chars = std::mem::take(&mut attempt.chars);
            attempt.ended |= chars > 0 && self.streamed_text == StreamedText::RepeatedAtEnd;
            chars
        };
        if chars > 0 && self.streamed_text == StreamedText::CanWithdraw {
            self.emit_control(serde_json::json!({"control": "withdraw_text", "chars": chars}));
        }
    }

    fn emit_control(&self, extra: Value) {
        (self.on_chunk)(StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: None,
                tool_calls: None,
                extra: Some(extra),
            }),
            finish_reason: None,
            usage: None,
        });
    }

    /// Shows a reply that came whole as its stream would have: some callers read the turn's
    /// text only from the stream.
    fn emit_whole_reply(&self, agent: &AgentLoop, reply: &LlmResponse) {
        if let Some(thinking) = reply
            .message
            .reasoning_content
            .as_deref()
            .filter(|t| !t.is_empty())
        {
            if let Some(cb) = &agent.callbacks.on_thinking {
                cb(thinking);
            }
            (self.on_chunk)(StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: None,
                    tool_calls: None,
                    extra: Some(serde_json::json!({"thinking": thinking})),
                }),
                finish_reason: None,
                usage: None,
            });
        }
        let text = reply.message.content.as_deref().unwrap_or_default();
        let text = crate::memory_manager::sanitize_context(text);
        if !text.is_empty() {
            if let Some(cb) = &agent.callbacks.on_stream_delta {
                cb(&text);
            }
            (self.on_chunk)(StreamChunk {
                delta: Some(hermes_core::StreamDelta {
                    content: Some(text),
                    tool_calls: None,
                    extra: None,
                }),
                finish_reason: None,
                usage: None,
            });
        }
        (self.on_chunk)(StreamChunk {
            delta: None,
            finish_reason: reply.finish_reason.clone(),
            usage: reply.usage.clone(),
        });
    }
}

fn emit_scrubbed_stream_chunk(
    chunk: StreamChunk,
    raw_emit: &(dyn Fn(StreamChunk) + Send + Sync),
    mute: &AtomicBool,
    needs_break: &AtomicBool,
    scrubber: &Mutex<StreamingContextScrubber>,
) {
    let StreamChunk {
        delta,
        finish_reason,
        usage,
    } = chunk;
    if let Some(delta_val) = delta {
        emit_delta_chunk(
            delta_val,
            finish_reason,
            usage,
            raw_emit,
            mute,
            needs_break,
            scrubber,
        );
        return;
    }
    let scrubbed_tail = scrubber.lock().unwrap_or_else(|e| e.into_inner()).flush();
    if !scrubbed_tail.is_empty() {
        raw_emit(StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: Some(scrubbed_tail),
                tool_calls: None,
                extra: None,
            }),
            finish_reason: None,
            usage: None,
        });
    }
    raw_emit(StreamChunk {
        delta: None,
        finish_reason,
        usage,
    });
}

fn emit_delta_chunk(
    delta_val: hermes_core::StreamDelta,
    finish_reason: Option<String>,
    usage: Option<UsageStats>,
    raw_emit: &(dyn Fn(StreamChunk) + Send + Sync),
    mute: &AtomicBool,
    needs_break: &AtomicBool,
    scrubber: &Mutex<StreamingContextScrubber>,
) {
    let Some(content) = delta_val.content.clone() else {
        raw_emit(StreamChunk {
            delta: Some(delta_val),
            finish_reason,
            usage,
        });
        return;
    };
    if mute.load(Ordering::Acquire) {
        return;
    }
    let mut out = if needs_break.swap(false, Ordering::AcqRel) {
        format!("\n\n{}", content)
    } else {
        content
    };
    out = scrubber
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .feed(&out);
    if out.is_empty() {
        return;
    }
    raw_emit(StreamChunk {
        delta: Some(hermes_core::StreamDelta {
            content: Some(out),
            tool_calls: delta_val.tool_calls,
            extra: delta_val.extra,
        }),
        finish_reason,
        usage,
    });
}

struct LlmAttemptParams<'a> {
    turn_runtime_route: Option<&'a TurnRuntimeRoute>,
    active_model: &'a str,
    max_tokens: Option<u32>,
    inner_attempt: u32,
    /// The last reply held only reasoning, so this request asks for the answer.
    remind_to_answer: bool,
    api_start: Instant,
}

impl RunMode {
    fn replay_mode(&self) -> &'static str {
        match self {
            Self::Blocking => "run",
            Self::Streaming(_) => "stream",
        }
    }

    fn is_streaming(&self) -> bool {
        matches!(self, Self::Streaming(_))
    }

    fn unmute_if_muted(&self) {
        if let Self::Streaming(driver) = self {
            if driver.stream_mute.swap(false, Ordering::AcqRel) {
                driver.emit_control(serde_json::json!({
                    "control": "mute_post_response",
                    "enabled": false
                }));
            }
        }
    }

    fn update_housekeeping_mute(&self, tool_calls: &[ToolCall], assistant_msg: &Message) {
        let Self::Streaming(driver) = self else {
            return;
        };
        let all_housekeeping = tool_calls.iter().all(|tc| {
            matches!(
                tc.function.name.as_str(),
                "memory" | "todo" | "skill_manage" | "session_search"
            )
        });
        let should_mute =
            all_housekeeping && AgentLoop::assistant_visible_text_after_think_blocks(assistant_msg);
        if driver.stream_mute.swap(should_mute, Ordering::AcqRel) != should_mute {
            driver.emit_control(serde_json::json!({
                "control": "mute_post_response",
                "enabled": should_mute
            }));
        }
    }

    fn emit_turn_break(&self) {
        if let Self::Streaming(driver) = self {
            driver.stream_needs_break.store(true, Ordering::Release);
            driver.emit_control(serde_json::json!({"control": "stream_break"}));
        }
    }

    async fn call_llm_attempt(
        &self,
        agent: &AgentLoop,
        state: &mut RunLoopState,
        params: &LlmAttemptParams<'_>,
        llm_span: &mut otel_genai::LlmSpanRecorder,
    ) -> LlmAttemptOutcome {
        if let Self::Streaming(driver) = self {
            // Retries, and so every completion reminder, take the blocking path.
            if params.inner_attempt == 0 {
                return call_streaming_attempt(agent, state, driver, params, llm_span).await;
            }
        }
        call_blocking_attempt(agent, state, params, None).await
    }
}

fn record_stream_delta(seen: &mut (String, bool), delta: &hermes_core::StreamDelta) {
    if let Some(text) = delta.content.as_deref() {
        seen.0.push_str(text);
    }
    let has_thinking = delta
        .extra
        .as_ref()
        .and_then(|extra| extra.get("thinking"))
        .and_then(|v| v.as_str())
        .is_some_and(|t| !t.is_empty());
    let has_tools = delta.tool_calls.as_ref().is_some_and(|tc| !tc.is_empty());
    if has_thinking || has_tools {
        seen.1 = true;
    }
}

fn stream_failure_outcome(
    agent: &AgentLoop,
    params: &LlmAttemptParams<'_>,
    seen: &Mutex<(String, bool)>,
    err: AgentError,
) -> LlmAttemptOutcome {
    let api_elapsed = params.api_start.elapsed().as_millis() as u64;
    agent.update_route_learning(
        params.turn_runtime_route,
        Some(params.active_model),
        api_elapsed,
        false,
    );
    let output_shown = {
        let seen = seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !seen.0.is_empty() || seen.1
    };
    LlmAttemptOutcome::failed(err, output_shown)
}

async fn call_streaming_attempt(
    agent: &AgentLoop,
    state: &mut RunLoopState,
    driver: &StreamDriver,
    params: &LlmAttemptParams<'_>,
    llm_span: &mut otel_genai::LlmSpanRecorder,
) -> LlmAttemptOutcome {
    // A failed stream returns no text, but the user has already seen some of it.
    let seen = Mutex::new((String::new(), false));
    driver.begin_attempt();
    let on_chunk = |chunk: StreamChunk| {
        if let Some(delta) = chunk.delta.as_ref() {
            let mut seen = seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if is_text_withdrawal(delta) {
                // The next attempt sends the text again from its start.
                *seen = (String::new(), false);
                driver.withdraw_text();
                return;
            }
            record_stream_delta(&mut seen, delta);
        }
        (driver.on_chunk)(chunk);
    };
    let outcome = match agent
        .collect_stream_llm_response(
            &state.ctx,
            &state.tool_schemas,
            params.turn_runtime_route,
            params.active_model,
            params.max_tokens,
            &on_chunk,
        )
        .await
    {
        Ok(StreamCollectOutcome::Complete(resp)) => LlmAttemptOutcome::Response(resp),
        Ok(StreamCollectOutcome::LifetimeExceeded(cap)) => {
            LlmAttemptOutcome::EarlyReturn(Err(AgentError::Timeout(format!(
                "Response still streaming after {}s. Raise agent.stream_max_lifetime or set it to 0 to disable the cap.",
                cap.as_secs_f64()
            ))))
        }
        Ok(StreamCollectOutcome::Interrupted(partial)) => {
            handle_stream_interrupt(agent, state, partial, llm_span)
        }
        Ok(StreamCollectOutcome::Refused(err)) => {
            let outcome = call_blocking_attempt(agent, state, params, Some(err)).await;
            if let LlmAttemptOutcome::Response(reply) = &outcome {
                driver.emit_whole_reply(agent, reply);
            }
            outcome
        }
        Err(e @ AgentError::Config(_)) => LlmAttemptOutcome::EarlyReturn(Err(e)),
        Err(e) => stream_failure_outcome(agent, params, &seen, e),
    };
    if matches!(outcome, LlmAttemptOutcome::EarlyReturn(Err(_))) {
        state.extend_cut_reply(
            &seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0,
        );
    }
    outcome
}

fn handle_stream_interrupt(
    agent: &AgentLoop,
    state: &mut RunLoopState,
    mut partial: LlmResponse,
    llm_span: &mut otel_genai::LlmSpanRecorder,
) -> LlmAttemptOutcome {
    if let Some(ref u) = partial.usage {
        llm_span.observe_usage(partial.model.as_str(), u);
        state.accumulated_usage = Some(merge_usage(state.accumulated_usage.clone(), u));
        // With a session budget, the estimate charged for the request already covers this.
        if agent.session_budget().is_none() {
            state.session_cost_usd +=
                estimate_usage_cost_usd(u, partial.model.as_str(), &agent.config).unwrap_or(0.0);
        }
    }
    state.join_cut_reply(&mut partial.message);
    // Its calls never run, and providers refuse an empty reply or a call without a result.
    let message = AgentLoop::without_tool_calls(partial.message);
    let has_content = message
        .content
        .as_deref()
        .is_some_and(|text| !text.trim().is_empty());
    if has_content {
        state.ctx.add_message(message);
    }
    LlmAttemptOutcome::EarlyReturn(Ok(state.graceful_interrupt(agent)))
}

async fn call_blocking_attempt(
    agent: &AgentLoop,
    state: &mut RunLoopState,
    params: &LlmAttemptParams<'_>,
    refused: Option<AgentError>,
) -> LlmAttemptOutcome {
    // The reminder goes in a copy, so stored history never holds it.
    let reminded = params.remind_to_answer.then(|| {
        let mut ctx = state.ctx.clone();
        AgentLoop::add_completion_reminder(ctx.get_messages_mut());
        ctx
    });
    let ctx = reminded.as_ref().unwrap_or(&state.ctx);
    let (tools, route) = (&state.tool_schemas, params.turn_runtime_route);
    let call =
        Box::pin(agent.call_llm_after_refusal(ctx, tools, route, params.max_tokens, refused));
    // A stop must not wait for a slow model or for the pause before a retry.
    let response = tokio::select! {
        biased;
        () = agent.interrupt.interrupted() => {
            Err(AgentError::Interrupted { message: None })
        }
        response = call => response,
    };
    match response {
        Ok(r) => LlmAttemptOutcome::Response(r),
        // A fallback request words an interrupt as its own failure.
        Err(_) if agent.interrupt.take_interrupt_graceful().is_some() => {
            LlmAttemptOutcome::EarlyReturn(Ok(state.graceful_interrupt(agent)))
        }
        Err(e) => {
            let api_elapsed = params.api_start.elapsed().as_millis() as u64;
            agent.update_route_learning(
                params.turn_runtime_route,
                Some(params.active_model),
                api_elapsed,
                false,
            );
            LlmAttemptOutcome::failed(e, false)
        }
    }
}
