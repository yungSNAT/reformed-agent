static DEFAULT_FALLBACK_CAPABILITY_LOOKUP: crate::fallback::DefaultCapabilityLookup =
    crate::fallback::DefaultCapabilityLookup;

struct LlmDispatchRequest<'a> {
    messages: &'a [Message],
    tool_schemas: &'a [ToolSchema],
    max_tokens: Option<u32>,
}

struct ToolPayloadFatalCtx<'a> {
    target: &'a AttemptRuntime,
    route: Option<&'a TurnRuntimeRoute>,
    model: &'a str,
    active_provider: &'a str,
    req: &'a LlmDispatchRequest<'a>,
    reqs: &'a crate::fallback::FallbackRequestRequirements,
    err_str: String,
}

#[derive(Default)]
struct OAuthReplayTracker {
    per_identity: HashMap<String, OAuthUnauthorizedRetry>,
}

impl OAuthReplayTracker {
    fn entry_for(&mut self, provider_name: &str) -> &mut OAuthUnauthorizedRetry {
        let key = crate::provider_profiles::canonical_store_provider_id(provider_name)
            .map(str::to_string)
            .unwrap_or_else(|| crate::fallback::runtime_provider_identity(provider_name));
        self.per_identity.entry(key).or_default()
    }
}

enum CandidateDispatchError {
    BuildFailed(AgentError),
    RequestFailed(AgentError),
    Interrupted(AgentError),
}

enum FallbackDispatchOutcome {
    Recovered(Box<hermes_core::LlmResponse>),
    Interrupted(AgentError),
    Exhausted {
        errors: Vec<String>,
        any_dispatched: bool,
    },
}

impl AgentLoop {
    /// Override the capability and `:free`-tier policy applied to fallback candidates.
    pub fn with_fallback_policy(mut self, policy: crate::fallback::FallbackPolicy) -> Self {
        self.fallback_policy = policy;
        self
    }

    /// Override the offline model-capability lookup used during fallback policy checks.
    pub fn with_fallback_capability_lookup(
        mut self,
        lookup: Arc<dyn crate::fallback::ModelCapabilityLookup>,
    ) -> Self {
        self.fallback_capability_lookup = Some(lookup);
        self
    }

    /// Inspect the active fallback candidate policy.
    pub fn fallback_policy(&self) -> &crate::fallback::FallbackPolicy {
        &self.fallback_policy
    }

    fn fallback_lookup(&self) -> &dyn crate::fallback::ModelCapabilityLookup {
        self.fallback_capability_lookup
            .as_deref()
            .unwrap_or(&DEFAULT_FALLBACK_CAPABILITY_LOOKUP)
    }

    fn known_runtime_provider_names(&self) -> Vec<&str> {
        self.config
            .runtime_providers
            .keys()
            .map(String::as_str)
            .collect()
    }

    fn parse_model_spec_for_loop(
        &self,
        default_provider: &str,
        raw: &str,
    ) -> crate::fallback::ParsedModelSpec {
        let known = self.known_runtime_provider_names();
        crate::fallback::parse_model_spec(default_provider, raw, &known)
    }

    fn collect_configured_fallback_candidates(
        &self,
        default_provider: &str,
    ) -> Vec<crate::fallback::FallbackCandidate> {
        let known = self.known_runtime_provider_names();
        let mut out = Vec::new();
        for model in &self.config.retry.fallback_models {
            if let Some(cand) = crate::fallback::FallbackCandidate::parse(
                model,
                default_provider,
                &known,
                crate::fallback::FallbackCandidateSource::ExplicitList,
            ) {
                out.push(cand);
            }
        }
        if let Some(ref fallback) = self.config.retry.fallback_model {
            if let Some(cand) = crate::fallback::FallbackCandidate::parse(
                fallback,
                default_provider,
                &known,
                crate::fallback::FallbackCandidateSource::ExplicitSingleton,
            ) {
                out.push(cand);
            }
        }
        out
    }

    fn resolve_dynamic_failover_candidate(
        &self,
        active_model: &str,
        active_provider: &str,
    ) -> Option<crate::fallback::FallbackCandidate> {
        let known = self.known_runtime_provider_names();
        let active_spec = crate::fallback::parse_model_spec(active_provider, active_model, &known);
        if let Some(raw_cand) =
            preferred_tool_payload_fallback_model(active_provider, &active_spec.model)
        {
            let parsed = crate::fallback::parse_model_spec(active_provider, &raw_cand, &known);
            let raw = if raw_cand.trim().eq_ignore_ascii_case(&parsed.model) {
                format!("{}:{}", parsed.provider, parsed.model)
            } else {
                raw_cand.trim().to_string()
            };
            return Some(crate::fallback::FallbackCandidate {
                raw,
                provider: parsed.provider,
                model: parsed.model,
                is_free: parsed.is_free,
                source: crate::fallback::FallbackCandidateSource::Dynamic,
            });
        }
        let builtin = Self::builtin_degrade_model(active_provider, active_model)?;
        crate::fallback::FallbackCandidate::parse(
            &builtin,
            active_provider,
            &known,
            crate::fallback::FallbackCandidateSource::Dynamic,
        )
    }

    fn resolve_policy_failover_candidates(
        &self,
        active_model: &str,
        active_provider: &str,
        reqs: &crate::fallback::FallbackRequestRequirements,
    ) -> Vec<crate::fallback::FallbackCandidate> {
        let active_spec = self.parse_model_spec_for_loop(active_provider, active_model);
        let active_key = crate::fallback::model_dedup_key(active_provider, &active_spec.model);
        let active_spec_key =
            crate::fallback::model_dedup_key(&active_spec.provider, &active_spec.model);
        let mut raw = self.collect_configured_fallback_candidates(active_provider);
        if let Some(dynamic) =
            self.resolve_dynamic_failover_candidate(active_model, active_provider)
        {
            raw.push(dynamic);
        }
        raw.retain(|cand| cand.dedup_key() != active_spec_key);
        let (accepted, rejected) = crate::fallback::filter_fallback_candidates(
            raw,
            &active_key,
            reqs,
            &self.fallback_policy,
            self.fallback_lookup(),
        );
        for (cand, reason) in rejected {
            tracing::debug!(
                candidate = %cand.raw,
                ?reason,
                "fallback candidate excluded by policy"
            );
        }
        accepted
    }

    fn has_eligible_configured_failover(
        &self,
        active_model: &str,
        active_provider: &str,
        reqs: &crate::fallback::FallbackRequestRequirements,
    ) -> bool {
        let active_spec = self.parse_model_spec_for_loop(active_provider, active_model);
        let active_key = crate::fallback::model_dedup_key(active_provider, &active_spec.model);
        let configured = self.collect_configured_fallback_candidates(active_provider);
        let (accepted, _) = crate::fallback::filter_fallback_candidates(
            configured,
            &active_key,
            reqs,
            &self.fallback_policy,
            self.fallback_lookup(),
        );
        !accepted.is_empty()
    }

    fn route_matches_candidate(
        &self,
        rt: &TurnRuntimeRoute,
        candidate: &crate::fallback::FallbackCandidate,
    ) -> bool {
        let default_provider = self.config.provider.as_deref().unwrap_or("openai");
        let route_provider = rt
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                self.parse_model_spec_for_loop(default_provider, rt.model.as_str())
                    .provider
            });
        crate::fallback::runtime_provider_identity(&route_provider)
            == crate::fallback::runtime_provider_identity(&candidate.provider)
    }

    fn build_routed_same_provider_fallback(
        &self,
        candidate: &crate::fallback::FallbackCandidate,
        rt: &TurnRuntimeRoute,
        wire_model: &str,
    ) -> Result<AttemptRuntime, AgentError> {
        let dispatch_provider = candidate.provider.trim().to_ascii_lowercase();
        let mode = rt.api_mode.as_ref().unwrap_or(&self.config.api_mode);
        self.build_runtime_provider(
            &dispatch_provider,
            &candidate.model,
            rt.base_url.as_deref(),
            rt.api_key_env.as_deref(),
            None,
            Some(mode),
            self.credential_pool_for_route(rt),
        )
        .map(|provider| AttemptRuntime {
            provider_name: dispatch_provider,
            provider,
            wire_model: wire_model.to_string(),
            extra_body: self.extra_body_for_api_mode(mode),
            primary_fallback: false,
        })
    }

    fn build_cross_provider_fallback(
        &self,
        candidate: &crate::fallback::FallbackCandidate,
        wire_model: String,
    ) -> Result<AttemptRuntime, AgentError> {
        let dispatch_provider = candidate.provider.trim().to_ascii_lowercase();
        let cand_base = self.resolve_runtime_base_url(&dispatch_provider, None);
        if !Self::is_builtin_runtime_dispatch_provider(&dispatch_provider) && cand_base.is_none() {
            return Err(AgentError::Config(format!(
                "No base URL resolved for generic fallback provider '{dispatch_provider}'"
            )));
        }
        let cand_mode = self
            .runtime_provider_config(&dispatch_provider)
            .and_then(|cfg| cfg.api_mode.clone())
            .or_else(|| cand_base.as_deref().and_then(detect_api_mode_for_url))
            .unwrap_or_else(|| self.config.api_mode.clone());
        let provider = self.build_runtime_provider(
            &dispatch_provider,
            &candidate.model,
            None,
            None,
            None,
            Some(&cand_mode),
            None,
        )?;
        Ok(AttemptRuntime {
            provider_name: dispatch_provider,
            provider,
            wire_model,
            extra_body: self.extra_body_for_api_mode(&cand_mode),
            primary_fallback: false,
        })
    }

    fn build_fallback_attempt_runtime(
        &self,
        candidate: &crate::fallback::FallbackCandidate,
        route: Option<&TurnRuntimeRoute>,
    ) -> Result<AttemptRuntime, AgentError> {
        let default_provider = self.config.provider.as_deref().unwrap_or("openai");
        let primary_spec =
            self.parse_model_spec_for_loop(default_provider, self.config.model.as_str());
        let primary_identity = crate::fallback::runtime_provider_identity(&primary_spec.provider);
        let cand_identity = crate::fallback::runtime_provider_identity(&candidate.provider);
        let dispatch_provider = candidate.provider.trim().to_ascii_lowercase();
        let wire_model =
            Self::runtime_wire_model_for_provider(&dispatch_provider, &candidate.model);

        if let Some(rt) = route.filter(|rt| {
            rt.guard.as_ref().is_none_or(|guard| guard.use_route)
                && self.route_matches_candidate(rt, candidate)
        }) {
            return self.build_routed_same_provider_fallback(candidate, rt, &wire_model);
        }
        if cand_identity == primary_identity {
            return Ok(AttemptRuntime {
                provider_name: dispatch_provider,
                provider: self.llm_provider.clone(),
                wire_model,
                extra_body: self.extra_body_for_api_mode(&self.config.api_mode),
                primary_fallback: false,
            });
        }
        self.build_cross_provider_fallback(candidate, wire_model)
    }

    async fn execute_attempt_with_oauth_replay(
        &self,
        target: &AttemptRuntime,
        req: &LlmDispatchRequest<'_>,
        oauth_tracker: &mut OAuthReplayTracker,
    ) -> Result<(hermes_core::LlmResponse, tokio::time::Instant), AgentError> {
        let sent_at = tokio::time::Instant::now();
        loop {
            self.interrupt.check_interrupt()?;
            let sent = target.provider.active_credential();
            let result = self
                .metered_completion(target.provider.chat_completion(
                    req.messages,
                    req.tool_schemas,
                    req.max_tokens,
                    self.config.temperature,
                    Some(&target.wire_model),
                    target.extra_body.as_ref(),
                ))
                .await;
            if let Err(ref e) = result {
                let unauthorized_retry = oauth_tracker.entry_for(&target.provider_name);
                if unauthorized_retry.can_attempt() && is_unauthorized_error(&e.to_string()) {
                    let action = self
                        .refresh_oauth_store_after_unauthorized(
                            &target.provider_name,
                            target.provider.as_ref(),
                            sent.as_deref(),
                        )
                        .await;
                    if unauthorized_retry.record(action) {
                        continue;
                    }
                }
            }
            return result.map(|resp| (resp, sent_at));
        }
    }

    async fn dispatch_single_fallback_candidate(
        &self,
        candidate: &crate::fallback::FallbackCandidate,
        route: Option<&TurnRuntimeRoute>,
        req: &LlmDispatchRequest<'_>,
        reason: &str,
        oauth_tracker: &mut OAuthReplayTracker,
    ) -> Result<hermes_core::LlmResponse, CandidateDispatchError> {
        if let Err(err) = self.interrupt.check_interrupt() {
            return Err(CandidateDispatchError::Interrupted(err));
        }
        let target = self
            .build_fallback_attempt_runtime(candidate, route)
            .map_err(CandidateDispatchError::BuildFailed)?;
        let (resp, sent_at) = self
            .execute_attempt_with_oauth_replay(&target, req, oauth_tracker)
            .await
            .map_err(|err| match err {
                err @ AgentError::Interrupted { .. } => CandidateDispatchError::Interrupted(err),
                other => CandidateDispatchError::RequestFailed(other),
            })?;
        self.remember_cache_request(
            &target,
            req.messages,
            req.tool_schemas,
            resp.usage.as_ref(),
            sent_at,
        );
        self.emit_status(
            "lifecycle",
            &format!(
                "{}; failover recovered request via {}",
                reason, candidate.raw
            ),
        );
        Ok(resp)
    }

    async fn try_fallback_candidates(
        &self,
        candidates: Vec<crate::fallback::FallbackCandidate>,
        route: Option<&TurnRuntimeRoute>,
        req: &LlmDispatchRequest<'_>,
        active_model: &str,
        reason: &str,
        oauth_tracker: &mut OAuthReplayTracker,
    ) -> FallbackDispatchOutcome {
        let mut errors = Vec::new();
        let mut any_dispatched = false;
        for candidate in candidates {
            tracing::info!(
                "{} on {}. Trying fallback: {}",
                reason,
                active_model,
                candidate.raw
            );
            match self
                .dispatch_single_fallback_candidate(&candidate, route, req, reason, oauth_tracker)
                .await
            {
                Ok(resp) => return FallbackDispatchOutcome::Recovered(Box::new(resp)),
                Err(CandidateDispatchError::Interrupted(err)) => {
                    return FallbackDispatchOutcome::Interrupted(err);
                }
                Err(CandidateDispatchError::BuildFailed(err)) => {
                    errors.push(format!("{} => {}", candidate.raw, err));
                }
                Err(CandidateDispatchError::RequestFailed(err)) => {
                    any_dispatched = true;
                    errors.push(format!("{} => {}", candidate.raw, err));
                }
            }
        }
        FallbackDispatchOutcome::Exhausted {
            errors,
            any_dispatched,
        }
    }

    async fn retry_without_tools_once(
        &self,
        target: &AttemptRuntime,
        req: &LlmDispatchRequest<'_>,
        oauth_tracker: &mut OAuthReplayTracker,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        tracing::warn!("LLM rejected tool payload; retrying once without tools");
        let no_tools_req = LlmDispatchRequest {
            messages: req.messages,
            tool_schemas: &[],
            max_tokens: req.max_tokens,
        };
        match self
            .execute_attempt_with_oauth_replay(target, &no_tools_req, oauth_tracker)
            .await
        {
            Ok((resp, sent_at)) => {
                self.remember_cache_request(
                    target,
                    no_tools_req.messages,
                    no_tools_req.tool_schemas,
                    resp.usage.as_ref(),
                    sent_at,
                );
                self.emit_status(
                    "lifecycle",
                    "Model/tool-schema mismatch detected; retried once without tools for this turn",
                );
                Ok(resp)
            }
            Err(err @ AgentError::Interrupted { .. }) => Err(err),
            Err(no_tools_err) => Err(AgentError::LlmApi(no_tools_err.to_string())),
        }
    }

    async fn handle_tool_payload_fatal_error(
        &self,
        ctx: ToolPayloadFatalCtx<'_>,
        oauth_tracker: &mut OAuthReplayTracker,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let candidates =
            self.resolve_policy_failover_candidates(ctx.model, ctx.active_provider, ctx.reqs);
        let failover_errors = match self
            .try_fallback_candidates(
                candidates,
                ctx.route,
                ctx.req,
                ctx.model,
                "Model/tool-schema mismatch",
                oauth_tracker,
            )
            .await
        {
            FallbackDispatchOutcome::Recovered(resp) => return Ok(*resp),
            FallbackDispatchOutcome::Interrupted(err) => return Err(err),
            FallbackDispatchOutcome::Exhausted { errors, .. } => errors,
        };
        if self.fallback_policy.allow_tool_stripping {
            return self
                .retry_without_tools_once(ctx.target, ctx.req, oauth_tracker)
                .await;
        }
        if !failover_errors.is_empty() {
            return Err(AgentError::LlmApi(format!(
                "{} | failover attempts failed: {}",
                ctx.err_str,
                failover_errors.join(" ; ")
            )));
        }
        Err(AgentError::LlmApi(ctx.err_str))
    }
}
