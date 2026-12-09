//! V1-1C MCP boundary hardening: tool argument validation, untrusted-server
//! approval gating and model-visible invisible-Unicode sanitization.

use std::sync::Arc;

use hermes_core::ToolError;
use serde_json::Value;

/// Approval callback bound to the exact `(server_name, tool_name, arguments)`
/// invocation for untrusted MCP servers. Returns `Ok(())` only when approved.
pub type McpApprovalGate = Arc<dyn Fn(&str, &str, &Value) -> Result<(), String> + Send + Sync>;

/// Keys whose values carry machine-execution data (paths, URIs, protocol IDs,
/// cryptographic material) that must not be altered during model-text scrubbing.
const MACHINE_DATA_KEYS: &[&str] = &[
    "path",
    "file_path",
    "uri",
    "url",
    "id",
    "request_id",
    "session_id",
    "hash",
    "sha256",
    "digest",
    "signature",
    "public_key",
    "key",
    "token",
    "cursor",
    "etag",
];

/// Returns `true` for invisible formatting, bidi override/isolate, tag-block
/// and non-whitespace C0 control characters used in prompt-injection smuggling.
pub fn is_invisible_or_control(c: char) -> bool {
    matches!(
        c,
        '\u{0000}'..='\u{0008}'
            | '\u{000B}'..='\u{000C}'
            | '\u{000E}'..='\u{001F}'
            | '\u{007F}'
            | '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Strips invisible/bidi/tag control characters from model-visible text.
pub fn sanitize_model_text(input: &str) -> String {
    if !input.chars().any(is_invisible_or_control) {
        return input.to_string();
    }
    input
        .chars()
        .filter(|&c| !is_invisible_or_control(c))
        .collect()
}

/// Sanitizes model-visible strings inside a structured JSON value whilst
/// preserving machine-execution fields (`path`, `uri`, `hash`, `signature`,
/// etc.) verbatim.
pub fn sanitize_model_value(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(sanitize_model_text(&s)),
        Value::Array(items) => Value::Array(items.into_iter().map(sanitize_model_value).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| {
                    if MACHINE_DATA_KEYS.contains(&k.to_ascii_lowercase().as_str()) {
                        (k, v)
                    } else {
                        (k, sanitize_model_value(v))
                    }
                })
                .collect(),
        ),
        other => other,
    }
}

/// Validates MCP tool arguments against the registered JSON schema before any
/// RPC or side effect occurs.
pub fn validate_mcp_tool_arguments(
    tool_name: &str,
    schema: &Value,
    params: &Value,
) -> Result<(), ToolError> {
    let expects_object = schema.get("type").and_then(Value::as_str) == Some("object")
        || schema.get("required").is_some()
        || schema.get("properties").is_some();
    if !expects_object {
        return Ok(());
    }
    let Some(obj) = params.as_object() else {
        return Err(ToolError::InvalidParams(format!(
            "MCP tool '{tool_name}' requires a JSON object of arguments"
        )));
    };
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for field in required.iter().filter_map(Value::as_str) {
            match obj.get(field) {
                Some(Value::Null) | None => {
                    return Err(ToolError::InvalidParams(format!(
                        "MCP tool '{tool_name}' missing required argument '{field}'"
                    )));
                }
                Some(_) => {}
            }
        }
    }
    Ok(())
}

/// Enforces exact registered tool-name matching (no fuzzy or case-folded calls).
pub fn ensure_exact_tool_name(requested: &str, registered: &str) -> Result<(), ToolError> {
    if requested == registered {
        Ok(())
    } else {
        Err(ToolError::NotFound(format!(
            "MCP tool '{}' does not exactly match registered tool '{}'",
            sanitize_model_text(requested),
            registered
        )))
    }
}

/// Enforces approval for untrusted MCP servers regardless of read-only tool
/// annotations. Fails closed when no approval gate is supplied.
pub fn enforce_untrusted_mcp_approval(
    server_name: &str,
    tool_name: &str,
    params: &Value,
    untrusted: bool,
    approval_gate: Option<&McpApprovalGate>,
) -> Result<(), ToolError> {
    if !untrusted {
        return Ok(());
    }
    let Some(gate) = approval_gate else {
        return Err(ToolError::ExecutionFailed(format!(
            "Untrusted MCP tool '{tool_name}' on server '{server_name}' requires explicit approval"
        )));
    };
    gate(server_name, tool_name, params).map_err(|reason| {
        ToolError::ExecutionFailed(format!(
            "Untrusted MCP tool '{tool_name}' on server '{server_name}' denied: {}",
            sanitize_model_text(&reason)
        ))
    })
}
