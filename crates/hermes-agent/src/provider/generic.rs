// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

/// A generic LLM provider that can be configured for any OpenAI-compatible API.
///
/// This is the primary provider used by the agent loop. It supports
/// OpenAI-compatible APIs via configuration.
#[derive(Debug, Clone)]
pub struct GenericProvider {
    /// Base URL for the API endpoint.
    pub base_url: String,
    /// API key for authentication.
    pub api_key: String,
    /// Default model identifier.
    pub model: String,
    /// Lazily constructed HTTP client.
    client: Arc<Mutex<Option<Client>>>,
    /// Optional total request timeout applied to newly-built clients.
    request_timeout: Option<Duration>,
    transport_policy: HttpTransportPolicy,
    direct_endpoint: bool,
    completion_response_limit: Option<usize>,
    /// Last time we rebuilt the client transport.
    client_refreshed_at: Arc<Mutex<Instant>>,
    /// Cooldown preventing immediate reconnect-retry amplification across outer retries.
    last_reconnect_retry_at: Arc<Mutex<Option<Instant>>>,
    /// Optional custom headers to send with every request.
    pub extra_headers: Vec<(String, String)>,
    /// Optional rate limit tracker.
    pub rate_limiter: Option<Arc<RateLimitTracker>>,
    /// Optional credential pool for key rotation.
    pub credential_pool: Option<Arc<CredentialPool>>,
    /// Optional OpenAI-compatible provider profile used for request shaping.
    pub provider_profile: Option<String>,
    /// Set once the server refused the profile's default `max_tokens` and answered without it.
    default_max_tokens_refused: Arc<AtomicBool>,
}

impl GenericProvider {
    /// Create a new generic provider.
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: api_key.into(),
            model: model.into(),
            client: Arc::new(Mutex::new(None)),
            request_timeout: None,
            transport_policy: HttpTransportPolicy::SameOriginRedirect,
            direct_endpoint: false,
            completion_response_limit: None,
            client_refreshed_at: Arc::new(Mutex::new(Instant::now())),
            last_reconnect_retry_at: Arc::new(Mutex::new(None)),
            extra_headers: Vec::new(),
            rate_limiter: None,
            credential_pool: None,
            provider_profile: None,
            default_max_tokens_refused: Arc::default(),
        }
    }

    /// Add a custom header to be sent with every request.
    pub fn with_header(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((key.into(), value.into()));
        self
    }

    /// Set a custom base URL.
    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    /// Set the default model.
    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Set an optional total request timeout used by this provider and rebuilds.
    pub fn with_optional_request_timeout_seconds(mut self, seconds: Option<f64>) -> Self {
        self.request_timeout = request_timeout_duration(seconds);
        self.client = Arc::new(Mutex::new(None));
        self
    }

    /// Connect directly to this endpoint, including after a transport rebuild.
    pub fn with_direct_endpoint(mut self) -> Result<Self, AgentError> {
        self.direct_endpoint = true;
        self.client = Arc::new(Mutex::new(Some(self.build_client()?)));
        Ok(self)
    }

    /// Apply a transport-level isolation policy (e.g. `LocalOnly` or `NoRedirect`).
    pub fn with_transport_policy(
        mut self,
        policy: HttpTransportPolicy,
    ) -> Result<Self, AgentError> {
        self.transport_policy = policy;
        self.client = Arc::new(Mutex::new(Some(self.build_client()?)));
        Ok(self)
    }

    /// Limit the body read for each non-streaming completion.
    pub fn with_completion_response_limit(mut self, bytes: usize) -> Self {
        self.completion_response_limit = Some(bytes);
        self
    }

    /// Set a total request timeout in seconds.
    pub fn with_request_timeout_seconds(self, seconds: f64) -> Self {
        self.with_optional_request_timeout_seconds(Some(seconds))
    }

    #[cfg(test)]
    pub(crate) fn configured_request_timeout(&self) -> Option<Duration> {
        self.request_timeout
    }

    /// Attach a Rust-native provider profile for request shaping.
    pub fn with_provider_profile(mut self, profile: impl Into<String>) -> Self {
        self.provider_profile =
            provider_profiles::canonical_provider_profile_id(&profile.into()).map(str::to_string);
        self
    }

    /// Attach a rate limit tracker.
    pub fn with_rate_limiter(mut self, tracker: Arc<RateLimitTracker>) -> Self {
        self.rate_limiter = Some(tracker);
        self
    }

    /// Attach a credential pool for API key rotation.
    pub fn with_credential_pool(mut self, pool: Arc<CredentialPool>) -> Self {
        self.credential_pool = Some(pool);
        self
    }

    /// Get the effective API key, using the credential pool if available.
    fn effective_api_key(&self) -> String {
        if let Some(ref pool) = self.credential_pool {
            pool.get_key()
        } else {
            self.api_key.clone()
        }
    }

    /// Check rate limits before making a request. Waits if needed.
    async fn check_rate_limit(&self) {
        if let Some(ref tracker) = self.rate_limiter {
            if let Some(wait_duration) = tracker.should_wait() {
                tracing::info!(
                    "Rate limited, waiting {:?} before next request",
                    wait_duration
                );
                tokio::time::sleep(wait_duration).await;
            }
        }
    }

    /// Update rate limit state from response headers.
    fn update_rate_limit(&self, headers: &reqwest::header::HeaderMap) {
        if let Some(ref tracker) = self.rate_limiter {
            tracker.update_from_headers(headers);
        }
    }

    /// Inject optional runtime hints: reasoning effort and service tier.
    fn apply_runtime_hints(&self, body: &mut Value, extra_body: Option<&Value>) {
        // Reasoning effort passthrough (`low|medium|high`) using extra_body.reasoning_effort.
        if let Some(eb) = extra_body
            .and_then(|v| v.get("reasoning_effort"))
            .and_then(|v| v.as_str())
        {
            body["reasoning_effort"] = serde_json::json!(eb);
        }

        // OpenAI service tier passthrough.
        if let Some(st) = extra_body
            .and_then(|v| v.get("service_tier"))
            .and_then(|v| v.as_str())
        {
            body["service_tier"] = serde_json::json!(st);
        }
    }

    fn apply_opencode_go_reasoning_controls(&self, body: &mut Value, effective_model: &str) {
        if !provider_profiles::is_opencode_go_base_url(&self.base_url) {
            return;
        }

        let model = flat_model_name(effective_model);
        let is_kimi_k2 = model.starts_with("kimi-k2");
        let is_deepseek_thinking = provider_profiles::is_deepseek_thinking_model(&model);

        let reasoning = body.get("reasoning").cloned();
        let mut enabled = true;
        let mut effort = body
            .get("reasoning_effort")
            .and_then(|value| value.as_str())
            .map(|value| value.trim().to_ascii_lowercase());

        if let Some(reasoning_obj) = reasoning.as_ref().and_then(|value| value.as_object()) {
            enabled = reasoning_obj
                .get("enabled")
                .and_then(|value| value.as_bool())
                .unwrap_or(true)
                || (is_kimi_k2 && !provider_profiles::kimi_can_stop_thinking(&model));
            if effort.is_none() {
                effort = reasoning_obj
                    .get("effort")
                    .and_then(|value| value.as_str())
                    .map(|value| value.trim().to_ascii_lowercase());
            }
        }

        if let Some(map) = body.as_object_mut() {
            map.remove("reasoning");
            map.remove("reasoning_effort");
        }

        let mapped = if is_kimi_k2 {
            if reasoning.is_none() && effort.is_none() {
                return;
            }
            opencode_go_kimi_reasoning_effort(effort.as_deref())
        } else if is_deepseek_thinking {
            provider_profiles::deepseek_reasoning_effort(effort.as_deref())
        } else {
            return;
        };
        // The relay answers HTTP 400 to a request with both `thinking` and
        // `reasoning_effort`, so an effort alone implies thinking on.
        match (enabled, mapped) {
            (false, _) => body["thinking"] = serde_json::json!({ "type": "disabled" }),
            (true, Some(mapped)) => body["reasoning_effort"] = serde_json::json!(mapped),
            (true, None) => body["thinking"] = serde_json::json!({ "type": "enabled" }),
        }
    }

    /// Force-close helper for future explicit TCP cleanup hooks.
    pub fn force_close_tcp_sockets(&self) {
        // reqwest handles connection pooling internally; dropping clones and relying
        // on idle timeout is currently sufficient for our runtime.
    }

    fn current_client(&self) -> Client {
        cached_provider_http_client(
            &self.client,
            self.request_timeout,
            self.effective_transport_policy(),
        )
    }

    fn effective_transport_policy(&self) -> HttpTransportPolicy {
        match self.transport_policy {
            HttpTransportPolicy::LocalOnly | HttpTransportPolicy::Loopback => self.transport_policy,
            _ if self.direct_endpoint => HttpTransportPolicy::NoRedirectNoProxy,
            policy => policy,
        }
    }

    fn build_client(&self) -> Result<Client, AgentError> {
        build_provider_http_client_with_policy(
            self.request_timeout,
            self.effective_transport_policy(),
        )
    }

    fn refresh_client(&self, reason: &str) {
        tracing::warn!("rebuilding primary HTTP client: {}", reason);
        if let (Ok(client), Ok(mut cached)) = (self.build_client(), self.client.lock()) {
            *cached = Some(client);
        }
        if let Ok(mut t) = self.client_refreshed_at.lock() {
            *t = Instant::now();
        }
    }

    async fn maybe_refresh_stale_client(&self, probe_url: &str) {
        const STALE_CLIENT_REFRESH_SECS: u64 = 300;
        let stale_after = Duration::from_secs(STALE_CLIENT_REFRESH_SECS);
        let should_refresh = self
            .client_refreshed_at
            .lock()
            .map(|t| t.elapsed() >= stale_after)
            .unwrap_or(false);
        if !should_refresh {
            return;
        }
        let probe_client = self.current_client();
        match probe_client
            .get(probe_url)
            .timeout(Duration::from_secs(3))
            .send()
            .await
        {
            Ok(_) => {
                if let Ok(mut t) = self.client_refreshed_at.lock() {
                    *t = Instant::now();
                }
            }
            Err(e) => {
                if Self::is_connection_recoverable(&e) {
                    self.refresh_client(&format!("stale connection probe failed: {e}"));
                } else if let Ok(mut t) = self.client_refreshed_at.lock() {
                    *t = Instant::now();
                }
            }
        }
    }

    fn is_connection_recoverable(err: &reqwest::Error) -> bool {
        if err.is_redirect() || err.is_timeout() {
            return false;
        }
        if err.is_connect() || err.is_request() {
            return true;
        }
        let msg = err.to_string().to_lowercase();
        msg.contains("connection reset")
            || msg.contains("connection closed")
            || msg.contains("broken pipe")
            || msg.contains("pool")
            || msg.contains("eof")
    }

    fn should_sanitize_tool_calls(extra_body: Option<&Value>) -> bool {
        extra_body
            .and_then(|v| {
                v.get("strict_tool_calls")
                    .or_else(|| v.get("strict_api"))
                    .or_else(|| v.get("provider_strict"))
            })
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    fn is_local_request_control_key(key: &str) -> bool {
        crate::provider::is_local_control_key(key)
            || provider_profiles::local_control_key_for_profile(None, key)
    }

    fn merge_extra_body_fields(body: &mut Value, extra_body: Option<&Value>) {
        let Some(Value::Object(map)) = extra_body else {
            return;
        };
        for (k, v) in map {
            if Self::is_local_request_control_key(k) {
                continue;
            }
            body[k] = v.clone();
        }
    }

    fn profile_for_extra_body<'a>(&'a self, extra_body: Option<&'a Value>) -> Option<&'a str> {
        extra_body
            .and_then(|value| value.get("provider_profile"))
            .and_then(Value::as_str)
            .and_then(provider_profiles::canonical_provider_profile_id)
            .or(self.provider_profile.as_deref())
    }

    fn sanitize_messages_for_api(
        messages: &[Message],
        enabled: bool,
        effective_model: &str,
        profile: Option<&str>,
        extra_body: Option<&Value>,
        model_override: Option<&str>,
    ) -> Vec<Value> {
        let model_supports_vision =
            Self::supports_multimodal_tool_results(profile, effective_model, extra_body);
        let wire_model = model_override.unwrap_or(effective_model);
        let keep_signature = strict_tool_call::consumes_thought_signature(wire_model);
        let mut out = Vec::with_capacity(messages.len());
        let keep_empty_reasoning = provider_profiles::echoes_empty_reasoning(profile, wire_model);
        let needs_reasoning = wire_model
            .rsplit('/')
            .next()
            .is_some_and(provider_profiles::is_deepseek_thinking_model);
        for msg in messages {
            let mut api_msg = serde_json::to_value(msg).unwrap_or_else(|_| serde_json::json!({}));
            let reasoning = msg.reasoning_content.as_deref();
            if needs_reasoning
                && msg.role == MessageRole::Assistant
                && reasoning.is_none_or(|text| text.trim().is_empty())
            {
                // DeepSeek refuses a request with tools when an earlier reply has no reasoning,
                // as replies from another model do. Upstream sends a space: `""` is refused too.
                api_msg["reasoning_content"] = serde_json::json!(" ");
            } else if !keep_empty_reasoning && reasoning == Some("") {
                if let Some(obj) = api_msg.as_object_mut() {
                    obj.remove("reasoning_content");
                }
            }
            Self::decode_multimodal_content(&mut api_msg, model_supports_vision, profile);
            if enabled {
                strict_tool_call::sanitize_tool_calls(&mut api_msg, keep_signature);
            }
            out.push(api_msg);
        }
        out
    }

    fn decode_multimodal_content(
        api_msg: &mut Value,
        model_supports_vision: bool,
        profile: Option<&str>,
    ) {
        if let Some(parts) = api_msg
            .get("content")
            .and_then(|v| v.as_str())
            .and_then(parse_acp_multimodal_parts)
        {
            let is_tool_message = api_msg
                .get("role")
                .and_then(Value::as_str)
                .is_some_and(|role| role.eq_ignore_ascii_case("tool"));
            let supports_tool_multimodal = profile
                .map(provider_profiles::supports_vision_tool_messages)
                .unwrap_or(true);
            api_msg["content"] =
                if model_supports_vision && (!is_tool_message || supports_tool_multimodal) {
                    Value::Array(parts)
                } else {
                    Value::String(flatten_multimodal_parts_text(&parts))
                };
        }
    }

    fn supports_multimodal_tool_results(
        profile: Option<&str>,
        effective_model: &str,
        extra_body: Option<&Value>,
    ) -> bool {
        if let Some(value) = extra_body
            .and_then(|body| body.get("supports_vision"))
            .and_then(Value::as_bool)
        {
            return value;
        }
        profile.is_some_and(provider_profiles::supports_vision) || supports_vision(effective_model)
    }

    fn format_tools_for_openai_api(tools: &[ToolSchema]) -> Value {
        let formatted = Value::Array(
            tools
                .iter()
                .map(|tool| {
                    serde_json::json!({
                        "type": "function",
                        "function": {
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.parameters,
                        }
                    })
                })
                .collect(),
        );
        hermes_core::sanitize_tool_schemas(Some(&formatted)).unwrap_or(formatted)
    }

    fn request_extra_body(
        native_gemini: bool,
        profile: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Option<Value> {
        if native_gemini {
            provider_profiles::clean_extra_body_for_native_gemini(extra_body)
        } else {
            provider_profiles::clean_extra_body_for_profile(profile, extra_body)
        }
    }

    fn chat_request_body(&self, request: ChatRequestParams<'_>) -> Value {
        let ChatRequestParams {
            messages,
            tools,
            max_tokens,
            temperature,
            effective_model,
            extra_body,
            stream,
        } = request;
        let profile = self.profile_for_extra_body(extra_body);
        let native_gemini = provider_profiles::is_native_gemini_base_url(&self.base_url);
        let strict_tool_sanitize = Self::should_sanitize_tool_calls(extra_body);
        let mut request_extra_body = Self::request_extra_body(native_gemini, profile, extra_body);
        if let Some(extra) = request_extra_body.as_mut() {
            Self::restore_model_over_dynamic_alias(extra, effective_model);
        }
        let model_override = request_extra_body
            .as_ref()
            .and_then(|extra| extra.get("model"))
            .and_then(Value::as_str);
        let wire_model = model_override.unwrap_or(effective_model);
        let mut api_messages = Self::sanitize_messages_for_api(
            messages,
            strict_tool_sanitize,
            effective_model,
            profile,
            extra_body,
            model_override,
        );
        think_scrubber::drop_refused_reasoning(&self.base_url, &mut api_messages);
        let mut api_messages = Value::Array(api_messages);
        provider_profiles::normalize_messages_for_profile(profile, &mut api_messages);
        let mut body = serde_json::json!({
            "model": effective_model,
            "messages": api_messages,
        });
        if stream {
            body["stream"] = Value::Bool(true);
        }
        Self::apply_sampling_fields(&mut body, profile, max_tokens, temperature);
        if !tools.is_empty() {
            body["tools"] =
                format_tools_for_openai_api_with_model(tools, wire_model, &self.base_url);
        }
        Self::merge_extra_body_fields(&mut body, request_extra_body.as_ref());
        self.apply_runtime_hints(&mut body, request_extra_body.as_ref());
        if !native_gemini {
            provider_profiles::apply_profile_to_body(
                profile,
                &mut body,
                wire_model,
                &self.base_url,
                extra_body,
            );
        }
        self.apply_opencode_go_reasoning_controls(&mut body, wire_model);
        body
    }

    fn apply_sampling_fields(
        body: &mut Value,
        profile: Option<&str>,
        max_tokens: Option<u32>,
        temperature: Option<f64>,
    ) {
        if let Some(mt) =
            max_tokens.or_else(|| profile.and_then(provider_profiles::default_max_tokens))
        {
            body["max_tokens"] = serde_json::json!(mt);
        }
        if !profile.is_some_and(provider_profiles::omit_temperature) {
            if let Some(temp) = temperature {
                body["temperature"] = serde_json::json!(temp);
            }
        }
    }

    fn restore_model_over_dynamic_alias(body: &mut Value, effective_model: &str) {
        if body
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(is_openai_dynamic_model_alias)
            && !is_openai_dynamic_model_alias(effective_model)
        {
            body["model"] = serde_json::json!(effective_model);
        }
    }

    fn build_request(
        &self,
        client: &Client,
        url: &str,
        api_key: &str,
        body: &Value,
    ) -> reqwest::RequestBuilder {
        let mut req = client
            .post(url)
            .header("Content-Type", "application/json")
            .json(body);
        if api_key.trim() != "local-no-key" {
            req = req.header("Authorization", format!("Bearer {}", api_key));
        }
        if provider_profiles::is_kimi_code_base_url(&self.base_url) {
            req = req.header("User-Agent", provider_profiles::KIMI_CODE_USER_AGENT);
        }
        if self.provider_profile.as_deref() == Some("fireworks") {
            // Upstream's Fireworks profile sends Hermes's attribution headers.
            req = req
                .header("HTTP-Referer", "https://hermes-agent.nousresearch.com")
                .header("X-Title", "Hermes Agent")
                .header(
                    "User-Agent",
                    concat!("HermesAgent/", env!("CARGO_PKG_VERSION")),
                );
        }
        // Upstream's GMI and xAI profiles name Hermes in the User-Agent, each in its own form.
        match self.provider_profile.as_deref() {
            Some("gmi") => {
                req = req.header(
                    "User-Agent",
                    concat!("HermesAgent/", env!("CARGO_PKG_VERSION")),
                );
            }
            Some("xai") => {
                req = req.header(
                    "User-Agent",
                    concat!("Hermes-Agent/", env!("CARGO_PKG_VERSION")),
                );
            }
            // The Together provider plugin's profile sends its own User-Agent.
            Some("together") => {
                req = req.header("User-Agent", provider_profiles::TOGETHER_USER_AGENT);
            }
            // App attribution: the name TrustedRouter shows this app under.
            Some("trustedrouter") => {
                req = req.header("X-Title", "Reformed Agent");
            }
            _ => {}
        }
        for (key, value) in &self.extra_headers {
            req = req.header(key.as_str(), value.as_str());
        }
        req
    }

    fn capture_nous_credits_headers(&self, headers: &reqwest::header::HeaderMap) {
        let _ = hermes_core::credits::capture_nous_credits_from_pairs(headers.iter().filter_map(
            |(key, value)| {
                value
                    .to_str()
                    .ok()
                    .map(|value| (key.as_str().to_string(), value.to_string()))
            },
        ));
    }

    /// Sends a chat request. If a custom or local server finds one that carries the default
    /// `max_tokens` too long, sends it again without: a window no larger than that limit can
    /// never fit it.
    async fn send_chat_request(
        &self,
        url: &str,
        api_key: &str,
        mut body: Value,
        max_tokens: Option<u32>,
        extra_body: Option<&Value>,
    ) -> Result<reqwest::Response, AgentError> {
        let Some(limit) = self.droppable_max_tokens(&body, max_tokens, extra_body) else {
            return self
                .send_with_dead_connection_recovery(url, api_key, &body)
                .await;
        };
        let mut never_fits = true;
        if !self.default_max_tokens_refused.load(Ordering::Relaxed) {
            let resp = self
                .send_with_dead_connection_recovery(url, api_key, &body)
                .await?;
            if !matches!(resp.status().as_u16(), 400 | 422) {
                return Ok(resp);
            }
            let status = resp.status();
            let refusal = read_bounded_error_body(resp, MAX_ERROR_BODY_BYTES).await;
            if !blames_length(&refusal) {
                // A caller that bounds the reply does not want the server's text either.
                let detail = match self.completion_response_limit {
                    Some(_) => String::new(),
                    None => format!(": {}", mask_with(&refusal, api_key)),
                };
                return Err(AgentError::LlmApi(format!("API error {status}{detail}")));
            }
            // A larger window takes the limit again once the conversation is shorter.
            never_fits =
                parse_context_limit_from_error(&refusal).is_none_or(|window| window <= limit);
        }
        if let Some(fields) = body.as_object_mut() {
            fields.remove("max_tokens");
        }
        let resp = self
            .send_with_dead_connection_recovery(url, api_key, &body)
            .await?;
        if never_fits && resp.status().is_success() {
            self.default_max_tokens_refused
                .store(true, Ordering::Relaxed);
        }
        Ok(resp)
    }

    /// The `max_tokens` in `body`, if it is the default for a custom or local server. A hosted
    /// service keeps its own, which was chosen for its models.
    fn droppable_max_tokens(
        &self,
        body: &Value,
        max_tokens: Option<u32>,
        extra_body: Option<&Value>,
    ) -> Option<u64> {
        let profile = self.profile_for_extra_body(extra_body)?;
        let set_by_user = max_tokens.is_some()
            || extra_body.is_some_and(|extra| extra.get("max_tokens").is_some());
        if set_by_user
            || provider_profiles::canonical_provider_profile_id(profile) != Some("custom")
        {
            return None;
        }
        body.get("max_tokens")?.as_u64()
    }

    async fn send_with_dead_connection_recovery(
        &self,
        url: &str,
        api_key: &str,
        body: &Value,
    ) -> Result<reqwest::Response, AgentError> {
        refuse_ollama_cloud_model(self.transport_policy, body)?;
        self.maybe_refresh_stale_client(url).await;
        let client = self.current_client();
        match self.build_request(&client, url, api_key, body).send().await {
            Ok(resp) => {
                if resp.status().is_success() {
                    clear_reconnect_retry_cooldown(&self.last_reconnect_retry_at);
                }
                Ok(resp)
            }
            Err(e) => {
                if !Self::is_connection_recoverable(&e)
                    || !should_attempt_reconnect_retry(&self.last_reconnect_retry_at)
                {
                    return Err(AgentError::LlmApi(format!(
                        "HTTP request failed: {}",
                        format_reqwest_error(&e)
                    )));
                }
                self.refresh_client(&format!("recoverable transport error: {e}"));
                let retry_client = self.current_client();
                self.build_request(&retry_client, url, api_key, body)
                    .send()
                    .await
                    .map_err(|e2| {
                        AgentError::LlmApi(format!(
                            "HTTP request failed after reconnect retry: {}",
                            format_reqwest_error(&e2)
                        ))
                    })
            }
        }
    }
}

pub(crate) fn flat_model_name(model: &str) -> String {
    let normalized = model.trim().to_ascii_lowercase();
    let parts = normalized
        .split(['/', ':'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();

    for part in parts.iter().rev() {
        if part.starts_with("kimi-k2")
            || part.starts_with("deepseek-v")
            || *part == "deepseek-reasoner"
        {
            return (*part).to_string();
        }
    }

    parts
        .last()
        .copied()
        .unwrap_or(normalized.as_str())
        .to_string()
}

fn opencode_go_kimi_reasoning_effort(effort: Option<&str>) -> Option<&'static str> {
    match effort.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" | "max" | "ultra" => Some("high"),
        _ => None,
    }
}

fn is_moonshot_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    flat_model_name(&lower).starts_with("kimi-k2") || lower.contains("moonshotai/")
}

fn format_tools_for_openai_api_with_model(
    tools: &[ToolSchema],
    effective_model: &str,
    base_url: &str,
) -> Value {
    let mut formatted = GenericProvider::format_tools_for_openai_api(tools);
    if is_moonshot_model(effective_model)
        || AnthropicProvider::is_kimi_coding_endpoint(Some(base_url))
    {
        sanitize_moonshot_tools_value(&mut formatted);
    }
    if provider_profiles::is_native_gemini_base_url(base_url) {
        sanitize_gemini_tools_value(&mut formatted);
    }
    formatted
}

fn sanitize_gemini_tools_value(tools: &mut Value) {
    let Some(items) = tools.as_array_mut() else {
        return;
    };
    for tool in items {
        let Some(function) = tool.get_mut("function").and_then(Value::as_object_mut) else {
            continue;
        };
        let params = function.remove("parameters").unwrap_or(Value::Null);
        function.insert(
            "parameters".to_string(),
            crate::gemini_schema::sanitize_gemini_tool_parameters(&params),
        );
    }
}

fn sanitize_moonshot_tools_value(tools: &mut Value) {
    let Some(items) = tools.as_array_mut() else {
        return;
    };
    for tool in items {
        let Some(function) = tool.get_mut("function").and_then(Value::as_object_mut) else {
            continue;
        };
        let params = function
            .remove("parameters")
            .unwrap_or_else(|| serde_json::json!({"type": "object", "properties": {}}));
        function.insert(
            "parameters".to_string(),
            sanitize_moonshot_tool_parameters(&params),
        );
    }
}

fn sanitize_moonshot_tool_parameters(params: &Value) -> Value {
    let mut root = match params.as_object() {
        Some(obj) => Value::Object(obj.clone()),
        None => serde_json::json!({"type": "object", "properties": {}}),
    };
    sanitize_moonshot_schema_node(&mut root, true);
    root
}

fn sanitize_moonshot_schema_node(node: &mut Value, top_level: bool) {
    let Some(obj) = node.as_object_mut() else {
        return;
    };

    let has_ref = obj.contains_key("$ref");

    if let Some(any_of) = obj.get_mut("anyOf").and_then(Value::as_array_mut) {
        for branch in any_of.iter_mut() {
            sanitize_moonshot_schema_node(branch, false);
        }
        any_of.retain(|branch| {
            branch
                .get("type")
                .and_then(Value::as_str)
                .is_none_or(|kind| kind != "null")
        });
    }

    if obj.contains_key("anyOf") {
        let non_null = obj
            .get("anyOf")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if non_null.len() == 1 {
            obj.remove("anyOf");
            if let Some(branch_obj) = non_null
                .into_iter()
                .next()
                .and_then(|v| v.as_object().cloned())
            {
                for (key, value) in branch_obj {
                    obj.insert(key, value);
                }
            }
        } else {
            obj.remove("type");
        }
    }

    obj.remove("nullable");

    if let Some(props) = obj.get_mut("properties").and_then(Value::as_object_mut) {
        for value in props.values_mut() {
            sanitize_moonshot_schema_node(value, false);
        }
    }

    if let Some(items) = obj.get_mut("items") {
        sanitize_moonshot_schema_node(items, false);
    }

    if let Some(any_of) = obj.get_mut("anyOf").and_then(Value::as_array_mut) {
        for branch in any_of {
            sanitize_moonshot_schema_node(branch, false);
        }
    }

    clean_moonshot_enum(obj);

    if top_level {
        obj.insert("type".to_string(), Value::String("object".to_string()));
        if !obj.get("properties").is_some_and(Value::is_object) {
            obj.insert(
                "properties".to_string(),
                Value::Object(serde_json::Map::new()),
            );
        }
        return;
    }

    if !has_ref && !obj.contains_key("type") && !obj.contains_key("anyOf") {
        let inferred = infer_moonshot_schema_type(obj);
        obj.insert("type".to_string(), Value::String(inferred.to_string()));
        clean_moonshot_enum(obj);
    }
}

fn clean_moonshot_enum(obj: &mut serde_json::Map<String, Value>) {
    let scalar = matches!(
        obj.get("type").and_then(Value::as_str),
        Some("string" | "integer" | "number" | "boolean")
    );
    if !scalar {
        return;
    }
    let Some(values) = obj.get_mut("enum").and_then(Value::as_array_mut) else {
        return;
    };
    values.retain(|value| !value.is_null() && !matches!(value.as_str(), Some("")));
    if values.is_empty() {
        obj.remove("enum");
    }
}

fn infer_moonshot_schema_type(obj: &serde_json::Map<String, Value>) -> &'static str {
    if obj.get("properties").is_some_and(Value::is_object) {
        return "object";
    }
    if obj.contains_key("items") {
        return "array";
    }
    if let Some(values) = obj.get("enum").and_then(Value::as_array) {
        if let Some(first) = values
            .iter()
            .find(|value| !value.is_null() && !matches!(value.as_str(), Some("")))
        {
            if first.is_boolean() {
                return "boolean";
            }
            if first.is_i64() || first.is_u64() {
                return "integer";
            }
            if first.is_number() {
                return "number";
            }
        }
    }
    "string"
}

/// Whether a refusal is about how long the request or its reply may be. Servers word it in many
/// ways, but name the tokens or the context.
fn blames_length(refusal: &str) -> bool {
    let refusal = refusal.to_ascii_lowercase();
    ["token", "context"]
        .iter()
        .any(|word| refusal.contains(word))
}

async fn bounded_completion_response(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Value, AgentError> {
    let status = response.status();
    if !status.is_success() {
        return Err(AgentError::LlmApi(format!("API error {status}")));
    }
    let too_large = || AgentError::LlmApi("Completion response exceeded its size limit.".into());
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| AgentError::LlmApi("Could not read the completion response.".into()))?
    {
        if chunk.len() > limit - body.len() {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body)
        .map_err(|_| AgentError::LlmApi("Completion response was not valid JSON.".into()))
}

#[async_trait]
impl LlmProvider for GenericProvider {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.check_rate_limit().await;

        let api_key = self.effective_api_key();
        let effective_model = self.wire_model(model, &api_key);
        let body = self.chat_request_body(ChatRequestParams {
            messages,
            tools,
            max_tokens,
            temperature,
            effective_model: effective_model.as_str(),
            extra_body,
            stream: false,
        });

        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));

        let resp = self
            .send_chat_request(&url, &api_key, body, max_tokens, extra_body)
            .await?;

        self.update_rate_limit(resp.headers());
        mark_if_rate_limited(
            self.credential_pool.as_deref(),
            &api_key,
            resp.status(),
            resp.headers(),
        );
        self.capture_nous_credits_headers(resp.headers());

        let joins = asks_for_rest(messages);
        if let Some(limit) = self.completion_response_limit {
            return bounded_completion_response(resp, limit)
                .await
                .and_then(|json| parse_openai_response(&json, joins))
                .map_err(|error| mask_key_in_error(error, &api_key));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body_text = read_bounded_error_body(resp, MAX_ERROR_BODY_BYTES).await;
            let body_text = mask_with(&body_text, &api_key);
            return Err(AgentError::LlmApi(format!(
                "API error {status}: {body_text}"
            )));
        }

        let resp_json = read_json_reply(resp).await?;

        parse_openai_response(&resp_json, joins).map_err(|error| mask_key_in_error(error, &api_key))
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        model: Option<&str>,
        extra_body: Option<&Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        generic_sse::stream_chat_completion(
            self.clone(),
            generic_sse::StreamRequest {
                messages: messages.to_vec(),
                tools: tools.to_vec(),
                max_tokens,
                temperature,
                model: model.map(str::to_string),
                extra_body: extra_body.cloned(),
            },
        )
    }
}

mod generic_sse;
