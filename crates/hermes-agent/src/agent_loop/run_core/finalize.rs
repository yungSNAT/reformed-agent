fn claims_verification(reply: &str) -> bool {
    const NEGATIONS: &[&str] = &[
        "no",
        "not",
        "none",
        "nothing",
        "zero",
        "0",
        "never",
        "without",
        "unable",
        "skipped",
        "untested",
        "unverified",
        "didn't",
        "haven't",
        "hasn't",
        "isn't",
        "aren't",
        "doesn't",
        "don't",
        "wasn't",
        "weren't",
        "couldn't",
        "wouldn't",
        "can't",
        "cannot",
        "won't",
    ];
    const CONTEXT: &[&str] = &[
        "test", "tests", "spec", "specs", "suite", "ci", "check", "checks", "build", "lint",
        "clippy", "status",
    ];
    const TRIMS: &[char] = &[
        '`', ',', ':', ';', '.', '!', '?', '(', ')', '*', '"', '\'', '[', ']',
    ];
    let tokenize = |text: &str| -> Vec<String> {
        text.to_ascii_lowercase()
            .replace('’', "'")
            .split(|c: char| c.is_whitespace() || matches!(c, '/' | ':' | '='))
            .map(|w| w.trim_matches(TRIMS).to_owned())
            .filter(|w| !w.is_empty())
            .collect()
    };
    reply.split(['.', ';', '!', '\n']).any(|sentence| {
        let sent_lower = sentence.to_ascii_lowercase().replace('’', "'");
        let unrun = sent_lower.contains("no tests run")
            || sent_lower.contains("did not run")
            || sent_lower.contains("didn't run");
        let mut carry_negated = false;
        sentence.split(',').any(|clause| {
            let tokens = tokenize(clause);
            let has_context = tokens.iter().any(|w| CONTEXT.contains(&w.as_str()));
            let contrast_open = tokens.first().is_some_and(|w| {
                matches!(
                    w.as_str(),
                    "but" | "yet" | "however" | "now" | "then" | "though"
                )
            });
            let is_continuation = !contrast_open
                && (tokens
                    .first()
                    .is_some_and(|w| matches!(w.as_str(), "or" | "nor"))
                    || (tokens.len() <= 2 && !has_context));
            if carry_negated && is_continuation {
                return false;
            }
            let negated_at = |idx: usize| {
                tokens[..idx]
                    .iter()
                    .any(|prev| NEGATIONS.contains(&prev.as_str()))
            };
            let mut saw_negated_claim = false;
            if !unrun {
                for (idx, pair) in tokens.windows(2).enumerate() {
                    if pair == ["clippy", "clean"] || pair == ["0", "failures"] {
                        if negated_at(idx) {
                            saw_negated_claim = true;
                        } else {
                            carry_negated = false;
                            return true;
                        }
                    }
                }
            }
            let found = tokens.iter().enumerate().any(|(idx, word)| {
                let negated = negated_at(idx);
                if word == "built" && negated {
                    saw_negated_claim = true;
                    return false;
                }
                let strong_claim = matches!(
                    word.as_str(),
                    "passes"
                        | "compiles"
                        | "compiled"
                        | "succeeds"
                        | "succeeded"
                        | "verified"
                        | "validated"
                        | "tested"
                );
                let context_claim = has_context
                    && matches!(
                        word.as_str(),
                        "pass" | "passed" | "passing" | "green" | "checked"
                    );
                if !(strong_claim || context_claim) {
                    return false;
                }
                if negated {
                    saw_negated_claim = true;
                    false
                } else {
                    true
                }
            });
            carry_negated = saw_negated_claim;
            found
        })
    })
}

impl AgentLoop {
    /// Handles a turn whose assistant response has no tool calls.
    /// Returns `Some(AgentResult)` when the loop finishes naturally, or `None`
    /// when a continuation / finalizer / objective-guard retry was injected.
    async fn handle_no_tool_calls_turn(
        &self,
        state: &mut RunLoopState,
        mode: &RunMode,
        assistant_msg: &Message,
        history_includes_tool: bool,
    ) -> Option<AgentResult> {
        if self.maybe_retry_codex_ack(state, assistant_msg, history_includes_tool) {
            return None;
        }
        let visible = Self::finalizer_visible_text(state, assistant_msg);
        if self.maybe_retry_finalizers(state, &visible) {
            return None;
        }
        state.reset_finalizer_retries();
        if self.maybe_retry_objective_guard(state, assistant_msg) {
            return None;
        }
        Some(self.finish_naturally(state, mode, assistant_msg).await)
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

    fn finalizer_visible_text(state: &mut RunLoopState, assistant_msg: &Message) -> String {
        let visible =
            strip_think_blocks_for_ack(assistant_msg.content.as_deref().unwrap_or_default());
        if visible.trim().is_empty() {
            if let Some(fallback) = state.last_content_with_tools.take() {
                if let Some(last) = state.ctx.get_messages_mut().last_mut() {
                    last.content = Some(fallback.clone());
                    return fallback;
                }
            }
        }
        visible
    }

    fn maybe_retry_finalizers(&self, state: &mut RunLoopState, content: &str) -> bool {
        if self.maybe_retry_web_or_workspace_finalizer(
            &mut state.ctx,
            content,
            state.finalizers_apply,
            &mut state.finalizer_web_research_retries,
            &mut state.finalizer_google_workspace_retries,
        ) {
            return true;
        }
        // A rewrite prompt must not replace the task that opened this turn.
        if self.maybe_retry_focus_or_repo_finalizer(state, content) {
            return true;
        }
        if self.maybe_retry_evidence_finalizer(state, content) {
            return true;
        }
        if self.maybe_retry_output_quality_finalizer(state, content) {
            return true;
        }
        self.maybe_retry_action_execution_finalizer(state, content)
    }

    fn maybe_retry_evidence_finalizer(&self, state: &mut RunLoopState, content: &str) -> bool {
        if self.config.isolated
            || (!claims_verification(content)
                && completed_requested_edit(
                    &finalizer_task(&state.steers, state.ctx.get_messages()),
                    &state.completed_files,
                ))
            || !finalizer_claim_requires_evidence_retry(
                state.ctx.get_messages(),
                content,
                state.finalizer_evidence_retries,
            )
        {
            return false;
        }
        state.finalizer_evidence_retries = state.finalizer_evidence_retries.saturating_add(1);
        state.ctx.add_message(Message::system(
            "[SYSTEM] Finalizer evidence contract: include explicit evidence lines and confidence calibration.\n\
             Required format:\n\
             - confidence=<high|medium|low>\n\
             - file=<absolute-or-repo-path>\n\
             - cmd=<verification command or exact probe>\n\
             - every file/path evidence marker must refer to a path that exists now\n\
             If evidence is missing, state `objective_state=unproven` and blockers.",
        ));
        state.ctx.add_message(Message::user(
            "Re-issue the final response with explicit evidence + confidence now.",
        ));
        true
    }

    fn maybe_retry_output_quality_finalizer(
        &self,
        state: &mut RunLoopState,
        content: &str,
    ) -> bool {
        if !finalizer_output_quality_requires_retry(content, state.finalizer_output_quality_retries)
        {
            return false;
        }
        state.finalizer_output_quality_retries =
            state.finalizer_output_quality_retries.saturating_add(1);
        self.emit_status(
            "lifecycle",
            "Detected templated/duplicated output; forcing concrete unique rewrite.",
        );
        state.ctx.add_message(Message::system(
            "[SYSTEM] Output quality contract: do not use placeholders or template filler.\n\
             Requirements:\n\
             - no unresolved placeholders (`[URL](URL)`, `(URL)`, `pack of authors`, `<insert...>`)\n\
             - no repeated list items or duplicated paragraphs\n\
             - provide concrete, unique, user-relevant items only; if unknown, mark as `UNPROVEN` instead of fabricating.",
        ));
        state.ctx.add_message(Message::user(
            "Re-issue the response now with concrete unique items and zero placeholders.",
        ));
        true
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

    fn maybe_retry_objective_guard(
        &self,
        state: &mut RunLoopState,
        assistant_msg: &Message,
    ) -> bool {
        let (active, requires_analytics, deep_audit_required) =
            objective_guard_policy(state.ctx.get_messages());
        if !active {
            return false;
        }
        let assistant_text = assistant_msg.content.as_deref().unwrap_or_default();
        let max_guard_retries = if deep_audit_required {
            OBJECTIVE_DEEP_AUDIT_MAX_RETRIES
        } else {
            OBJECTIVE_GUARD_MAX_RETRIES
        };
        if objective_guard_satisfied(assistant_text, requires_analytics, deep_audit_required)
            || state.objective_guard_retries >= max_guard_retries
        {
            return false;
        }
        state.objective_guard_retries = state.objective_guard_retries.saturating_add(1);
        state
            .ctx
            .add_message(Message::system(objective_guard_retry_prompt(
                requires_analytics,
                deep_audit_required,
            )));
        state.ctx.add_message(Message::user(
            "Re-issue the final response with required verified sections now.",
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
                "session_cost_usd": state.session_cost_usd,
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
