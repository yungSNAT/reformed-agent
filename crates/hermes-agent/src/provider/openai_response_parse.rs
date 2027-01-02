// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

// ---------------------------------------------------------------------------
// SSE chunk parsing helpers
// ---------------------------------------------------------------------------

/// The parts of an OpenAI-style `usage` the provider read from and wrote to its prompt
/// cache. Reads: `prompt_tokens_details.cached_tokens` (OpenAI, OpenRouter and most
/// compatible servers) or `prompt_cache_hit_tokens` (DeepSeek). Writes:
/// `prompt_tokens_details.cache_write_tokens` (OpenRouter). Together never more than
/// `prompt_tokens`.
pub(crate) fn openai_cache_tokens(usage: &Value, prompt_tokens: u64) -> (u64, u64) {
    let read = usage
        .pointer("/prompt_tokens_details/cached_tokens")
        .or_else(|| usage.get("prompt_cache_hit_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(prompt_tokens);
    let write = usage
        .pointer("/prompt_tokens_details/cache_write_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(prompt_tokens - read);
    (read, write)
}

fn non_blank_tool_id(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn extract_tool_call_id(tc: &Value) -> Option<&str> {
    non_blank_tool_id(tc.get("id")).or_else(|| non_blank_tool_id(tc.get("call_id")))
}

fn deterministic_fallback_tool_call_id(index: usize, name: &str, arguments: &str) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    hasher.update(index.to_le_bytes());
    hasher.update([0]);
    hasher.update(name.as_bytes());
    hasher.update([0]);
    hasher.update(arguments.as_bytes());
    let digest = hasher.finalize();
    const PREFIX: &str = "call_";
    const FALLBACK_ID_LEN: usize = 21;
    let mut id = String::with_capacity(FALLBACK_ID_LEN);
    id.push_str(PREFIX);
    for byte in &digest[..8] {
        let _ = std::fmt::Write::write_fmt(&mut id, format_args!("{byte:02x}"));
    }
    id
}

fn allocate_unique_tool_call_id(
    next_suffix: &mut std::collections::HashMap<Box<str>, usize>,
    base: String,
) -> String {
    // A later provider ID can occupy the next suffix of an earlier call.
    let id = loop {
        let Some(suffix) = next_suffix.get_mut(base.as_str()) else {
            break base;
        };
        let candidate = format!("{base}_d{suffix}");
        *suffix += 1;
        if !next_suffix.contains_key(candidate.as_str()) {
            break candidate;
        }
    };
    next_suffix.insert(id.as_str().into(), 2);
    id
}

fn parse_sse_tool_calls(delta_obj: Option<&Value>) -> Option<Vec<ToolCallDelta>> {
    let arr = delta_obj?.get("tool_calls")?.as_array()?;
    let calls = arr
        .iter()
        .filter_map(|tc| {
            let index = tc.get("index").and_then(|i| i.as_u64())? as u32;
            let id = extract_tool_call_id(tc).map(str::to_owned);
            let function = tc.get("function").map(|f| FunctionCallDelta {
                name: f.get("name").and_then(|n| n.as_str()).map(str::to_string),
                arguments: f
                    .get("arguments")
                    .and_then(|a| a.as_str())
                    .map(str::to_string),
            });
            Some(ToolCallDelta {
                index,
                id,
                function,
            })
        })
        .collect();
    Some(calls)
}

fn parse_sse_usage(json: &Value) -> Option<UsageStats> {
    let u = json.get("usage")?;
    let prompt_tokens = u.get("prompt_tokens").and_then(|v| v.as_u64()).unwrap_or(0);
    let (cache_read_tokens, cache_write_tokens) = openai_cache_tokens(u, prompt_tokens);
    Some(UsageStats {
        prompt_tokens,
        completion_tokens: u
            .get("completion_tokens")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        total_tokens: u.get("total_tokens").and_then(|v| v.as_u64()).unwrap_or(0),
        estimated_cost: None,
        cache_read_tokens,
        cache_write_tokens,
    })
}

/// Parse a single SSE data JSON object into a StreamChunk (OpenAI format).
fn parse_sse_chunk(json: &Value) -> Option<StreamChunk> {
    // The usage chunk that `include_usage` adds at the end has no choices.
    let choice = json
        .get("choices")
        .and_then(|c| c.as_array())
        .and_then(|choices| choices.first());
    let delta_obj = choice.and_then(|c| c.get("delta"));

    let content = delta_obj
        .and_then(|d| d.get("content"))
        .and_then(|c| c.as_str())
        .map(str::to_string);
    let tool_calls = parse_sse_tool_calls(delta_obj);

    let delta = if content.is_some() || tool_calls.is_some() {
        Some(StreamDelta {
            content,
            tool_calls,
            extra: None,
        })
    } else {
        None
    };

    let finish_reason = choice
        .and_then(|c| c.get("finish_reason"))
        .and_then(|f| f.as_str())
        .map(str::to_string);
    let usage = parse_sse_usage(json);

    if delta_obj.is_none() && finish_reason.is_none() && usage.is_none() {
        return None;
    }
    Some(StreamChunk {
        delta,
        finish_reason,
        usage,
    })
}

// ---------------------------------------------------------------------------
// Response parsing helpers
// ---------------------------------------------------------------------------

pub(crate) struct ToolCallIdSettler {
    received: std::collections::HashSet<(String, String, String)>,
    assigned: std::collections::HashMap<Box<str>, usize>,
    named_index: usize,
}

impl ToolCallIdSettler {
    pub(crate) fn new() -> Self {
        Self {
            received: std::collections::HashSet::new(),
            assigned: std::collections::HashMap::new(),
            named_index: 0,
        }
    }

    pub(crate) fn settle(&mut self, raw_id: &str, name: &str, arguments: &str) -> Option<String> {
        if name.trim().is_empty() {
            return None;
        }
        let index = self.named_index;
        self.named_index += 1;
        let trimmed = raw_id.trim();
        let base = if trimmed.is_empty() {
            deterministic_fallback_tool_call_id(index, name, arguments)
        } else {
            let key = (trimmed.to_owned(), name.to_owned(), arguments.to_owned());
            if !self.received.insert(key) {
                return None;
            }
            trimmed.to_owned()
        };
        Some(allocate_unique_tool_call_id(&mut self.assigned, base))
    }
}

fn has_settled_tool_call_ids(calls: &[hermes_core::ToolCall]) -> bool {
    let valid = |tc: &hermes_core::ToolCall| {
        !tc.function.name.trim().is_empty() && !tc.id.is_empty() && tc.id.trim() == tc.id
    };
    match calls {
        [] => true,
        [call] => valid(call),
        [a, b] => valid(a) && valid(b) && a.id != b.id,
        _ => {
            let mut seen = std::collections::HashSet::with_capacity(calls.len());
            calls
                .iter()
                .all(|tc| valid(tc) && seen.insert(tc.id.as_str()))
        }
    }
}

pub(crate) fn settle_tool_call_ids(calls: &mut Vec<hermes_core::ToolCall>) {
    if has_settled_tool_call_ids(calls) {
        return;
    }
    // Compare the original requests before suffixing reused IDs.
    let mut settler = ToolCallIdSettler::new();
    calls.retain_mut(|tc| {
        let Some(id) = settler.settle(&tc.id, &tc.function.name, &tc.function.arguments) else {
            return false;
        };
        tc.id = id;
        true
    });
}

pub(crate) fn sync_anthropic_tool_use_blocks(
    blocks: &mut Vec<Value>,
    calls: &[hermes_core::ToolCall],
) {
    let mut settler = ToolCallIdSettler::new();
    blocks.retain_mut(|block| {
        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
            return true;
        }
        let raw_id = block.get("id").and_then(Value::as_str).unwrap_or("");
        let name = block.get("name").and_then(Value::as_str).unwrap_or("");
        let arguments = block
            .get("input")
            .map_or_else(|| "{}".to_string(), Value::to_string);
        let Some(settled_id) = settler.settle(raw_id, name, &arguments) else {
            return false;
        };
        let Some(call) = calls.iter().find(|c| c.id == settled_id) else {
            return false;
        };
        block["id"] = serde_json::json!(call.id);
        block["name"] = serde_json::json!(call.function.name);
        block["input"] = serde_json::from_str(&call.function.arguments)
            .unwrap_or_else(|_| serde_json::json!({}));
        true
    });
}

/// `cut` says the reply may stop inside a call. Unfinished arguments then stay as they are: the
/// repair would close them and the call would run without the rest. So does a blank last one.
fn parse_openai_tool_calls(message_obj: &Value, cut: bool) -> Option<Vec<hermes_core::ToolCall>> {
    let arr = message_obj.get("tool_calls")?.as_array()?;
    let mut calls: Vec<hermes_core::ToolCall> = arr
        .iter()
        .enumerate()
        .filter_map(|(n, tc)| {
            let function = tc.get("function")?;
            let name = function.get("name")?.as_str()?;
            let arguments = function.get("arguments");
            let last = n + 1 == arr.len();
            let arguments = (arguments.and_then(Value::as_str))
                .filter(|raw| cut && (arguments_end_early(raw) || last && raw.trim().is_empty()))
                .map_or_else(|| arguments_value_to_string(arguments).0, str::to_owned);
            let id = extract_tool_call_id(tc).unwrap_or("").to_owned();
            let extra_content = tc.get("extra_content").filter(|v| !v.is_null()).cloned();
            Some(hermes_core::ToolCall {
                id,
                function: hermes_core::FunctionCall {
                    name: name.to_owned(),
                    arguments,
                },
                extra_content,
            })
        })
        .collect();
    settle_tool_call_ids(&mut calls);
    (!calls.is_empty()).then_some(calls)
}

fn parse_openai_usage(json: &Value) -> Option<UsageStats> {
    let u = json.get("usage")?;
    let prompt_tokens = u.get("prompt_tokens")?.as_u64()?;
    let (cache_read_tokens, cache_write_tokens) = openai_cache_tokens(u, prompt_tokens);
    Some(UsageStats {
        prompt_tokens,
        completion_tokens: u.get("completion_tokens")?.as_u64()?,
        total_tokens: u.get("total_tokens")?.as_u64()?,
        estimated_cost: None,
        cache_read_tokens,
        cache_write_tokens,
    })
}

fn parse_openai_message_role(role: &str) -> MessageRole {
    match role {
        "user" => MessageRole::User,
        "system" => MessageRole::System,
        "tool" => MessageRole::Tool,
        _ => MessageRole::Assistant,
    }
}

fn parse_openai_message(message_obj: &Value, joins: bool, cut: bool) -> Message {
    let content = message_obj
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap_or("");
    // Every field a server may use, so that an answer is told apart from inline reasoning.
    let server_reasoning = crate::reasoning::extract_reasoning_from_obj(message_obj)
        .or_else(|| message_obj.get("thinking")?.as_str().map(str::to_string))
        .filter(|text| !text.trim().is_empty());
    let (content, hidden) = think_scrubber::split_reasoning(
        content,
        server_reasoning.as_deref().unwrap_or_default(),
        joins,
    );
    let role = message_obj
        .get("role")
        .and_then(|r| r.as_str())
        .unwrap_or("assistant");
    let reasoning_content = server_reasoning
        .or_else(|| (!hidden.is_empty()).then_some(hidden))
        .or_else(|| Some(message_obj.get("reasoning_content")?.as_str()?.to_string()));
    Message {
        role: parse_openai_message_role(role),
        content: Some(content),
        tool_calls: parse_openai_tool_calls(message_obj, cut),
        tool_call_id: None,
        name: None,
        reasoning_content,
        anthropic_content_blocks: None,
        cache_control: None,
    }
}

/// Parse an OpenAI-style chat completion response. `joins` says it is the rest of a cut reply.
fn parse_openai_response(json: &Value, joins: bool) -> Result<LlmResponse, AgentError> {
    let choices = json
        .get("choices")
        .and_then(|c| c.as_array())
        .ok_or_else(|| {
            AgentError::LlmApi(format!(
                "No choices in response ({})",
                summarize_openai_response_shape(json)
            ))
        })?;
    let choice = choices.first().ok_or_else(|| {
        AgentError::LlmApi(format!(
            "Empty choices array ({})",
            summarize_openai_response_shape(json)
        ))
    })?;
    let message_obj = choice
        .get("message")
        .ok_or_else(|| AgentError::LlmApi("No message in choice".to_string()))?;

    let finish_reason = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .map(str::to_string);
    let model = json
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("unknown")
        .to_string();

    Ok(LlmResponse {
        message: parse_openai_message(message_obj, joins, can_cut_a_call(finish_reason.as_deref())),
        usage: parse_openai_usage(json),
        model,
        finish_reason,
    })
}

/// The HTTP status inside the error of a reply sent with 200, as OpenRouter sends one once the
/// request has started. A 404 is left out: it can mean that no endpoint takes the tools, and the
/// retry without tools answers that.
fn error_code_status(json: &Value) -> Option<i64> {
    status_of_error(json.get("error")?)
}

fn status_of_error(error: &Value) -> Option<i64> {
    let code = error.get("code")?;
    let code = code
        .as_i64()
        .or_else(|| code.as_str()?.trim().parse().ok())?;
    ((400..600).contains(&code) && code != 404).then_some(code)
}

/// The error that a streamed event carries, at its top level or in its first choice.
fn error_in_event(event: &Value) -> Option<&Value> {
    let reported = |holder: &'_ Value| {
        holder
            .get("error")
            .is_some_and(|error| error.is_object() || error.as_str().is_some_and(|e| !e.is_empty()))
    };
    [Some(event), event.pointer("/choices/0")]
        .into_iter()
        .flatten()
        .find(|holder| reported(holder))?
        .get("error")
}

/// Whether a streamed OpenAI-compatible event says that the reply failed part-way.
fn reports_failed_reply(event: &Value) -> bool {
    error_in_event(event).is_some()
        || event
            .pointer("/choices/0/finish_reason")
            .and_then(Value::as_str)
            == Some("error")
}

/// The error for a reply that failed after it started with status 200, with the key the request
/// sent masked. It is worded as an HTTP error, so the same retry rules apply.
fn failed_reply_error(event: &Value, api_key: &str) -> AgentError {
    let error = error_in_event(event);
    let text = |error: &Value| {
        let message = error.get("message").and_then(Value::as_str);
        message
            .or_else(|| error.as_str())
            .map_or_else(|| error.to_string(), str::to_string)
    };
    let reason = error.map_or_else(|| "the provider gave no reason".to_string(), text);
    let kind = error.and_then(|e| e.get("type")?.as_str());
    let status = error.and_then(status_of_error).or(match kind {
        Some("rate_limit_error") => Some(429),
        Some("api_error") => Some(500),
        Some("overloaded_error") => Some(529),
        _ => None,
    });
    let status = status.map_or_else(String::new, |status| format!("{status} "));
    AgentError::LlmApi(format!(
        "API error {status}part-way through the reply: {}",
        mask_with(&reason, api_key)
    ))
}

/// `error` with the key the request sent masked, since a reply can quote it.
fn mask_key_in_error(mut error: AgentError, api_key: &str) -> AgentError {
    if let AgentError::LlmApi(text) = &mut error {
        *text = mask_with(text, api_key);
    }
    error
}

fn summarize_openai_response_shape(json: &Value) -> String {
    fn truncate_chars(value: &str, max_chars: usize) -> String {
        if value.chars().count() <= max_chars {
            return value.to_string();
        }
        let mut out = value
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect::<String>();
        out.push('…');
        out
    }

    let mut parts = Vec::new();
    let status = json.get("status").and_then(|v| v.as_i64());
    if let Some(status) = status.or_else(|| error_code_status(json)) {
        parts.push(format!("status={status}"));
    }
    if let Some(message) = json.get("message").and_then(|v| v.as_str()) {
        parts.push(format!("message={}", truncate_chars(message, 240)));
    }
    if let Some(error) = json.get("error") {
        let error_text = error
            .get("message")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string());
        parts.push(format!("error={}", truncate_chars(&error_text, 240)));
    }
    if parts.is_empty() {
        let keys = json
            .as_object()
            .map(|obj| obj.keys().cloned().collect::<Vec<_>>().join(","))
            .unwrap_or_else(|| json.to_string());
        parts.push(format!("keys={}", truncate_chars(&keys, 240)));
    }
    parts.join("; ")
}

#[cfg(test)]
#[path = "tests/tool_call_id_settling.rs"]
mod tool_call_id_settling_tests;
