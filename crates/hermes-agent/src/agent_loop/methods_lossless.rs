impl AgentLoop {
    fn summary_model<'a>(&'a self, state: &'a RunLoopState) -> &'a str {
        state
            .forced_runtime_route
            .as_ref()
            .map_or(&self.config.model, |route| &route.model)
    }

    // A provider can echo just the wire name. Retain its pricing namespace
    // only for that same model, never for a substituted model or alias.
    fn summary_pricing_model<'a>(&'a self, state: &'a RunLoopState, model: &'a str) -> &'a str {
        let selected = self.summary_model(state);
        match selected.split_once(':') {
            Some((_, name)) if name.trim() == model => selected,
            _ => model,
        }
    }

    /// This extra call is optional. Under a cap, allow for one prompt token
    /// per serialised byte and the full output allowance. Skip unknown prices.
    fn summary_fits_budget(&self, state: &RunLoopState, request: &[Message], model: &str) -> bool {
        let Some(limit) = self.config.max_cost_usd else {
            return true;
        };
        let spent = state.spent_before_run_usd + state.session_cost_usd;
        if state.summary_spend_unconfirmed || !limit.is_finite() || spent >= limit {
            return false;
        }
        self.summary_cost_bound(request, self.summary_pricing_model(state, model))
            .is_some_and(|cost| cost.is_finite() && cost >= 0.0 && spent + cost <= limit)
    }

    fn summary_cost_bound(&self, request: &[Message], model: &str) -> Option<f64> {
        let allowance = UsageStats {
            prompt_tokens: serde_json::to_vec(request).ok()?.len() as u64,
            completion_tokens: crate::context::lossless::summary::MAX_TOKENS.into(),
            ..Default::default()
        };
        estimate_usage_cost_usd(&allowance, model, &self.config)
    }

    /// Reserve before dispatch. A timeout or interrupt after dispatch cannot
    /// prove the request was free. Leave that reservation pending, just like a
    /// cancelled main request. Only a confirmed rejection settles at zero.
    async fn metered_lossless_summary(
        &self,
        target: &AttemptRuntime,
        request: &[Message],
        state: &mut RunLoopState,
    ) -> Result<LlmResponse, AgentError> {
        use crate::context::lossless::summary;

        let spent = state.spent_before_run_usd + state.session_cost_usd;
        self.metered_completion(async {
            self.emit_status("lifecycle", "Writing a summary of the compacted turns.");
            let reply = target.provider.chat_completion(
                request,
                &[],
                Some(summary::MAX_TOKENS),
                self.config.temperature,
                Some(&target.wire_model),
                target.extra_body.as_ref(),
            );
            let mut response = tokio::select! {
                reply = tokio::time::timeout(summary::TIMEOUT, reply) => {
                    reply.map_err(|_| AgentError::LlmApi("Summary request timed out".into()))??
                }
                () = self.interrupt.interrupted() => {
                    return Err(AgentError::Interrupted { message: None });
                }
            };
            let cost = response.usage.as_ref().and_then(|usage| {
                if usage
                    .estimated_cost
                    .is_some_and(|v| !v.is_finite() || v < 0.0)
                {
                    return None;
                }
                let model = self.summary_pricing_model(state, &response.model);
                estimate_usage_cost_usd(usage, model, &self.config)
                    .filter(|v| *v >= 0.0 && (spent + v).is_finite())
            });
            if let Some(usage) = &mut response.usage {
                usage.estimated_cost = cost;
                state.record_usage(usage);
            }
            if cost.is_none() && self.config.max_cost_usd.is_some() {
                return Err(AgentError::LlmApi("Summary spend is unconfirmed".into()));
            }
            Ok(response)
        })
        .await
    }

    /// Account for the provider reply even if its summary envelope is invalid.
    /// Every failure keeps the heuristic summary and consumes the pending work.
    async fn finish_lossless_compaction(&self, state: &mut RunLoopState) {
        use crate::context::lossless::summary;

        let Some(pending) = state.ctx.take_lossless_pending() else {
            return;
        };
        if self.interrupt.is_interrupted() {
            return;
        }
        let (request, nonce) = summary::request(&pending.replaced);
        let target = self.attempt_runtime(
            state.forced_runtime_route.as_ref(),
            self.summary_model(state),
        );
        if target.primary_fallback {
            tracing::debug!("forced summary route unavailable; heuristic summary kept");
            return;
        }
        if !self.summary_fits_budget(state, &request, &target.wire_model) {
            tracing::debug!("summary outside budget; heuristic summary kept");
            return;
        }
        let response = match self
            .metered_lossless_summary(&target, &request, state)
            .await
        {
            Ok(response) => response,
            Err(err) => {
                state.summary_spend_unconfirmed |= !Self::rejected_without_charge(&err);
                tracing::warn!(error = %err, "summary request failed; heuristic summary kept");
                return;
            }
        };
        match response.usage.and_then(|usage| usage.estimated_cost) {
            Some(cost) => state.session_cost_usd += cost,
            None => state.summary_spend_unconfirmed = true,
        }
        let text = response.message.content.unwrap_or_default();
        match summary::accept(&text, &nonce) {
            Some(body) if summary::rewrite(state.ctx.get_messages_mut(), pending.at, &body) => {
                tracing::debug!("summary written by the model");
            }
            _ => tracing::warn!("summary reply rejected; heuristic summary kept"),
        }
    }
}
