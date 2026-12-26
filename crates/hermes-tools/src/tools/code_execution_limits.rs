// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Timeout validation, dynamic schema limit formatting, and tool-call budget tracking.

use serde_json::{json, Map, Value};

use hermes_core::ToolError;

/// Default execution timeout in seconds when no backend-specific override is configured.
pub const DEFAULT_EXECUTION_TIMEOUT_SECS: u64 = 30;

const INVALID_TIMEOUT_MSG: &str =
    "Invalid 'timeout' parameter: must be a positive integer greater than 0";

/// Tracks nested tool-call dispatches and limit refusals for one `execute_code` run.
///
/// Refused calls beyond `max_calls` are recorded in `refused_calls` rather than
/// `dispatched_calls`, and can be surfaced in the outer `execute_code` JSON payload
/// even when the executed script catches and ignores the inner refusal error.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ToolCallBudget {
    max_calls: Option<usize>,
    dispatched_calls: usize,
    refused_calls: usize,
}

impl ToolCallBudget {
    /// Creates a budget with an optional maximum number of dispatched tool calls.
    #[must_use]
    pub fn new(max_calls: Option<usize>) -> Self {
        Self {
            max_calls,
            dispatched_calls: 0,
            refused_calls: 0,
        }
    }

    /// Configured maximum number of dispatched tool calls, or `None` when unbounded.
    #[must_use]
    pub fn max_calls(&self) -> Option<usize> {
        self.max_calls
    }

    /// Number of nested tool calls actually dispatched within the configured limit.
    #[must_use]
    pub fn dispatched_calls(&self) -> usize {
        self.dispatched_calls
    }

    /// Number of nested tool calls refused because the budget was already exhausted.
    #[must_use]
    pub fn refused_calls(&self) -> usize {
        self.refused_calls
    }

    /// Remaining nested tool calls available before refusal, or `None` when unbounded.
    #[must_use]
    pub fn remaining_calls(&self) -> Option<usize> {
        self.max_calls
            .map(|limit| limit.saturating_sub(self.dispatched_calls))
    }

    /// Returns `true` when at least one nested tool call was refused by the limit.
    #[must_use]
    pub fn has_refusals(&self) -> bool {
        self.refused_calls > 0
    }

    /// Consumes one slot from the budget before dispatching a nested tool call.
    ///
    /// When `max_calls` is reached, increments `refused_calls` without counting the
    /// attempt in `dispatched_calls` and returns [`ToolError::ExecutionFailed`].
    pub fn try_acquire(&mut self) -> Result<usize, ToolError> {
        if let Some(limit) = self.max_calls {
            if self.dispatched_calls >= limit {
                self.refused_calls = self.refused_calls.saturating_add(1);
                let unit = if limit == 1 { "call" } else { "calls" };
                return Err(ToolError::ExecutionFailed(format!(
                    "Tool call limit reached ({limit} max tool {unit} per execution)"
                )));
            }
        }
        self.dispatched_calls = self.dispatched_calls.saturating_add(1);
        Ok(self.dispatched_calls)
    }

    fn refusal_summary(&self) -> Option<(usize, String)> {
        let limit = self.max_calls.filter(|_| self.refused_calls > 0)?;
        let unit = if self.refused_calls == 1 {
            "tool call was"
        } else {
            "tool calls were"
        };
        let warning = format!(
            "Incomplete batch: {} {unit} refused after reaching the limit of {limit} ({} dispatched). The script may have swallowed the refusal error; verify skipped work.",
            self.refused_calls, self.dispatched_calls
        );
        Some((limit, warning))
    }

    /// Builds an explicit incomplete-batch warning when one or more calls were refused.
    #[must_use]
    pub fn incomplete_batch_warning(&self) -> Option<String> {
        self.refusal_summary().map(|(_, warning)| warning)
    }

    pub(super) fn decorate_error(&self, mut error: ToolError) -> ToolError {
        if let Some(warning) = self.incomplete_batch_warning() {
            let message = match &mut error {
                ToolError::ExecutionFailed(message)
                | ToolError::InvalidParams(message)
                | ToolError::NotFound(message)
                | ToolError::Timeout(message)
                | ToolError::SchemaViolation(message) => message,
            };
            message.push('\n');
            message.push_str(&warning);
        }
        error
    }

    fn insert_refusal_fields(&self, obj: &mut Map<String, Value>, limit: usize, warning: String) {
        obj.insert("tool_call_limit_refused".into(), Value::Bool(true));
        obj.insert("incomplete_batch_warning".into(), Value::String(warning));
        obj.insert("tool_calls_dispatched".into(), json!(self.dispatched_calls));
        obj.insert("tool_calls_refused".into(), json!(self.refused_calls));
        obj.insert("tool_call_limit".into(), json!(limit));
    }

    /// Surfaces any recorded tool-call limit refusals in the outer `execute_code` output.
    ///
    /// Returns `raw_output` unchanged when no calls were refused. When refusals were
    /// recorded, injects `tool_call_limit_refused`, `incomplete_batch_warning`, and
    /// exact dispatch/refusal counts into the JSON object (or wraps non-object output
    /// under `"output"`).
    #[must_use]
    pub fn decorate_output(&self, raw_output: String) -> String {
        let Some((limit, warning)) = self.refusal_summary() else {
            return raw_output;
        };
        let mut obj = match serde_json::from_str::<Value>(&raw_output) {
            Ok(Value::Object(map)) => map,
            _ => Map::from_iter([("output".to_string(), Value::String(raw_output))]),
        };
        self.insert_refusal_fields(&mut obj, limit, warning);
        Value::Object(obj).to_string()
    }
}

/// Parses and validates the optional `timeout` JSON parameter.
///
/// Omitted or `null` values defer to the backend's configured default timeout.
/// Zero, negative, fractional, or non-numeric values fail closed with
/// [`ToolError::InvalidParams`].
pub(crate) fn parse_timeout_param(value: Option<&Value>) -> Result<Option<u64>, ToolError> {
    let Some(raw) = value.filter(|val| !val.is_null()) else {
        return Ok(None);
    };
    match raw.as_u64() {
        Some(secs) if secs > 0 => Ok(Some(secs)),
        _ => Err(ToolError::InvalidParams(INVALID_TIMEOUT_MSG.into())),
    }
}

/// Resolves the effective timeout deadline for an execution.
///
/// An explicit `Some(0)` fails closed with [`ToolError::InvalidParams`]. When
/// `explicit` is `None`, a configured `default_secs == 0` disables the deadline
/// (`Ok(None)`) rather than passing a zero duration to `tokio::time::timeout`.
pub(crate) fn resolve_effective_timeout(
    explicit: Option<u64>,
    default_secs: u64,
) -> Result<Option<u64>, ToolError> {
    match explicit {
        Some(0) => Err(ToolError::InvalidParams(INVALID_TIMEOUT_MSG.into())),
        Some(secs) => Ok(Some(secs)),
        None if default_secs == 0 => Ok(None),
        None => Ok(Some(default_secs)),
    }
}

/// Builds the JSON Schema definition for the `timeout` parameter from the backend's default.
pub(crate) fn timeout_param_schema(default_timeout_secs: u64) -> Value {
    if default_timeout_secs > 0 {
        json!({
            "type": "integer",
            "minimum": 1,
            "description": format!(
                "Execution timeout in seconds (default: {default_timeout_secs})"
            ),
            "default": default_timeout_secs
        })
    } else {
        json!({
            "type": "integer",
            "minimum": 1,
            "description": "Optional positive execution timeout in seconds (no default timeout)"
        })
    }
}

/// Builds the dynamic `execute_code` tool description reflecting configured limits.
pub(crate) fn format_tool_description(
    default_timeout_secs: u64,
    max_tool_calls: Option<usize>,
) -> String {
    let mut limits = Vec::with_capacity(2);
    if default_timeout_secs > 0 {
        limits.push(format!("default timeout {default_timeout_secs}s"));
    } else {
        limits.push("no default timeout".to_string());
    }
    if let Some(max_calls) = max_tool_calls {
        let unit = if max_calls == 1 { "call" } else { "calls" };
        limits.push(format!("max {max_calls} tool {unit} per execution"));
    }
    format!(
        "Execute code in a sandboxed environment. Supports JavaScript, TypeScript, and shell snippets; Python execution is disabled in Reformed Agent's Rust-only runtime. Limits: {}.",
        limits.join(", ")
    )
}
