// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Redaction and JSON conversion helpers for `MemoryManager`.

use std::collections::HashMap;

use hermes_core::{CacheControl, CacheType, FunctionCall, Message, MessageRole, ToolCall};
use hermes_intelligence::redact_sensitive_text;
use serde_json::Value;

pub(crate) fn redact_memory_text(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    redact_sensitive_text(text)
}

fn is_static_message_metadata(key: &str, value: &Value) -> bool {
    match (key, value) {
        ("role", Value::String(text)) => {
            matches!(text.as_str(), "system" | "user" | "assistant" | "tool")
        }
        ("cache_type", Value::String(text)) => {
            matches!(text.as_str(), "ephemeral" | "persistent")
        }
        _ => false,
    }
}

pub(super) fn redact_memory_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(redact_memory_text(text)),
        Value::Array(items) => Value::Array(items.iter().map(redact_memory_value).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| {
                    let redacted = if is_static_message_metadata(key, value) {
                        value.clone()
                    } else {
                        redact_memory_value(value)
                    };
                    (key.clone(), redacted)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

fn message_role_str(role: MessageRole) -> &'static str {
    match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    }
}

fn cache_type_str(cache_type: CacheType) -> &'static str {
    match cache_type {
        CacheType::Ephemeral => "ephemeral",
        CacheType::Persistent => "persistent",
    }
}

fn redact_cached_label<'a>(text: &'a str, cache: &mut HashMap<&'a str, String>) -> String {
    if text.is_empty() {
        return String::new();
    }
    if let Some(cached) = cache.get(text) {
        return cached.clone();
    }
    let redacted = redact_memory_text(text);
    cache.insert(text, redacted.clone());
    redacted
}

fn redact_tool_call_to_value<'a>(
    tool_call: &'a ToolCall,
    label_cache: &mut HashMap<&'a str, String>,
) -> Value {
    let ToolCall {
        id,
        function: FunctionCall { name, arguments },
        extra_content,
    } = tool_call;
    let mut map = serde_json::Map::new();
    map.insert(
        "id".to_string(),
        Value::String(redact_cached_label(id, label_cache)),
    );
    map.insert(
        "name".to_string(),
        Value::String(redact_cached_label(name, label_cache)),
    );
    map.insert(
        "arguments".to_string(),
        Value::String(redact_memory_text(arguments)),
    );
    if let Some(extra) = extra_content {
        map.insert("extra_content".to_string(), redact_memory_value(extra));
    }
    Value::Object(map)
}

fn redact_message_to_value<'a>(
    message: &'a Message,
    label_cache: &mut HashMap<&'a str, String>,
) -> Value {
    let Message {
        role,
        content,
        tool_calls,
        tool_call_id,
        name,
        reasoning_content,
        anthropic_content_blocks,
        cache_control,
    } = message;
    let mut map = serde_json::Map::new();
    map.insert(
        "role".to_string(),
        Value::String(message_role_str(*role).to_string()),
    );
    if let Some(text) = content {
        map.insert(
            "content".to_string(),
            Value::String(redact_memory_text(text)),
        );
    }
    if let Some(calls) = tool_calls {
        let redacted = calls
            .iter()
            .map(|call| redact_tool_call_to_value(call, label_cache))
            .collect();
        map.insert("tool_calls".to_string(), Value::Array(redacted));
    }
    if let Some(id) = tool_call_id {
        map.insert(
            "tool_call_id".to_string(),
            Value::String(redact_cached_label(id, label_cache)),
        );
    }
    if let Some(name) = name {
        map.insert(
            "name".to_string(),
            Value::String(redact_cached_label(name, label_cache)),
        );
    }
    if let Some(reasoning) = reasoning_content {
        map.insert(
            "reasoning_content".to_string(),
            Value::String(redact_memory_text(reasoning)),
        );
    }
    if let Some(blocks) = anthropic_content_blocks {
        let redacted = blocks.iter().map(redact_memory_value).collect();
        map.insert(
            "anthropic_content_blocks".to_string(),
            Value::Array(redacted),
        );
    }
    if let Some(CacheControl { cache_type }) = cache_control {
        let mut cc_map = serde_json::Map::new();
        cc_map.insert(
            "cache_type".to_string(),
            Value::String(cache_type_str(*cache_type).to_string()),
        );
        map.insert("cache_control".to_string(), Value::Object(cc_map));
    }
    Value::Object(map)
}

pub(super) fn serialize_and_redact_messages(messages: &[Message]) -> Vec<Value> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut label_cache: HashMap<&str, String> = HashMap::new();
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        out.push(redact_message_to_value(message, &mut label_cache));
    }
    out
}
