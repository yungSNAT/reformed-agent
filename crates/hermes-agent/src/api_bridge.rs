// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! OpenAI Responses API (Codex) protocol implementation.
//!
//! The Responses API (`POST /v1/responses`) is used by OpenAI Codex and similar
//! models. It differs from chat completions in request/response format.

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::StreamExt;
use reqwest::{
    header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE},
    Client,
};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_core::{
    secret_values::mask_with, AgentError, FunctionCall, FunctionCallDelta, LlmProvider,
    LlmResponse, Message, MessageRole, StreamChunk, StreamDelta, ToolCall, ToolCallDelta,
    ToolSchema, UsageStats,
};

use crate::credential_pool::{mark_if_rate_limited, CredentialPool, ReplacedKey};
use crate::provider::{
    build_provider_http_client_with_policy, cached_provider_http_client, codex_cloudflare_headers,
    format_reqwest_error, is_openai_dynamic_model_alias, HttpTransportPolicy,
    OPENAI_CODEX_BASE_URL, OPENAI_CODEX_DYNAMIC_WIRE_MODEL,
};
use crate::rate_limit::RateLimitTracker;
use crate::sse_buffer::SseEvents;

const CODEX_RESPONSES_BETA_HEADER: &str = "responses=2026-02-06";

/// Stands in for the arguments of a call that was cut off before any came. They end early, so the
/// call is refused and not run without them.
const CUT_ARGUMENTS: &str = "{";

fn request_timeout_duration(seconds: Option<f64>) -> Option<Duration> {
    seconds.and_then(|value| {
        if value.is_finite() && value > 0.0 {
            Duration::try_from_secs_f64(value).ok()
        } else {
            None
        }
    })
}

/// OpenAI Responses API provider for Codex models.
#[derive(Debug, Clone)]
pub struct CodexProvider {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub headers: Vec<(String, String)>,
    chatgpt_codex_backend: bool,
    client: Arc<Mutex<Option<Client>>>,
    request_timeout: Option<Duration>,
    transport_policy: HttpTransportPolicy,
    pub rate_limiter: Option<Arc<RateLimitTracker>>,
    pub credential_pool: Option<Arc<CredentialPool>>,
    /// The credential that replaced `api_key` after a refresh, shared by clones.
    replaced_api_key: ReplacedKey,
    /// Whether `api_key` was loaded from the OAuth token store.
    credential_from_oauth_store: bool,
}

impl CodexProvider {
    pub fn new(api_key: impl Into<String>) -> Self {
        Self {
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: api_key.into(),
            model: "codex-mini-latest".to_string(),
            headers: Vec::new(),
            chatgpt_codex_backend: false,
            client: Arc::new(Mutex::new(None)),
            request_timeout: None,
            transport_policy: HttpTransportPolicy::SameOriginRedirect,
            rate_limiter: None,
            credential_pool: None,
            replaced_api_key: ReplacedKey::default(),
            credential_from_oauth_store: false,
        }
    }

    /// Record whether this provider's credential came from the OAuth store.
    pub fn with_oauth_store_credential(mut self, from_oauth_store: bool) -> Self {
        self.credential_from_oauth_store = from_oauth_store;
        self
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into();
        self
    }

    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.headers = headers;
        self
    }

    pub fn with_optional_request_timeout_seconds(mut self, seconds: Option<f64>) -> Self {
        self.request_timeout = request_timeout_duration(seconds);
        self.client = Arc::new(Mutex::new(None));
        self
    }

    /// Apply a transport-level isolation policy (e.g. `LocalOnly`, `NoRedirect`,
    /// or explicit `Default` opt-out).
    pub fn with_transport_policy(
        mut self,
        policy: HttpTransportPolicy,
    ) -> Result<Self, AgentError> {
        self.transport_policy = policy;
        let client = build_provider_http_client_with_policy(self.request_timeout, policy)?;
        self.client = Arc::new(Mutex::new(Some(client)));
        Ok(self)
    }

    pub fn with_request_timeout_seconds(self, seconds: f64) -> Self {
        self.with_optional_request_timeout_seconds(Some(seconds))
    }

    #[cfg(test)]
    pub(crate) fn configured_request_timeout(&self) -> Option<Duration> {
        self.request_timeout
    }

    pub fn with_rate_limiter(mut self, tracker: Arc<RateLimitTracker>) -> Self {
        self.rate_limiter = Some(tracker);
        self
    }

    pub fn with_credential_pool(mut self, pool: Arc<CredentialPool>) -> Self {
        self.credential_pool = Some(pool);
        self
    }

    fn effective_api_key(&self) -> String {
        self.replaced_api_key
            .effective(self.credential_pool.as_deref(), &self.api_key)
    }

    fn uses_chatgpt_codex_backend(&self) -> bool {
        self.chatgpt_codex_backend || crate::provider::is_chatgpt_codex_base_url(&self.base_url)
    }

    fn effective_wire_model(&self, requested_model: &str) -> String {
        let requested_model = requested_model.trim();
        if self.uses_chatgpt_codex_backend() && is_openai_dynamic_model_alias(requested_model) {
            OPENAI_CODEX_DYNAMIC_WIRE_MODEL.to_string()
        } else {
            requested_model.to_string()
        }
    }

    fn request_headers(&self, api_key: &str) -> Vec<(String, String)> {
        let mut headers = self.headers.clone();
        if self.uses_chatgpt_codex_backend() {
            for header in codex_cloudflare_headers(Some(api_key)) {
                if !headers
                    .iter()
                    .any(|(name, _)| name.eq_ignore_ascii_case(&header.0))
                {
                    headers.push(header);
                }
            }
            if !headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("OpenAI-Beta"))
            {
                headers.push((
                    "OpenAI-Beta".to_string(),
                    CODEX_RESPONSES_BETA_HEADER.to_string(),
                ));
            }
        }
        headers
    }

    fn current_client(&self) -> Client {
        cached_provider_http_client(&self.client, self.request_timeout, self.transport_policy)
    }

    fn request_builder(&self, url: &str, api_key: &str, body: &Value) -> reqwest::RequestBuilder {
        let accept = if body.get("stream").and_then(Value::as_bool).unwrap_or(false) {
            "text/event-stream"
        } else {
            "application/json"
        };
        let mut request = self
            .current_client()
            .post(url)
            .header(AUTHORIZATION, format!("Bearer {}", api_key))
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, accept);
        for (name, value) in self.request_headers(api_key) {
            request = request.header(name, value);
        }
        request.json(body)
    }

    pub fn openai_pro(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        let api_key = api_key.into();
        let mut provider = Self::new(api_key.as_str())
            .with_model(model)
            .with_base_url(OPENAI_CODEX_BASE_URL)
            .with_headers(codex_cloudflare_headers(Some(api_key.as_str())));
        provider.chatgpt_codex_backend = true;
        provider
    }

    async fn check_rate_limit(&self) {
        if let Some(ref tracker) = self.rate_limiter {
            if let Some(wait_duration) = tracker.should_wait() {
                tracing::info!("Rate limited, waiting {:?}", wait_duration);
                tokio::time::sleep(wait_duration).await;
            }
        }
    }

    fn update_rate_limit(&self, headers: &reqwest::header::HeaderMap) {
        if let Some(ref tracker) = self.rate_limiter {
            tracker.update_from_headers(headers);
        }
    }

    /// Convert internal non-system messages to the Responses API input format.
    ///
    /// The Responses API uses a flat `input` array with items of different types:
    /// - `{ "role": "user", "content": "..." }`
    /// - `{ "role": "assistant", "content": "..." }`
    /// - `{ "type": "function_call", "name": "...", "arguments": "...", "call_id": "..." }`
    /// - `{ "type": "function_call_output", "call_id": "...", "output": "..." }`
    fn convert_input(messages: &[Message]) -> Vec<Value> {
        let mut input = Vec::new();
        for msg in messages {
            match msg.role {
                MessageRole::System => {}
                MessageRole::User => {
                    input.push(serde_json::json!({
                        "role": "user",
                        "content": [{
                            "type": "input_text",
                            "text": msg.content.as_deref().unwrap_or("")
                        }]
                    }));
                }
                MessageRole::Assistant => {
                    if let Some(ref text) = msg.content {
                        if !text.is_empty() {
                            input.push(serde_json::json!({
                                "role": "assistant",
                                "content": [{
                                    "type": "output_text",
                                    "text": text
                                }]
                            }));
                        }
                    }
                    if let Some(ref tool_calls) = msg.tool_calls {
                        for tc in tool_calls {
                            input.push(serde_json::json!({
                                "type": "function_call",
                                "name": tc.function.name,
                                "arguments": tc.function.arguments,
                                "call_id": tc.id
                            }));
                        }
                    }
                }
                MessageRole::Tool => {
                    input.push(serde_json::json!({
                        "type": "function_call_output",
                        "call_id": msg.tool_call_id.as_deref().unwrap_or(""),
                        "output": msg.content.as_deref().unwrap_or("")
                    }));
                }
            }
        }
        input
    }

    fn convert_instructions(messages: &[Message]) -> Option<String> {
        let instructions = messages
            .iter()
            .filter(|msg| msg.role == MessageRole::System)
            .filter_map(|msg| msg.content.as_deref())
            .map(str::trim)
            .filter(|content| !content.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if instructions.is_empty() {
            None
        } else {
            Some(instructions)
        }
    }

    fn default_instructions() -> &'static str {
        "You are Reformed Agent. Follow the user's instructions exactly."
    }

    fn should_forward_extra_body_key(key: &str) -> bool {
        !crate::provider::is_local_control_key(key)
    }

    /// Convert tool schemas to Responses API function format.
    fn convert_tools(tools: &[ToolSchema]) -> Vec<Value> {
        tools
            .iter()
            .map(|t| {
                serde_json::json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters
                })
            })
            .collect()
    }

    // The arguments are the provider chat methods' request fields plus the
    // stream flag; grouping them would only repackage the trait's arguments.
    #[allow(clippy::too_many_arguments)]
    fn build_body(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        temperature: Option<f64>,
        effective_model: &str,
        extra_body: Option<&Value>,
        stream: bool,
    ) -> Value {
        let mut body = serde_json::json!({
            "model": effective_model,
            "instructions": Self::convert_instructions(messages)
                .unwrap_or_else(|| Self::default_instructions().to_string()),
            "input": Self::convert_input(messages),
        });

        if stream {
            body["stream"] = serde_json::json!(true);
        }
        if let Some(mt) = max_tokens {
            body["max_output_tokens"] = serde_json::json!(mt);
        }
        if let Some(temp) = temperature {
            body["temperature"] = serde_json::json!(temp);
        }
        if !tools.is_empty() {
            body["tools"] = serde_json::json!(Self::convert_tools(tools));
        }
        if let Some(Value::Object(map)) = extra_body {
            for (k, v) in map {
                if !Self::should_forward_extra_body_key(k) {
                    continue;
                }
                body[k] = v.clone();
            }
        }
        if self.uses_chatgpt_codex_backend() {
            body["stream"] = serde_json::json!(true);
            body["store"] = serde_json::json!(false);
        }
        if let Some(model) = body.get("model").and_then(Value::as_str) {
            body["model"] = serde_json::json!(self.effective_wire_model(model));
        }
        body
    }

    /// Parse a Responses API response.
    fn parse_response(json: &Value) -> Result<LlmResponse, AgentError> {
        let mut content_text = String::new();
        let mut tool_calls: Vec<ToolCall> = Vec::new();

        if let Some(output) = json.get("output").and_then(|o| o.as_array()) {
            for item in output {
                let item_type = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
                match item_type {
                    "message" => {
                        if let Some(content) = item.get("content").and_then(|c| c.as_array()) {
                            for block in content {
                                if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                                    content_text.push_str(text);
                                }
                            }
                        }
                    }
                    "function_call" => {
                        let id = item
                            .get("call_id")
                            .and_then(|i| i.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = item
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or("")
                            .to_string();
                        let arguments = item
                            .get("arguments")
                            .and_then(|a| a.as_str())
                            .unwrap_or("{}")
                            .to_string();
                        let extra_content =
                            item.get("extra_content").filter(|v| !v.is_null()).cloned();
                        tool_calls.push(ToolCall {
                            id,
                            function: FunctionCall { name, arguments },
                            extra_content,
                        });
                    }
                    _ => {}
                }
            }
        }

        let usage = json.get("usage").map(responses_usage);

        let model = json
            .get("model")
            .and_then(|m| m.as_str())
            .unwrap_or("unknown")
            .to_string();

        let stop_reason = cut_reason("", json)
            .or_else(|| match json["status"].as_str() {
                Some("completed") => Some("stop"),
                other => other,
            })
            .map(str::to_string);

        let message = Message {
            role: MessageRole::Assistant,
            content: if content_text.is_empty() {
                None
            } else {
                Some(content_text)
            },
            tool_calls: if tool_calls.is_empty() {
                None
            } else {
                Some(tool_calls)
            },
            tool_call_id: None,
            name: None,
            reasoning_content: None,
            anthropic_content_blocks: None,
            cache_control: None,
        };

        Ok(LlmResponse {
            message,
            usage,
            model,
            finish_reason: stop_reason,
        })
    }

    fn parse_sse_event_block(event_block: &str) -> Option<(String, Value)> {
        let mut event_type = String::new();
        let mut event_data = String::new();

        for line in event_block.lines() {
            let line = line.trim();
            if let Some(et) = line.strip_prefix("event: ") {
                event_type = et.trim().to_string();
            } else if let Some(d) = line.strip_prefix("data: ") {
                event_data.push_str(d.trim());
            }
        }

        if event_data.is_empty() {
            return None;
        }

        let json: Value = serde_json::from_str(&event_data).ok()?;
        Some((event_type, json))
    }

    async fn collect_streaming_response(
        &self,
        resp: reqwest::Response,
        api_key: &str,
        effective_model: &str,
    ) -> Result<LlmResponse, AgentError> {
        let mut events = SseEvents::open(resp, api_key).await?;
        let mut content_text = String::new();
        let mut items: Vec<Value> = Vec::new();
        // Every call that started. Those the reply gives whole are dropped at its end.
        let mut cut_calls: Vec<Value> = Vec::new();
        let mut completed_response: Option<serde_json::Map<String, Value>> = None;

        while let Some(event_block) = events.next().await {
            let event_block = event_block?;
            let Some((event_type, json)) = Self::parse_sse_event_block(&event_block) else {
                continue;
            };

            match event_type.as_str() {
                "response.output_text.delta" => {
                    if let Some(delta) = json.get("delta").and_then(|d| d.as_str()) {
                        content_text.push_str(delta);
                    }
                }
                "response.output_item.added" if json["item"]["type"] == "function_call" => {
                    let mut item = json["item"].clone();
                    item["arguments"] = CUT_ARGUMENTS.into();
                    cut_calls.push(item);
                }
                "response.output_item.done" => items.push(json["item"].clone()),
                "response.completed" | "response.incomplete" => {
                    completed_response = json["response"].as_object().cloned();
                    if cut_reason(&event_type, &json["response"]).is_none() {
                        cut_calls.clear();
                    } else if let Some(response) = &mut completed_response {
                        response.insert("status".to_string(), "incomplete".into());
                    }
                }
                "response.failed" => {
                    return Err(AgentError::LlmApi(format!(
                        "response failed: {}",
                        mask_with(&json.to_string(), api_key)
                    )));
                }
                _ => {}
            }
        }

        // The last event may leave out what the other events already gave.
        if let Some(response) = &mut completed_response {
            let output = response.get("output").and_then(Value::as_array);
            let mut output = output
                .filter(|output| !output.is_empty())
                .cloned()
                .unwrap_or(items);
            // A call that was cut off may be there too, and is as good as missing if it is blank.
            let same =
                |a: &Value, b: &Value| ["type", "call_id"].iter().all(|key| a[key] == b[key]);
            output.retain(|item| {
                item["arguments"].as_str().is_some_and(|a| !a.is_empty())
                    || !cut_calls.iter().any(|call| same(call, item))
            });
            cut_calls.retain(|call| !output.iter().any(|item| same(call, item)));
            output.append(&mut cut_calls);
            response.insert("output".to_string(), Value::Array(output));
        }
        let parsed = completed_response
            .and_then(|response| Self::parse_response(&Value::Object(response)).ok());
        if let Some(parsed) = parsed.as_ref().filter(|parsed| {
            parsed.message.content.is_some() || parsed.message.tool_calls.is_some()
        }) {
            return Ok(parsed.clone());
        }
        let (usage, finish_reason) =
            parsed.map_or((None, None), |reply| (reply.usage, reply.finish_reason));

        Ok(LlmResponse {
            message: Message {
                role: MessageRole::Assistant,
                content: if content_text.is_empty() {
                    None
                } else {
                    Some(content_text)
                },
                tool_calls: None,
                tool_call_id: None,
                name: None,
                reasoning_content: None,
                anthropic_content_blocks: None,
                cache_control: None,
            },
            usage,
            model: effective_model.to_string(),
            finish_reason: finish_reason.or_else(|| Some("stop".to_string())),
        })
    }
}

#[async_trait]
impl LlmProvider for CodexProvider {
    fn active_credential(&self) -> Option<String> {
        self.replaced_api_key
            .active(self.credential_pool.as_deref(), &self.api_key)
    }

    fn credential_from_oauth_store(&self) -> bool {
        self.credential_from_oauth_store && self.credential_pool.is_none()
    }

    fn replace_credential(&self, credential: &str) -> bool {
        self.replaced_api_key
            .replace(self.credential_pool.as_deref(), credential)
    }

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
        let effective_model = self.effective_wire_model(model.unwrap_or(&self.model));
        let api_key = self.effective_api_key();

        let body = self.build_body(
            messages,
            tools,
            max_tokens,
            temperature,
            effective_model.as_str(),
            extra_body,
            false,
        );

        let url = format!("{}/responses", self.base_url.trim_end_matches('/'));

        let resp = self
            .request_builder(&url, &api_key, &body)
            .send()
            .await
            .map_err(|e| {
                AgentError::LlmApi(format!("HTTP request failed: {}", format_reqwest_error(&e)))
            })?;

        self.update_rate_limit(resp.headers());
        mark_if_rate_limited(
            self.credential_pool.as_deref(),
            &api_key,
            resp.status(),
            resp.headers(),
        );

        if !resp.status().is_success() {
            let status = resp.status();
            let body_text = crate::sse_buffer::read_bounded_error_body(
                resp,
                crate::sse_buffer::MAX_ERROR_BODY_BYTES,
            )
            .await;
            let body_text = mask_with(&body_text, &api_key);
            return Err(AgentError::LlmApi(format!(
                "API error {status}: {body_text}"
            )));
        }

        if self.uses_chatgpt_codex_backend() {
            return self
                .collect_streaming_response(resp, &api_key, effective_model.as_str())
                .await;
        }

        let resp_json = crate::sse_buffer::read_json_reply(resp).await?;

        Self::parse_response(&resp_json)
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
        let provider = self.clone();
        let messages = messages.to_vec();
        let tools = tools.to_vec();
        let model = model.map(|s| s.to_string());
        let extra_body = extra_body.cloned();

        async_stream::stream! {
            provider.check_rate_limit().await;
            let effective_model = provider.effective_wire_model(model.as_deref().unwrap_or(&provider.model));
            let api_key = provider.effective_api_key();

            let body = provider.build_body(
                &messages,
                &tools,
                max_tokens,
                temperature,
                effective_model.as_str(),
                extra_body.as_ref(),
                true,
            );

            let url = format!("{}/responses", provider.base_url.trim_end_matches('/'));

            let resp = match provider
                .request_builder(&url, &api_key, &body)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    yield Err(AgentError::LlmApi(format!(
                        "HTTP request failed: {}",
                        format_reqwest_error(&e)
                    )));
                    return;
                }
            };

            provider.update_rate_limit(resp.headers());
            mark_if_rate_limited(provider.credential_pool.as_deref(), &api_key, resp.status(), resp.headers());

            let mut events = match SseEvents::open(resp, &api_key).await {
                Ok(events) => events,
                Err(e) => {
                    yield Err(e);
                    return;
                }
            };

            // Where each unfinished call is in the output, and whether its arguments came in pieces.
            let mut calls: Vec<(Option<Value>, bool)> = Vec::new();
            let mut cut_calls: Vec<Value> = Vec::new();
            let mut last_chunk = None;
            while let Some(event_block) = events.next().await {
                let event_block = match event_block {
                    Ok(block) => block,
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                };
                let Some((event_type, json)) = CodexProvider::parse_sse_event_block(&event_block) else {
                    continue;
                };

                match event_type.as_str() {
                    "response.output_text.delta" => {
                        if let Some(delta) = json.get("delta").and_then(|d| d.as_str()) {
                            yield Ok(StreamChunk {
                                delta: Some(StreamDelta {
                                    content: Some(delta.to_string()),
                                    tool_calls: None,
                                    extra: None,
                                }),
                                finish_reason: None,
                                usage: None,
                            });
                        }
                    }
                    "response.output_item.added" if json["item"]["type"] == "function_call" => {
                        cut_calls.push(json);
                    }
                    // A call's name and id are taken from its finished item.
                    "response.function_call_arguments.delta" | "response.output_item.done"
                        if json.get("delta").is_some() || json["item"]["type"] == "function_call" =>
                    {
                        let text = |path: &str| json.pointer(path).and_then(Value::as_str).map(str::to_string);
                        let index = call_index(&mut calls, &json["output_index"]);
                        let piece = text("/delta");
                        let arguments = if piece.is_some() {
                            calls[index].1 |= piece.as_deref() != Some("");
                            piece
                        } else {
                            calls[index].0 = None;
                            cut_calls.retain(|call| call["item"]["call_id"] != json["item"]["call_id"]);
                            text("/item/arguments").filter(|_| !calls[index].1)
                        };
                        yield Ok(StreamChunk {
                            delta: Some(StreamDelta {
                                content: None,
                                tool_calls: Some(vec![ToolCallDelta {
                                    index: index as u32,
                                    id: text("/item/call_id"),
                                    function: Some(FunctionCallDelta {
                                        name: text("/item/name"),
                                        arguments,
                                    }),
                                    extra_content: None,
                                }]),
                                extra: None,
                            }),
                            finish_reason: None,
                            usage: None,
                        });
                    }
                    "response.completed" | "response.incomplete" => {
                        let reason = cut_reason(&event_type, &json["response"]);
                        if reason.is_none() {
                            cut_calls.clear();
                        }
                        let usage = json.get("response").and_then(|r| r.get("usage")).map(responses_usage);
                        last_chunk = Some(StreamChunk {
                            delta: None,
                            finish_reason: Some(reason.unwrap_or("stop").to_string()),
                            usage,
                        });
                        break;
                    }
                    "response.failed" => {
                        yield Err(AgentError::LlmApi(format!(
                            "response failed: {}",
                            mask_with(&json.to_string(), &api_key)
                        )));
                        return;
                    }
                    _ => {}
                }
            }

            // A call that was cut off is passed on too, so that it is seen and refused.
            let cut_calls: Vec<_> = cut_calls
                .iter()
                .map(|call| {
                    let index = call_index(&mut calls, &call["output_index"]);
                    let text = |key: &str| call["item"][key].as_str().map(str::to_string);
                    ToolCallDelta {
                        index: index as u32,
                        id: text("call_id"),
                        function: Some(FunctionCallDelta {
                            name: text("name"),
                            arguments: (!calls[index].1).then(|| CUT_ARGUMENTS.to_string()),
                        }),
                        extra_content: None,
                    }
                })
                .collect();
            if !cut_calls.is_empty() {
                yield Ok(StreamChunk {
                    delta: Some(StreamDelta {
                        content: None,
                        tool_calls: Some(cut_calls),
                        extra: None,
                    }),
                    finish_reason: None,
                    usage: None,
                });
            }
            if let Some(chunk) = last_chunk {
                yield Ok(chunk);
            }
        }
        .boxed()
    }
}

/// Why a reply was cut off, if it was. Its last event may say so even when named `completed`.
fn cut_reason(event_type: &str, response: &Value) -> Option<&'static str> {
    let reason = response.pointer("/incomplete_details/reason");
    match reason.and_then(Value::as_str).unwrap_or_default() {
        "" if event_type != "response.incomplete" && response["status"] != "incomplete" => None,
        // Asking for the rest would not lift it.
        "content_filter" => Some("content_filter"),
        _ => Some("length"),
    }
}

/// The index of the unfinished call at `place` in the output, which is added if it is new.
fn call_index(calls: &mut Vec<(Option<Value>, bool)>, place: &Value) -> usize {
    let index = calls.iter().position(|(at, _)| at.as_ref() == Some(place));
    index.unwrap_or_else(|| {
        calls.push((Some(place.clone()), false));
        calls.len() - 1
    })
}

/// Usage from a Responses API `usage` object. Its `input_tokens` includes the
/// `input_tokens_details` counts read from and written to the prompt cache.
fn responses_usage(u: &Value) -> UsageStats {
    let count = |pointer: &str| u.pointer(pointer).and_then(Value::as_u64).unwrap_or(0);
    let input = count("/input_tokens");
    let output = count("/output_tokens");
    let total_tokens = input.saturating_add(output);
    let cache_read_tokens = count("/input_tokens_details/cached_tokens").min(input);
    let cache_write_tokens =
        count("/input_tokens_details/cache_write_tokens").min(input - cache_read_tokens);
    UsageStats {
        prompt_tokens: input,
        completion_tokens: output,
        total_tokens,
        estimated_cost: None,
        cache_read_tokens,
        cache_write_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_streamed_reply_says_why_it_stopped_early() {
        use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

        for (event, response, expected) in [
            ("completed", serde_json::json!({}), "stop"),
            (
                "incomplete",
                serde_json::json!({"incomplete_details": {"reason": "max_output_tokens"}}),
                "length",
            ),
            ("incomplete", serde_json::json!({}), "length"),
            (
                "incomplete",
                serde_json::json!({"incomplete_details": {"reason": "max_tokens"}}),
                "length",
            ),
            (
                "completed",
                serde_json::json!({"status": "incomplete"}),
                "length",
            ),
            (
                "incomplete",
                serde_json::json!({"incomplete_details": {"reason": "content_filter"}}),
                "content_filter",
            ),
        ] {
            let data = serde_json::json!({ "response": response });
            let start = "event: response.output_item.added\n\
                data: {\"item\":{\"type\":\"function_call\",\"name\":\"read_file\"}}\n\n";
            let body = format!("{start}event: response.{event}\ndata: {data}\n\n");
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
                .mount(&server)
                .await;
            let provider = CodexProvider::new("fixture-key").with_base_url(server.uri());
            let chunks: Vec<_> = provider
                .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
                .collect()
                .await;
            let last = chunks.last().unwrap().as_ref().unwrap();
            assert_eq!(last.finish_reason.as_deref(), Some(expected));
            // Only a reply that was cut off has a cut call.
            assert_eq!(chunks.len(), if expected == "stop" { 1 } else { 2 });
        }
    }

    #[tokio::test]
    async fn streamed_tool_calls_keep_their_names_and_stay_apart() {
        use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

        // As OpenAI sends them: a piece names only its place in the output, and item 0 is reasoning.
        let piece = |n: u32, text: &str| {
            let data = serde_json::json!({"output_index": n, "delta": text});
            format!("event: response.function_call_arguments.delta\ndata: {data}\n\n")
        };
        let done = |n: u32, name: &str| {
            let data = serde_json::json!({"output_index": n, "item": {"type": "function_call",
                "call_id": format!("call_{n}"), "name": name, "arguments": "{\"n\":1}"}});
            format!("event: response.output_item.done\ndata: {data}\n\n")
        };
        // What a call starts with isn't used once it is done.
        let started = serde_json::json!({"output_index": 1, "item": {"type": "function_call",
            "call_id": "call_1", "name": "", "arguments": "{}"}});
        let body = [
            "event: response.output_item.done\ndata: {\"item\":{\"type\":\"reasoning\"}}\n\n"
                .into(),
            format!("event: response.output_item.added\ndata: {started}\n\n"),
            // 2 calls whose pieces arrive in turn, then one that arrives whole after an empty piece.
            piece(1, "{\"n\""),
            piece(2, "{\"n\""),
            piece(1, ":1}"),
            done(1, "read_file"),
            piece(2, ":1}"),
            done(2, "list_dir"),
            piece(3, ""),
            done(3, "terminal"),
            "event: response.completed\ndata: {\"response\":{}}\n\n".into(),
        ]
        .concat();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
            .mount(&server)
            .await;

        let chunks: Vec<_> = CodexProvider::new("k")
            .with_base_url(server.uri())
            .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
            .collect()
            .await;
        let pieces: Vec<_> = chunks
            .into_iter()
            .filter_map(|chunk| chunk.ok()?.delta?.tool_calls)
            .flatten()
            .collect();
        // A piece is passed on at once, so a dropped connection is known to have cut a call.
        assert!(pieces[0].id.is_none());
        let mut calls = vec![[String::new(), String::new(), String::new()]; 3];
        for piece in pieces {
            let [id, name, arguments] = &mut calls[piece.index as usize];
            let function = piece.function.unwrap();
            id.push_str(&piece.id.unwrap_or_default());
            name.push_str(&function.name.unwrap_or_default());
            arguments.push_str(&function.arguments.unwrap_or_default());
        }
        let expected = [
            ["call_1", "read_file", "{\"n\":1}"],
            ["call_2", "list_dir", "{\"n\":1}"],
            ["call_3", "terminal", "{\"n\":1}"],
        ];
        assert_eq!(calls, expected);
    }

    #[tokio::test]
    async fn a_collected_reply_keeps_its_calls_cost_and_reason_when_cut() {
        let usage = serde_json::json!({"input_tokens": 7, "output_tokens": 5});
        let response = serde_json::json!({"response": {"status": "incomplete", "output": [],
            "incomplete_details": {"reason": "max_output_tokens"}, "usage": usage}});
        let end = format!("event: response.incomplete\ndata: {response}\n\n");
        let item = serde_json::json!({"item": {"type": "function_call", "call_id": "call_1",
            "name": "read_file", "arguments": "{}"}});
        let call = format!("event: response.output_item.done\ndata: {item}\n\n");
        let start = |id: &str| {
            let item = serde_json::json!({"item": {"type": "function_call", "call_id": id,
                "name": "read_file", "arguments": ""}});
            format!("event: response.output_item.added\ndata: {item}\n\n")
        };
        let bare = "event: response.incomplete\ndata: {\"response\":{}}\n\n";
        // Some servers give the reason in an event named `completed`.
        let listing = |output: &[&Value]| {
            let data = serde_json::json!({"response": {"status": "incomplete", "output": output}});
            format!("event: response.completed\ndata: {data}\n\n")
        };
        let one = &item["item"];
        let [blank, missing] = ["".into(), Value::Null].map(|arguments| {
            serde_json::json!({"type": "function_call", "call_id": "call_2",
                "name": "read_file", "arguments": arguments})
        });
        let message = serde_json::json!({"type": "message", "content": [{"text": "Hi"}]});
        let begun = "event: response.output_item.added\n\
            data: {\"item\":{\"type\":\"message\",\"content\":[{\"text\":\"H\"}]}}\n\n";
        let no_id = start("call_2").replace("\"call_id\":\"call_2\",", "");
        let completed = "event: response.completed\ndata: {\"response\":{}}\n\n";
        let text = "event: response.output_text.delta\ndata: {\"delta\":\"Hi\"}\n\n";

        for (body, content, calls, reason, tokens) in [
            (
                format!("{}{call}{end}", start("call_1")),
                None,
                "{}",
                "length",
                Some(12),
            ),
            // The second call was cut off before its arguments, and the last event may say little.
            (
                format!("{call}{}{end}", start("call_2")),
                None,
                "{} {",
                "length",
                Some(12),
            ),
            (
                format!("{call}{}{bare}", start("call_2")),
                None,
                "{} {",
                "length",
                None,
            ),
            (
                format!("{}{}", start("call_2"), listing(&[one])),
                None,
                "{} {",
                "length",
                None,
            ),
            (
                format!("{}{}", start("call_2"), listing(&[&blank, one])),
                None,
                "{} {",
                "length",
                None,
            ),
            (
                format!("{}{}", start("call_2"), listing(&[&missing, one])),
                None,
                "{} {",
                "length",
                None,
            ),
            // An unfinished message is read from its pieces, not from what it started with.
            (
                format!("{begun}{text}{end}"),
                Some("Hi"),
                "",
                "length",
                Some(12),
            ),
            // A call without an id isn't taken for a message, which has none either.
            (
                format!("{no_id}{}", listing(&[&message])),
                Some("Hi"),
                "{",
                "length",
                None,
            ),
            // A reply that ended well has no cut call, so one never given whole isn't run blank.
            (
                format!("{text}{}{completed}", start("call_1")),
                Some("Hi"),
                "",
                "stop",
                None,
            ),
            (format!("{text}{end}"), Some("Hi"), "", "length", Some(12)),
            // A server that never sends the last event.
            (text.to_string(), Some("Hi"), "", "stop", None),
        ] {
            let raw = format!("HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n{body}");
            let url = serve_once(Box::leak(raw.into_bytes().into_boxed_slice())).await;
            let reply = CodexProvider::new("k")
                .collect_streaming_response(reqwest::get(&url).await.unwrap(), "k", "gpt-5")
                .await
                .unwrap();
            assert_eq!(reply.message.content.as_deref(), content);
            let arguments = reply.message.tool_calls.iter().flatten();
            let arguments: Vec<_> = arguments
                .map(|call| call.function.arguments.as_str())
                .collect();
            assert_eq!(arguments.join(" "), calls);
            assert_eq!(reply.finish_reason.as_deref(), Some(reason));
            assert_eq!(reply.usage.map(|usage| usage.total_tokens), tokens);
        }
    }

    #[tokio::test]
    async fn codex_benches_a_pooled_key_that_gets_429() {
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let pool = Arc::new(CredentialPool::new(vec!["key-a".into(), "key-b".into()]));
        let provider = CodexProvider::new("unused")
            .with_base_url(server.uri())
            .with_credential_pool(pool.clone());

        let messages = [Message::user("Read the fixture")];
        assert!(provider
            .chat_completion(&messages, &[], None, None, None, None)
            .await
            .is_err());
        assert_eq!(pool.get_key(), "key-b");
        assert_eq!(pool.get_key(), "key-b", "the 429 key stays out of rotation");
    }

    #[test]
    fn codex_provider_request_timeout_seconds_configures_client() {
        let provider = CodexProvider::new("sk-test").with_request_timeout_seconds(45.0);

        assert_eq!(
            provider.configured_request_timeout(),
            Some(Duration::from_secs(45))
        );
    }

    #[test]
    fn codex_provider_ignores_invalid_request_timeout_seconds() {
        for value in [
            None,
            Some(0.0),
            Some(-1.0),
            Some(f64::INFINITY),
            Some(f64::NAN),
        ] {
            let provider =
                CodexProvider::new("sk-test").with_optional_request_timeout_seconds(value);
            assert_eq!(provider.configured_request_timeout(), None);
        }
    }

    #[test]
    fn codex_provider_lazily_builds_and_resets_http_client() {
        let provider = CodexProvider::new("sk-test").with_optional_request_timeout_seconds(None);
        assert!(provider.client.lock().unwrap().is_none());

        let _ = provider.current_client();
        assert!(provider.client.lock().unwrap().is_some());

        let detached = provider
            .clone()
            .with_optional_request_timeout_seconds(Some(15.0));
        assert!(detached.client.lock().unwrap().is_none());
        assert!(provider.client.lock().unwrap().is_some());

        let restricted = detached
            .with_transport_policy(HttpTransportPolicy::NoRedirect)
            .unwrap();
        assert!(restricted.client.lock().unwrap().is_some());
    }

    #[test]
    fn test_convert_input_basic() {
        let messages = vec![
            Message::system("You are helpful"),
            Message::user("Hello"),
            Message::assistant("Hi!"),
        ];
        let input = CodexProvider::convert_input(&messages);
        assert_eq!(
            CodexProvider::convert_instructions(&messages).as_deref(),
            Some("You are helpful")
        );
        assert_eq!(input.len(), 2);
        assert_eq!(input[0]["role"], "user");
        assert_eq!(input[1]["role"], "assistant");
        assert_eq!(input[0]["content"][0]["type"], "input_text");
        assert_eq!(input[0]["content"][0]["text"], "Hello");
        assert_eq!(input[1]["content"][0]["type"], "output_text");
        assert_eq!(input[1]["content"][0]["text"], "Hi!");
    }

    #[test]
    fn test_convert_input_with_tool_calls() {
        let messages = vec![
            Message::user("Read file"),
            Message {
                role: MessageRole::Assistant,
                content: None,
                tool_calls: Some(vec![ToolCall {
                    id: "call_1".to_string(),
                    function: FunctionCall {
                        name: "read_file".to_string(),
                        arguments: r#"{"path":"test.txt"}"#.to_string(),
                    },
                    extra_content: None,
                }]),
                tool_call_id: None,
                name: None,
                reasoning_content: None,
                anthropic_content_blocks: None,
                cache_control: None,
            },
            Message::tool_result("call_1", "file contents"),
        ];
        let input = CodexProvider::convert_input(&messages);
        assert_eq!(input.len(), 3);
        assert_eq!(input[1]["type"], "function_call");
        assert_eq!(input[1]["name"], "read_file");
        assert_eq!(input[2]["type"], "function_call_output");
        assert_eq!(input[2]["call_id"], "call_1");
    }

    #[test]
    fn responses_body_keeps_the_cache_tier_control_off_the_wire() {
        let provider = CodexProvider::openai_pro("token", "gpt-5.5");
        let extra_body = serde_json::json!({"prompt_cache_ttl": "1h"});
        let body = provider.build_body(
            &[Message::user("Say ok")],
            &[],
            None,
            None,
            "gpt-5.5",
            Some(&extra_body),
            false,
        );
        assert!(body.get("prompt_cache_ttl").is_none(), "{body}");
    }

    #[test]
    fn openai_pro_body_uses_chatgpt_codex_contract() {
        let provider = CodexProvider::openai_pro("token", "gpt-5.5");
        let messages = vec![Message::system("Be exact"), Message::user("Say ok")];
        let extra_body = serde_json::json!({
            "strict_api": true,
            "supports_vision": true,
            "strict_tool_calls": true,
            "provider_strict": true,
            "service_tier": "fast"
        });
        let body = provider.build_body(
            &messages,
            &[],
            None,
            None,
            "gpt-5.5",
            Some(&extra_body),
            false,
        );

        assert_eq!(body["model"], "gpt-5.5");
        assert_eq!(body["instructions"], "Be exact");
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["service_tier"], "fast");
        assert!(body.get("strict_api").is_none());
        assert!(body.get("supports_vision").is_none());
        assert!(body.get("strict_tool_calls").is_none());
        assert!(body.get("provider_strict").is_none());
        assert_eq!(body["input"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn openai_pro_dynamic_alias_uses_supported_chatgpt_wire_model() {
        let provider = CodexProvider::openai_pro("token", "dynamic");
        assert_eq!(
            provider.effective_wire_model("dynamic"),
            OPENAI_CODEX_DYNAMIC_WIRE_MODEL
        );
        assert_eq!(
            provider.effective_wire_model("openai:dynamic"),
            OPENAI_CODEX_DYNAMIC_WIRE_MODEL
        );
        assert_eq!(
            provider.effective_wire_model("openai-codex:dynamic"),
            OPENAI_CODEX_DYNAMIC_WIRE_MODEL
        );
        assert_eq!(provider.effective_wire_model("gpt-5.5"), "gpt-5.5");
        assert_eq!(
            provider.effective_wire_model("dynamic-runtime-model"),
            "dynamic-runtime-model"
        );

        let body = provider.build_body(
            &[Message::user("Say ok")],
            &[],
            None,
            None,
            provider.effective_wire_model("dynamic").as_str(),
            None,
            false,
        );

        assert_eq!(body["model"], OPENAI_CODEX_DYNAMIC_WIRE_MODEL);
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
    }

    #[test]
    fn openai_pro_extra_body_cannot_restore_dynamic_wire_model() {
        let provider = CodexProvider::openai_pro("token", "dynamic");
        let extra_body = serde_json::json!({
            "model": "dynamic",
            "service_tier": "priority"
        });

        let body = provider.build_body(
            &[Message::user("Say ok")],
            &[],
            None,
            None,
            OPENAI_CODEX_DYNAMIC_WIRE_MODEL,
            Some(&extra_body),
            false,
        );

        assert_eq!(body["model"], OPENAI_CODEX_DYNAMIC_WIRE_MODEL);
        assert_eq!(body["service_tier"], "priority");
    }

    #[test]
    fn codex_api_dynamic_alias_stays_literal_outside_chatgpt_backend() {
        let provider = CodexProvider::new("sk-test").with_model("dynamic");

        assert_eq!(provider.effective_wire_model("dynamic"), "dynamic");
    }

    #[test]
    fn openai_pro_request_uses_json_body_and_sse_accept_contract() {
        let token = "token";
        let provider = CodexProvider::openai_pro(token, "gpt-5.5");
        let body = provider.build_body(
            &[Message::user("Say ok")],
            &[],
            None,
            None,
            "gpt-5.5",
            None,
            false,
        );
        let request = provider
            .request_builder(
                &format!("{}/responses", provider.base_url.trim_end_matches('/')),
                token,
                &body,
            )
            .build()
            .expect("request");
        let headers = request.headers();

        assert_eq!(
            headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        assert_eq!(
            headers.get(ACCEPT).and_then(|v| v.to_str().ok()),
            Some("text/event-stream")
        );
        assert_eq!(
            headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()),
            Some("Bearer token")
        );
        assert_eq!(
            headers.get("OpenAI-Beta").and_then(|v| v.to_str().ok()),
            Some(CODEX_RESPONSES_BETA_HEADER)
        );
        assert_eq!(
            headers.get("originator").and_then(|v| v.to_str().ok()),
            Some("codex_cli_rs")
        );
    }

    #[test]
    fn test_parse_response_text() {
        let json = serde_json::json!({
            "output": [
                {
                    "type": "message",
                    "content": [{"type": "output_text", "text": "Hello!"}]
                }
            ],
            "model": "codex-mini-latest",
            "status": "completed",
            "usage": {"input_tokens": 10, "output_tokens": 5}
        });
        let resp = CodexProvider::parse_response(&json).unwrap();
        assert_eq!(resp.message.content.as_deref(), Some("Hello!"));
        assert_eq!(resp.finish_reason.as_deref(), Some("stop"));
    }

    #[test]
    fn an_incomplete_response_was_cut_at_its_limit_unless_it_was_filtered() {
        for (details, finish_reason) in [
            (Value::Null, "length"),
            (serde_json::json!({"reason": "max_output_tokens"}), "length"),
            (
                serde_json::json!({"reason": "content_filter"}),
                "content_filter",
            ),
            (serde_json::json!({"reason": "other"}), "length"),
        ] {
            let resp = CodexProvider::parse_response(&serde_json::json!({
                "output": [],
                "status": "incomplete",
                "incomplete_details": details
            }))
            .unwrap();
            assert_eq!(resp.finish_reason.as_deref(), Some(finish_reason));
        }
    }

    #[test]
    fn responses_usage_counts_cached_prompt_tokens() {
        let json = serde_json::json!({
            "output": [],
            "model": "codex-mini-latest",
            "status": "completed",
            "usage": {"input_tokens": 100, "output_tokens": 5,
                      "input_tokens_details": {"cached_tokens": 80, "cache_write_tokens": 15}}
        });
        let usage = CodexProvider::parse_response(&json).unwrap().usage.unwrap();
        assert_eq!(
            (
                usage.prompt_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens
            ),
            (100, 80, 15)
        );
        assert_eq!(usage.total_tokens, 105);

        // Reads and writes are parts of `input_tokens`, so neither exceeds it.
        let clamped = |details: Value| {
            let usage = responses_usage(&serde_json::json!({
                "input_tokens": 10, "output_tokens": 1, "input_tokens_details": details
            }));
            (usage.cache_read_tokens, usage.cache_write_tokens)
        };
        assert_eq!(clamped(serde_json::json!({"cached_tokens": 99})), (10, 0));
        assert_eq!(
            clamped(serde_json::json!({"cached_tokens": 4, "cache_write_tokens": 9})),
            (4, 6)
        );
    }

    #[test]
    fn test_parse_response_tool_call() {
        let json = serde_json::json!({
            "output": [
                {
                    "type": "function_call",
                    "call_id": "fc_1",
                    "name": "read_file",
                    "arguments": "{\"path\":\"test.txt\"}"
                }
            ],
            "model": "codex-mini-latest",
            "status": "completed"
        });
        let resp = CodexProvider::parse_response(&json).unwrap();
        let tc = resp.message.tool_calls.as_ref().unwrap();
        assert_eq!(tc.len(), 1);
        assert_eq!(tc[0].id, "fc_1");
        assert_eq!(tc[0].function.name, "read_file");
    }

    #[test]
    fn codex_sends_the_replaced_credential_from_every_clone() {
        let provider = CodexProvider::new("old-token");
        let clone = provider.clone();
        assert!(provider.replace_credential("new-token"));
        assert_eq!(clone.effective_api_key(), "new-token");

        let parsed = CodexProvider::parse_response(&serde_json::json!({
            "model": "codex-mini-latest",
            "status": "completed"
        }))
        .unwrap();
        assert!(parsed.message.content.is_none());
    }

    async fn serve_once(raw_response: &'static [u8]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = socket.read(&mut buf).await;
            let _ = socket.write_all(raw_response).await;
            let _ = socket.shutdown().await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn codex_rate_limit_truncated_error_and_empty_completed_stream() {
        let tracker = Arc::new(RateLimitTracker::new());
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("retry-after", "0.005".parse().unwrap());
        tracker.update_from_headers(&headers);

        let err_url = serve_once(
            b"HTTP/1.1 500 Internal Server Error\r\ntransfer-encoding: chunked\r\n\r\n20\r\npart",
        )
        .await;
        let provider = CodexProvider::new("key")
            .with_base_url(err_url)
            .with_rate_limiter(tracker);
        let err = provider
            .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
            .await
            .unwrap_err();
        assert!(err.to_string().ends_with(": part...[truncated]"), "{err}");
        // After the 5ms retry-after elapses, check_rate_limit takes the no-wait path.
        provider.check_rate_limit().await;

        let sse_body = concat!(
            "event: response.completed\n",
            "data: {\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n"
        );
        let sse_raw: &'static [u8] = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\n\r\n{}",
                sse_body.len(),
                sse_body
            )
            .into_bytes()
            .into_boxed_slice(),
        );
        let sse_url = serve_once(sse_raw).await;
        let resp = reqwest::get(&sse_url).await.unwrap();
        let streamed = provider
            .collect_streaming_response(resp, "test-key", "gpt-5")
            .await
            .unwrap();
        assert!(streamed.message.content.is_none());

        let failed_url = serve_once(
            b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\nevent: response.failed\ndata: {\"error\":\"Bad key made-up-plover-5150\"}\n\n",
        )
        .await;
        let resp = reqwest::get(&failed_url).await.unwrap();
        let err = provider
            .collect_streaming_response(resp, "made-up-plover-5150", "gpt-5")
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            r#"LLM API error: response failed: {"error":"Bad key ***"}"#
        );
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "api_bridge_coverage_gen.rs"]
mod coverage_gen;
