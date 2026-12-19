//! Delegation tool: spawn sub-agents with isolated contexts

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Maximum UTF-8 byte length allowed for delegation route standing instructions.
pub const MAX_ROUTE_INSTRUCTIONS_BYTES: usize = 8 * 1024;
/// Maximum number of entries allowed in a delegation route toolset cap.
pub const MAX_ROUTE_TOOLSETS: usize = 64;
/// Maximum ASCII byte length allowed for a single toolset name in a route cap.
pub const MAX_ROUTE_TOOLSET_NAME_LEN: usize = 64;

/// Standing persona addendum and narrowing toolset cap for a delegated route.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegationRoutePersona {
    /// Optional standing system-prompt addendum injected for the routed child.
    pub instructions: Option<String>,
    /// Optional narrowing toolset cap intersected with parent-enabled toolsets.
    pub toolsets: Option<Vec<String>>,
}

/// Execution role assigned to a delegated child agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildRole {
    /// Child cannot delegate further.
    Leaf,
    /// Child may delegate further while depth budget remains.
    Orchestrator,
}

impl ChildRole {
    /// Returns the canonical lowercase string label for this role.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Leaf => "leaf",
            Self::Orchestrator => "orchestrator",
        }
    }
}

/// Per-task error returned when a route toolset cap leaves no usable tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteCapError {
    pub message: String,
}

impl fmt::Display for RouteCapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RouteCapError {}

/// Returns `true` when `name` refers to an inherited MCP toolset (`mcp-*` or `mcp_*`).
pub fn is_inherited_mcp_toolset(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with("mcp-") || lower.starts_with("mcp_")
}

/// Resolves whether a child spawned with `explicit_toolsets` acts as a leaf or orchestrator.
///
/// An explicit toolset list omitting `"delegation"` forces [`ChildRole::Leaf`], keeping
/// capped leaves non-orchestrating across continuations when callers pass
/// `toolsets.or(route_toolsets)`.
pub fn resolve_child_role(
    explicit_toolsets: Option<&[String]>,
    orchestrator_enabled: bool,
    child_depth: u32,
    max_spawn: u32,
) -> ChildRole {
    if !orchestrator_enabled || child_depth >= max_spawn {
        return ChildRole::Leaf;
    }
    if let Some(list) = explicit_toolsets {
        let has_delegation = list.iter().any(|entry| entry.trim() == "delegation");
        if !has_delegation {
            return ChildRole::Leaf;
        }
    }
    ChildRole::Orchestrator
}

fn validate_route_instructions(raw: Option<&Value>) -> Result<Option<String>, ToolError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let text = value
        .as_str()
        .ok_or_else(|| ToolError::InvalidParams("Route 'instructions' must be a string".into()))?;
    if text
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
    {
        return Err(ToolError::InvalidParams(
            "Route 'instructions' contains disallowed control characters".into(),
        ));
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_ROUTE_INSTRUCTIONS_BYTES {
        return Err(ToolError::InvalidParams(format!(
            "Route 'instructions' exceeds maximum size of {MAX_ROUTE_INSTRUCTIONS_BYTES} bytes"
        )));
    }
    Ok(Some(trimmed.to_string()))
}

fn validate_toolset_name(value: &Value) -> Result<String, ToolError> {
    let raw = value.as_str().ok_or_else(|| {
        ToolError::InvalidParams("Route 'toolsets' entries must be strings".into())
    })?;
    let name = raw.trim();
    if name.is_empty()
        || name.len() > MAX_ROUTE_TOOLSET_NAME_LEN
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ToolError::InvalidParams(format!(
            "Invalid route toolset name: '{name}'"
        )));
    }
    Ok(name.to_string())
}

fn normalize_toolset_list(items: &[Value]) -> Result<Vec<String>, ToolError> {
    let mut normalized = Vec::with_capacity(items.len());
    for item in items {
        let name = validate_toolset_name(item)?;
        if !normalized.contains(&name) {
            normalized.push(name);
        }
    }
    Ok(normalized)
}

fn validate_route_toolsets(raw: Option<&Value>) -> Result<Option<Vec<String>>, ToolError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let items = value.as_array().ok_or_else(|| {
        ToolError::InvalidParams("Route 'toolsets' must be an array of strings".into())
    })?;
    if items.is_empty() {
        return Err(ToolError::InvalidParams(
            "Route 'toolsets' must not be empty".into(),
        ));
    }
    if items.len() > MAX_ROUTE_TOOLSETS {
        return Err(ToolError::InvalidParams(format!(
            "Route 'toolsets' exceeds maximum count of {MAX_ROUTE_TOOLSETS}"
        )));
    }
    normalize_toolset_list(items).map(Some)
}

/// Validates optional route persona fields for a single delegated task.
pub fn validate_route_persona(
    raw_instructions: Option<&Value>,
    raw_toolsets: Option<&Value>,
) -> Result<DelegationRoutePersona, ToolError> {
    Ok(DelegationRoutePersona {
        instructions: validate_route_instructions(raw_instructions)?,
        toolsets: validate_route_toolsets(raw_toolsets)?,
    })
}

/// Evaluates a route narrowing cap using the caller's real tool selector.
///
/// Inherited MCP toolsets (`mcp-*` / `mcp_*`) are strictly excluded from satisfying
/// the route cap on both input and output.
pub fn evaluate_route_cap<F>(
    parent_enabled: &[String],
    parent_disabled: &[String],
    cap: &[String],
    child_role: ChildRole,
    selector: F,
) -> Result<Vec<String>, RouteCapError>
where
    F: Fn(&[String], &[String], ChildRole) -> Vec<String>,
{
    let effective_enabled: Vec<String> = cap
        .iter()
        .map(|s| s.trim())
        .filter(|name| !name.is_empty() && !is_inherited_mcp_toolset(name))
        .filter(|name| parent_enabled.iter().any(|p| p.trim() == *name))
        .map(str::to_string)
        .collect();
    if effective_enabled.is_empty() {
        return Err(RouteCapError {
            message: "Route toolset cap leaves no non-MCP enabled toolsets".into(),
        });
    }
    let selected: Vec<String> = selector(&effective_enabled, parent_disabled, child_role)
        .into_iter()
        .filter(|name| !is_inherited_mcp_toolset(name))
        .collect();
    if selected.is_empty() {
        return Err(RouteCapError {
            message: "Route toolset cap resolves to zero selectable tools".into(),
        });
    }
    Ok(selected)
}

// ---------------------------------------------------------------------------
// DelegationBackend trait
// ---------------------------------------------------------------------------

/// Parameter bundle for routed task delegation (`DelegationBackend::delegate_with_route`).
#[derive(Debug, Clone, Copy)]
pub struct DelegateRequest<'a> {
    pub task: &'a str,
    pub context: Option<&'a str>,
    pub toolset: Option<&'a str>,
    pub model: Option<&'a str>,
    pub child_depth: Option<u32>,
    pub max_depth: Option<u32>,
    pub parent_budget_remaining_usd: Option<f64>,
    pub background: Option<bool>,
    pub route_persona: Option<&'a DelegationRoutePersona>,
    pub child_role: ChildRole,
}

/// Backend for task delegation operations.
#[async_trait]
pub trait DelegationBackend: Send + Sync {
    /// Delegate a task to a sub-agent.
    // One argument per field of the `delegate_task` tool schema; a request struct would be
    // a redesign of the backend contract, not a lint fix.
    #[allow(clippy::too_many_arguments)]
    async fn delegate(
        &self,
        task: &str,
        context: Option<&str>,
        toolset: Option<&str>,
        model: Option<&str>,
        child_depth: Option<u32>,
        max_depth: Option<u32>,
        parent_budget_remaining_usd: Option<f64>,
        background: Option<bool>,
    ) -> Result<String, ToolError>;

    /// Delegate a task with an optional validated route persona and resolved child role.
    async fn delegate_with_route(&self, req: &DelegateRequest<'_>) -> Result<String, ToolError>;
}

// ---------------------------------------------------------------------------
// DelegateTaskHandler
// ---------------------------------------------------------------------------

/// Tool for delegating tasks to sub-agents.
pub struct DelegateTaskHandler {
    backend: Arc<dyn DelegationBackend>,
}

impl DelegateTaskHandler {
    pub fn new(backend: Arc<dyn DelegationBackend>) -> Self {
        Self { backend }
    }
}

struct ParsedDelegateParams<'a> {
    task: &'a str,
    context: Option<&'a str>,
    toolset: Option<&'a str>,
    model: Option<&'a str>,
    child_depth: Option<u32>,
    max_depth: Option<u32>,
    parent_budget_remaining_usd: Option<f64>,
    background: Option<bool>,
}

fn parse_delegate_params(params: &Value) -> Result<ParsedDelegateParams<'_>, ToolError> {
    let task = params
        .get("task")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ToolError::InvalidParams("Missing 'task' parameter".into()))?;
    Ok(ParsedDelegateParams {
        task,
        context: params.get("context").and_then(|v| v.as_str()),
        toolset: params.get("toolset").and_then(|v| v.as_str()),
        model: params.get("model").and_then(|v| v.as_str()),
        child_depth: params
            .get("child_depth")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        max_depth: params
            .get("max_depth")
            .and_then(|v| v.as_u64())
            .and_then(|v| u32::try_from(v).ok()),
        parent_budget_remaining_usd: params
            .get("parent_budget_remaining_usd")
            .and_then(|v| v.as_f64()),
        background: params.get("background").and_then(|v| v.as_bool()),
    })
}

fn parse_optional_route_persona(
    params: &Value,
) -> Result<Option<DelegationRoutePersona>, ToolError> {
    let raw_instructions = params.get("route_instructions");
    let raw_toolsets = params.get("route_toolsets");
    let has_route_input = raw_instructions.is_some_and(|v| !v.is_null())
        || raw_toolsets.is_some_and(|v| !v.is_null());
    if !has_route_input {
        return Ok(None);
    }
    validate_route_persona(raw_instructions, raw_toolsets).map(Some)
}

#[async_trait]
impl ToolHandler for DelegateTaskHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let parsed = parse_delegate_params(&params)?;
        let route_persona = parse_optional_route_persona(&params)?;
        if let Some(persona) = route_persona.as_ref() {
            let child_role = resolve_child_role(
                persona.toolsets.as_deref(),
                true,
                parsed.child_depth.unwrap_or(1),
                parsed.max_depth.unwrap_or(4),
            );
            return self
                .backend
                .delegate_with_route(&DelegateRequest {
                    task: parsed.task,
                    context: parsed.context,
                    toolset: parsed.toolset,
                    model: parsed.model,
                    child_depth: parsed.child_depth,
                    max_depth: parsed.max_depth,
                    parent_budget_remaining_usd: parsed.parent_budget_remaining_usd,
                    background: parsed.background,
                    route_persona: Some(persona),
                    child_role,
                })
                .await;
        }
        self.backend
            .delegate(
                parsed.task,
                parsed.context,
                parsed.toolset,
                parsed.model,
                parsed.child_depth,
                parsed.max_depth,
                parsed.parent_budget_remaining_usd,
                parsed.background,
            )
            .await
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "task".into(),
            json!({
                "type": "string",
                "description": "The task description for the sub-agent"
            }),
        );
        props.insert(
            "context".into(),
            json!({
                "type": "string",
                "description": "Additional context or instructions for the sub-agent"
            }),
        );
        props.insert(
            "model".into(),
            json!({
                "type": "string",
                "description": "Model to use for the sub-agent (default: same as parent)"
            }),
        );
        props.insert(
            "child_depth".into(),
            json!({
                "type": "integer",
                "description": "Current child-agent depth (injected by orchestration layer)"
            }),
        );
        props.insert(
            "max_depth".into(),
            json!({
                "type": "integer",
                "description": "Maximum delegation depth allowed for this request"
            }),
        );
        props.insert(
            "parent_budget_remaining_usd".into(),
            json!({
                "type": "number",
                "description": "Remaining parent budget in USD to propagate to child orchestration"
            }),
        );
        props.insert(
            "background".into(),
            json!({
                "type": "boolean",
                "description": "Run the delegated sub-agent asynchronously and return a handle immediately (default: false)"
            }),
        );

        tool_schema(
            "delegate_task",
            "Delegate a task to a sub-agent with an isolated context. Sub-agents inherit the current session's enabled parent tools.",
            JsonSchema::object(props, vec!["task".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SignalDelegationBackend;

    #[tokio::test]
    async fn test_delegate_task_schema() {
        let handler = DelegateTaskHandler::new(Arc::new(SignalDelegationBackend::default()));
        assert_eq!(handler.schema().name, "delegate_task");
        let rendered = serde_json::to_string(&handler.schema()).expect("schema json");
        assert!(rendered.contains("inherit"));
        assert!(rendered.contains("current session"));
        assert!(rendered.contains("enabled parent tools"));
        assert!(!rendered.contains("\"toolset\""));
        assert!(rendered.contains("background"));
    }

    #[tokio::test]
    async fn test_delegate_task_serializes_a_background_request() {
        let backend = SignalDelegationBackend::new().with_parent_budget(1.25);
        let handler = DelegateTaskHandler::new(Arc::new(backend));
        let result = handler
            .execute(json!({
                "task": "Summarise the example inventory",
                "context": "Use the fixture list",
                "model": "fixture-model",
                "background": true,
            }))
            .await
            .unwrap();
        let request: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(request["type"], "delegation_request");
        assert_eq!(request["task"], "Summarise the example inventory");
        assert_eq!(request["context"], "Use the fixture list");
        assert_eq!(request["model"], "fixture-model");
        assert_eq!(request["background"], true);
        assert_eq!(request["status"], "background_pending");
        assert_eq!(request["child_depth"], 1);
        assert_eq!(request["max_depth"], 4);
        assert_eq!(request["parent_budget_remaining_usd"], 1.25);
    }

    #[tokio::test]
    async fn test_delegate_task_requires_a_task() {
        let handler = DelegateTaskHandler::new(Arc::new(SignalDelegationBackend::default()));
        let result = handler.execute(json!({"model": "fixture-model"})).await;
        assert!(matches!(
            result,
            Err(ToolError::InvalidParams(message)) if message == "Missing 'task' parameter"
        ));
    }

    #[tokio::test]
    async fn test_delegate_task_forwards_optional_numeric_and_toolset_fields() {
        let handler = DelegateTaskHandler::new(Arc::new(SignalDelegationBackend::default()));
        let result = handler
            .execute(json!({
                "task": "Check depth",
                "toolset": "core",
                "child_depth": 2,
                "max_depth": 5,
                "parent_budget_remaining_usd": 0.75,
            }))
            .await
            .unwrap();
        let request: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(request["child_depth"], 2);
        assert_eq!(request["max_depth"], 5);
        assert_eq!(request["parent_budget_remaining_usd"], 0.75);
    }
}
