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

enum FallbackDispatchOutcome {
    Recovered(Box<hermes_core::LlmResponse>),
    Interrupted(AgentError),
    Exhausted(Vec<String>),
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
        let active_key =
            crate::fallback::model_dedup_key(active_provider, &active_spec.model);
        let mut raw = self.collect_configured_fallback_candidates(active_provider);
        if let Some(dynamic) =
            self.resolve_dynamic_failover_candidate(active_model, active_provider)
        {
            raw.push(dynamic);
        }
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
        let active_key =
            crate::fallback::model_dedup_key(active_provider, &active_spec.model);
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

    fn build_routed_same_provider_fallback(
        &self,
        candidate: &crate::fallback::FallbackCandidate,
        rt: &TurnRuntimeRoute,
        default_provider: &str,
        cand_canon: &str,
        wire_model: &str,
    ) -> Option<Result<AttemptRuntime, AgentError>> {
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
        if crate::provider_profiles::normalize_runtime_provider_name(&route_provider) != cand_canon
        {
            return None;
        }
        let mode = rt.api_mode.as_ref().unwrap_or(&self.config.api_mode);
        let built = self
            .build_runtime_provider(
                &candidate.provider,
                &candidate.model,
                rt.base_url.as_deref(),
                rt.api_key_env.as_deref(),
                None,
                Some(mode),
                self.credential_pool_for_route(rt),
            )
            .map(|provider| AttemptRuntime {
                provider_name: candidate.provider.clone(),
                provider,
                wire_model: wire_model.to_string(),
                extra_body: self.extra_body_for_api_mode(mode),
                primary_fallback: false,
            });
        Some(built)
    }

    fn build_cross_provider_fallback(
        &self,
        candidate: &crate::fallback::FallbackCandidate,
        wire_model: String,
    ) -> Result<AttemptRuntime, AgentError> {
        let cand_base = self.resolve_runtime_base_url(&candidate.provider, None);
        let cand_mode = self
            .runtime_provider_config(&candidate.provider)
            .and_then(|cfg| cfg.api_mode.clone())
            .or_else(|| cand_base.as_deref().and_then(detect_api_mode_for_url))
            .unwrap_or_else(|| self.config.api_mode.clone());
        let provider = self.build_runtime_provider(
            &candidate.provider,
            &candidate.model,
            None,
            None,
            None,
            Some(&cand_mode),
            None,
        )?;
        Ok(AttemptRuntime {
            provider_name: candidate.provider.clone(),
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
        let primary_canon =
            crate::provider_profiles::normalize_runtime_provider_name(&primary_spec.provider);
        let cand_canon =
            crate::provider_profiles::normalize_runtime_provider_name(&candidate.provider);
        let wire_model =
            Self::runtime_wire_model_for_provider(&candidate.provider, &candidate.model);

        if let Some(rt) = route {
            if let Some(result) = self.build_routed_same_provider_fallback(
                candidate,
                rt,
                default_provider,
                &cand_canon,
                &wire_model,
            ) {
                return result;
            }
        }
        if cand_canon == primary_canon {
            return Ok(AttemptRuntime {
                provider_name: candidate.provider.clone(),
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
        unauthorized_retry: &mut OAuthUnauthorizedRetry,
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
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        self.interrupt.check_interrupt()?;
        let target = self.build_fallback_attempt_runtime(candidate, route)?;
        let mut oauth_retry = OAuthUnauthorizedRetry::default();
        let (resp, sent_at) = self
            .execute_attempt_with_oauth_replay(&target, req, &mut oauth_retry)
            .await?;
        self.remember_cache_request(
            &target,
            req.messages,
            req.tool_schemas,
            resp.usage.as_ref(),
            sent_at,
        );
        self.emit_status(
            "lifecycle",
            &format!("{}; failover recovered request via {}", reason, candidate.raw),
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
    ) -> FallbackDispatchOutcome {
        let mut errors = Vec::new();
        for candidate in candidates {
            tracing::info!(
                "{} on {}. Trying fallback: {}",
                reason,
                active_model,
                candidate.raw
            );
            match self
                .dispatch_single_fallback_candidate(&candidate, route, req, reason)
                .await
            {
                Ok(resp) => return FallbackDispatchOutcome::Recovered(Box::new(resp)),
                Err(err @ AgentError::Interrupted { .. }) => {
                    return FallbackDispatchOutcome::Interrupted(err);
                }
                Err(err) => {
                    errors.push(format!("{} => {}", candidate.raw, err));
                }
            }
        }
        FallbackDispatchOutcome::Exhausted(errors)
    }

    async fn retry_without_tools_once(
        &self,
        target: &AttemptRuntime,
        req: &LlmDispatchRequest<'_>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        tracing::warn!("LLM rejected tool payload; retrying once without tools");
        let no_tools_req = LlmDispatchRequest {
            messages: req.messages,
            tool_schemas: &[],
            max_tokens: req.max_tokens,
        };
        let mut oauth_retry = OAuthUnauthorizedRetry::default();
        match self
            .execute_attempt_with_oauth_replay(target, &no_tools_req, &mut oauth_retry)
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
            )
            .await
        {
            FallbackDispatchOutcome::Recovered(resp) => return Ok(*resp),
            FallbackDispatchOutcome::Interrupted(err) => return Err(err),
            FallbackDispatchOutcome::Exhausted(errors) => errors,
        };
        if self.fallback_policy.allow_tool_stripping {
            return self.retry_without_tools_once(ctx.target, ctx.req).await;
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
