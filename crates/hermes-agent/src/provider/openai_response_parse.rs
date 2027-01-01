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

fn extract_tool_call_id(tc: &Value) -> Option<String> {
    non_blank_tool_id(tc.get("id"))
        .or_else(|| non_blank_tool_id(tc.get("call_id")))
        .map(str::to_string)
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
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = std::fmt::Write::write_fmt(&mut hex, format_args!("{byte:02x}"));
    }
    format!("call_{hex}")
}

fn allocate_unique_tool_call_id(
    seen: &mut std::collections::HashSet<String>,
    base: String,
) -> String {
    if seen.insert(base.clone()) {
        return base;
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}_d{suffix}");
        if seen.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

fn parse_sse_tool_calls(delta_obj: Option<&Value>) -> Option<Vec<ToolCallDelta>> {
    let arr = delta_obj?.get("tool_calls")?.as_array()?;
    let calls = arr
        .iter()
        .filter_map(|tc| {
            let index = tc.get("index").and_then(|i| i.as_u64())? as u32;
            let id = extract_tool_call_id(tc);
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

fn parse_openai_tool_calls(message_obj: &Value) -> Option<Vec<hermes_core::ToolCall>> {
    let arr = message_obj.get("tool_calls")?.as_array()?;
    let mut seen = std::collections::HashSet::with_capacity(arr.len());
    let calls = arr
        .iter()
        .enumerate()
        .filter_map(|(idx, tc)| {
            let function = tc.get("function")?;
            let name = function.get("name")?.as_str()?.to_string();
            let (arguments, _) = arguments_value_to_string(function.get("arguments"));
            let raw_id = extract_tool_call_id(tc)
                .unwrap_or_else(|| deterministic_fallback_tool_call_id(idx, &name, &arguments));
            let id = allocate_unique_tool_call_id(&mut seen, raw_id);
            let extra_content = tc.get("extra_content").filter(|v| !v.is_null()).cloned();

            Some(hermes_core::ToolCall {
                id,
                function: hermes_core::FunctionCall { name, arguments },
                extra_content,
            })
        })
        .collect();
    Some(calls)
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

fn parse_openai_message(message_obj: &Value, joins: bool) -> Message {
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
        tool_calls: parse_openai_tool_calls(message_obj),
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
        message: parse_openai_message(message_obj, joins),
        usage: parse_openai_usage(json),
        model,
        finish_reason,
    })
}

/// The HTTP status inside the error of a reply sent with 200, as OpenRouter sends one once the
/// request has started. A 404 is left out: it can mean that no endpoint takes the tools, and the
/// retry without tools answers that.
pub(crate) fn error_code_status(json: &Value) -> Option<i64> {
    let code = json.get("error")?.get("code")?;
    let code = code
        .as_i64()
        .or_else(|| code.as_str()?.trim().parse().ok())?;
    ((400..600).contains(&code) && code != 404).then_some(code)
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
mod tool_call_id_settling_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_openai_tool_calls_settles_missing_blank_call_id_and_duplicates() {
        let msg = json!({
            "tool_calls": [
                {
                    "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}
                },
                {
                    "id": "   ",
                    "call_id": "  resp_call_1  ",
                    "function": {"name": "read_file", "arguments": "{\"path\":\"b.rs\"}"}
                },
                {
                    "id": "call_0",
                    "function": {"name": "terminal", "arguments": "{\"command\":\"ls\"}"}
                },
                {
                    "id": "call_0",
                    "function": {"name": "terminal", "arguments": "{\"command\":\"pwd\"}"}
                },
                {
                    "id": "call_0_d2",
                    "function": {"name": "terminal", "arguments": "{\"command\":\"id\"}"}
                },
                {
                    "id": "call_0",
                    "function": {"name": "terminal", "arguments": "{\"command\":\"whoami\"}"}
                }
            ]
        });

        let first = parse_openai_tool_calls(&msg).expect("tool_calls parsed");
        let second = parse_openai_tool_calls(&msg).expect("deterministic replay");
        assert_eq!(first.len(), 6);
        assert!(first[0].id.starts_with("call_") && first[0].id.len() == 21);
        assert_eq!(first[0].id, second[0].id, "fallback ID must be deterministic");
        assert_eq!(first[1].id, "resp_call_1");
        assert_eq!(first[2].id, "call_0");
        assert_eq!(first[3].id, "call_0_d2");
        assert_eq!(first[4].id, "call_0_d2_d2");
        assert_eq!(first[5].id, "call_0_d3");
    }

    #[test]
    fn parse_sse_tool_calls_falls_back_to_call_id_and_ignores_blank_ids() {
        let delta = json!({
            "tool_calls": [
                {
                    "index": 0,
                    "id": "  ",
                    "call_id": " call_sse_1 ",
                    "function": {"name": "read_file"}
                },
                {"index": 1, "id": "   ", "function": {"arguments": "{}"}}
            ]
        });
        let calls = parse_sse_tool_calls(Some(&delta)).expect("sse deltas");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id.as_deref(), Some("call_sse_1"));
        assert_eq!(calls[1].id, None);
    }
}
