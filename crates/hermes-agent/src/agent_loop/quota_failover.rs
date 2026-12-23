/// The status a provider wrote after `API error ` when it refused a request.
fn api_error_status(err: &str) -> Option<&str> {
    let (_, rest) = err.split_once("API error ")?;
    rest.split_once(' ').map(|(status, _)| status)
}

/// Whether the provider refused a request because the account has no credit: a
/// 402, or a 400 or 403 whose text says so. A complaint about the tools can name
/// a billing tool, so it is left to the tool payload recovery.
fn is_out_of_credit(err: &str) -> bool {
    use hermes_intelligence::{auxiliary::is_payment_error, error_classifier::has_http_status};

    let lower = err.to_lowercase();
    if has_http_status(&lower, "402") {
        return true;
    }
    // The payment classifier also takes a bare `402`, which can be part of an id.
    matches!(api_error_status(err), Some("400" | "403"))
        && !is_tool_payload_validation_error(err)
        && (lower.contains("credit balance")
            || is_payment_error(&AgentError::LlmApi(lower.replace("402", ""))))
}

/// Whether the provider turned the request away before running the model, so it
/// costs nothing. After any other failure the spend is unknown, and the budget
/// stays reserved.
fn is_unbilled_refusal(err: &AgentError) -> bool {
    match err {
        AgentError::AuthFailed(_) | AgentError::RateLimited { .. } | AgentError::ContextTooLong => {
            true
        }
        AgentError::LlmApi(msg) => match api_error_status(msg) {
            Some("401" | "402" | "429") => true,
            Some("400" | "403") => is_out_of_credit(msg),
            _ => false,
        },
        _ => false,
    }
}

/// Whether a local-only or zero data retention policy applies. The primary's
/// builder enforces both, reading the same settings; a provider built here would
/// not. A setting that cannot be read counts as a policy.
fn outbound_policy_applies() -> bool {
    use hermes_config::managed_policy::{load_managed_policy, zero_data_retention_required};

    let set = |name: &str, off: &[&str]| {
        std::env::var_os(name).is_some_and(|value| {
            let value = value.to_string_lossy().trim().to_ascii_lowercase();
            !value.is_empty() && !off.contains(&value.as_str())
        })
    };
    set("HERMES_CLOUD_ESCALATION", &["allow"])
        || set("HERMES_REQUIRE_ZDR", &["allow", "false", "0", "off"])
        || match load_managed_policy() {
            Ok(policy) => zero_data_retention_required(policy.as_ref(), false),
            Err(_) => true,
        }
}

impl AgentLoop {
    /// Whether the provider's client knows its own address. Without a `base_url`
    /// any other client would send the key and the conversation to OpenAI.
    fn has_built_in_address(provider: &str) -> bool {
        delegation_origin::is_vertex_provider(provider)
            || matches!(
                Self::runtime_provider_dispatch_target(provider),
                "openai" | "anthropic" | "openrouter" | "nous" | "minimax"
            )
    }

    /// The runtime of a configured fallback on another provider: its own
    /// address, key and API mode, without the primary's credential pool. `None`
    /// when the primary runtime serves the model. That includes the provider
    /// `main` and the built-in last resort, which nobody configured.
    fn fallback_runtime(&self, fallback: &str) -> Result<Option<AttemptRuntime>, AgentError> {
        let retry = &self.config.retry;
        let configured = retry
            .fallback_models
            .iter()
            .chain(&retry.fallback_model)
            .any(|model| model.trim().eq_ignore_ascii_case(fallback));
        let (primary, _) = self.extract_provider_and_model(&self.config.model);
        let primary = primary.to_ascii_lowercase();
        // For a fallback that names no provider.
        let unnamed = self.config.provider.as_deref().or(Some(primary.as_str()));
        let (provider, model) = Self::provider_and_model(unnamed, fallback);
        let provider = provider.to_ascii_lowercase();
        let base_url = self.resolve_runtime_base_url(&provider, None);
        // Regional variants share a provider name but not an address.
        let on_primary = crate::provider_profiles::normalize_runtime_provider_name(&provider)
            == crate::provider_profiles::normalize_runtime_provider_name(&primary)
            && base_url == self.resolve_runtime_base_url(&primary, None);
        if !configured || on_primary || provider == "main" {
            return Ok(None);
        }
        if outbound_policy_applies() {
            return Err(AgentError::Config(format!(
                "A local-only or zero data retention policy keeps this run on '{primary}', \
                 so '{provider}' was not used. This applies to local servers too"
            )));
        }
        if base_url.is_none() && !Self::has_built_in_address(&provider) {
            return Err(AgentError::Config(format!(
                "No base_url configured for fallback provider '{provider}'"
            )));
        }
        let mode = self
            .runtime_provider_config(&provider)
            .and_then(|cfg| cfg.api_mode.clone())
            .unwrap_or_default();
        let runtime =
            self.build_runtime_provider(&provider, model, None, None, None, Some(&mode), None)?;
        let model = crate::model_normalize::normalize_model_for_provider(model, &provider);
        Ok(Some(AttemptRuntime {
            wire_model: Self::runtime_wire_model_for_provider(&provider, &model),
            provider_name: provider,
            provider: runtime,
            // The configured `extra_body` was written for the primary.
            extra_body: Some(json!({"strict_api": true})),
            primary_fallback: false,
        }))
    }

    /// Send the request to one entry of the failover chain.
    async fn call_fallback(
        &self,
        fallback: &str,
        api_messages: &[Message],
        tool_schemas: &[ToolSchema],
        max_tokens: Option<u32>,
    ) -> Result<LlmResponse, AgentError> {
        let own_runtime = self.fallback_runtime(fallback)?;
        let on_own_runtime = own_runtime.is_some();
        let target = own_runtime.unwrap_or_else(|| self.attempt_runtime(None, fallback));
        self.metered_completion(async {
            let mut response = target
                .provider
                .chat_completion(
                    api_messages,
                    tool_schemas,
                    max_tokens,
                    self.config.temperature,
                    Some(&target.wire_model),
                    target.extra_body.as_ref(),
                )
                .await?;
            if on_own_runtime {
                // Named with its provider, the reply is charged at that
                // provider's price rather than looked up under the primary's.
                response.model = fallback.to_string();
            }
            Ok::<_, AgentError>(response)
        })
        .await
    }
}
