// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The `mcp` gateway tool (`mcp_tool_mode: gateway`).
//!
//! The model sees this one tool in place of every MCP server's tools: it
//! searches them (compact index or lossless full entries), inspects specific
//! tools losslessly, then calls one by its registered name. The tool list sent
//! to the provider stays constant however many servers connect, fail or change
//! their tools, so the provider's prompt cache keeps hitting.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use hermes_core::{JsonSchema, ToolError, ToolHandler, ToolSchema};
use serde_json::{json, Value};

use crate::registry::{ToolRegistry, WeakToolRegistry};

/// The gateway's tool name. MCP server tools are `mcp_<server>_<tool>`.
pub const MCP_GATEWAY_TOOL: &str = "mcp";
/// The gateway's toolset. MCP server toolsets are `mcp-<server>`.
pub const MCP_GATEWAY_TOOLSET: &str = "mcp";

const DEFAULT_LIMIT: usize = 10;
const MAX_LIMIT: usize = 50;
const MAX_INSPECT: usize = 10;
/// Preview length used only in `detail: "index"` cards; `truncated: true`
/// tells the caller to inspect the complete description and input schema.
const INDEX_SUMMARY_CHARS: usize = 160;

/// The MCP tool names the gateway may search, inspect and call now.
pub type McpGatewayScope = Arc<dyn Fn(&ToolRegistry) -> HashSet<String> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchDetail {
    Auto,
    Full,
    Index,
}

/// Whether `name` is a tool an MCP server supplied (toolset `mcp-<server>`).
pub fn is_mcp_server_tool(registry: &ToolRegistry, name: &str) -> bool {
    registry
        .get_tool(name)
        .is_some_and(|tool| tool.toolset.starts_with("mcp-"))
}

/// Whether the session runs in gateway mode.
pub fn is_mcp_gateway_registered(registry: &ToolRegistry) -> bool {
    registry
        .get_tool(MCP_GATEWAY_TOOL)
        .is_some_and(|tool| tool.toolset == MCP_GATEWAY_TOOLSET)
}

/// Register the gateway in `registry`. `servers` are the configured server
/// names, named in its description; `scope` decides what it can reach.
pub fn register_mcp_gateway(registry: &ToolRegistry, servers: &[String], scope: McpGatewayScope) {
    let mut servers = servers.to_vec();
    servers.sort();
    let description = format!(
        "Search, inspect and call the tools of the MCP servers ({}). Call with action 'search' \
         (use detail 'index' for compact cards without schemas or 'full' for lossless \
         definitions), action 'inspect' to fetch full verbatim descriptions and input schemas \
         for specific tool names, then action 'call' with the tool's name and arguments.",
        servers.join(", ")
    );
    let parameters: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": {
            "action": {"type": "string", "enum": ["search", "inspect", "call"]},
            "query": {
                "type": "string",
                "description": "search: words matching tool names, parameter names or descriptions"
            },
            "limit": {
                "type": "integer",
                "description": "search: max tools to return (default 10, at most 50)"
            },
            "detail": {
                "type": "string",
                "enum": ["full", "index"],
                "description": "search: 'full' (lossless) or 'index' (compact). Defaults to full unless too large. Use inspect for complete definitions."
            },
            "tool": {
                "type": "string",
                "description": "inspect or call: the tool name a search returned"
            },
            "tools": {
                "type": "array",
                "items": {"type": "string"},
                "description": "inspect: up to 10 tool names for lossless definitions and schemas"
            },
            "arguments": {
                "type": "object",
                "description": "call: arguments matching the tool's input schema"
            }
        },
        "required": ["action"]
    }))
    .expect("gateway schema");
    let schema = ToolSchema::new(MCP_GATEWAY_TOOL, description, parameters);
    register_handler(registry, schema, scope);
}

/// Give the registered gateway a new scope, as after a config change. Its
/// schema stays, so the tool list stays byte-identical. False when no
/// gateway is registered.
pub fn rescope_mcp_gateway(registry: &ToolRegistry, scope: McpGatewayScope) -> bool {
    let schema = is_mcp_gateway_registered(registry).then(|| {
        registry
            .get_definitions()
            .into_iter()
            .find(|schema| schema.name == MCP_GATEWAY_TOOL)
    });
    match schema.flatten() {
        Some(schema) => {
            register_handler(registry, schema, scope);
            true
        }
        None => false,
    }
}

/// Build an MCP gateway handler for `registry` enforcing `scope`, without
/// mutating the registered gateway entry. Used so cron bridges can scope `"mcp"`
/// to the cron platform without disturbing the interactive CLI gateway.
pub fn scoped_mcp_gateway_handler(
    registry: &ToolRegistry,
    scope: McpGatewayScope,
) -> Option<Arc<dyn ToolHandler>> {
    if !is_mcp_gateway_registered(registry) {
        return None;
    }
    let schema = registry
        .get_definitions_for_names(&HashSet::from([MCP_GATEWAY_TOOL.to_string()]))
        .pop()?;
    Some(Arc::new(McpGateway {
        registry: registry.downgrade(),
        scope,
        schema,
    }))
}

fn register_handler(registry: &ToolRegistry, schema: ToolSchema, scope: McpGatewayScope) {
    let description = schema.description.clone();
    let handler: Arc<dyn ToolHandler> = Arc::new(McpGateway {
        registry: registry.downgrade(),
        scope,
        schema: schema.clone(),
    });
    // Replaced in place, with no deregister, so no call finds it missing.
    registry.set_passthrough_handler(&handler);
    registry.register(
        MCP_GATEWAY_TOOL,
        MCP_GATEWAY_TOOLSET,
        schema,
        handler,
        Arc::new(|| true),
        Vec::new(),
        true,
        description,
        "mcp",
        // The inner tool's own limit applies; a second cut here would hide
        // how much the first one removed.
        Some(usize::MAX),
    );
}

struct McpGateway {
    // Weak: the registry holds this handler, and a strong handle would keep
    // the registry, its MCP clients and their server processes alive.
    registry: WeakToolRegistry,
    scope: McpGatewayScope,
    schema: ToolSchema,
}

#[async_trait]
impl ToolHandler for McpGateway {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let registry = self.registry.upgrade_for_call()?;
        let scope = (self.scope)(&registry);
        match params.get("action").and_then(Value::as_str) {
            Some("search") => {
                let query = params.get("query").and_then(Value::as_str).unwrap_or("");
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map_or(DEFAULT_LIMIT, |n| (n as usize).clamp(1, MAX_LIMIT));
                let detail = parse_search_detail(params.get("detail"))?;
                registry.with_scoped_definitions(&scope, |schemas, max_bytes| {
                    search(schemas, query, limit, detail, max_bytes)
                })
            }
            Some("inspect") => {
                let requested = parse_inspect_names(&params)?;
                registry.with_scoped_definitions(&scope, |schemas, max_bytes| {
                    inspect(schemas, &requested, max_bytes)
                })
            }
            Some("call") => execute_call(&registry, &scope, &params).await,
            _ => Err(ToolError::InvalidParams(
                "action must be 'search', 'inspect' or 'call'".to_string(),
            )),
        }
    }

    fn schema(&self) -> ToolSchema {
        self.schema.clone()
    }
}

async fn execute_call(
    registry: &ToolRegistry,
    scope: &HashSet<String>,
    params: &Value,
) -> Result<String, ToolError> {
    let tool = params
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidParams("call needs 'tool'".to_string()))?;
    if !scope.contains(tool) {
        return Err(ToolError::NotFound(format!(
            "'{tool}' is not an MCP tool this session can call; use action 'search' to find one"
        )));
    }
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        // Some models send the arguments as a JSON string.
        Some(Value::String(raw)) => serde_json::from_str(raw).map_err(|e| {
            ToolError::InvalidParams(format!("'arguments' is not a JSON object: {e}"))
        })?,
        Some(other) => other.clone(),
    };
    // Through the registry, so the tool's own policy, secret
    // refusal, masking and size limit apply as to a direct call.
    Ok(registry.dispatch_async(tool, arguments).await)
}

fn parse_search_detail(raw: Option<&Value>) -> Result<SearchDetail, ToolError> {
    match raw {
        None | Some(Value::Null) => Ok(SearchDetail::Auto),
        Some(Value::String(mode)) if mode == "full" => Ok(SearchDetail::Full),
        Some(Value::String(mode)) if mode == "index" => Ok(SearchDetail::Index),
        _ => Err(ToolError::InvalidParams(
            "detail must be 'full' or 'index'".to_string(),
        )),
    }
}

fn parse_inspect_names(params: &Value) -> Result<Vec<String>, ToolError> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    if let Some(single) = params.get("tool").filter(|v| !v.is_null()) {
        let name = single
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ToolError::InvalidParams("'tool' must be a non-empty string".into()))?;
        if seen.insert(name.to_string()) {
            names.push(name.to_string());
        }
    }
    if let Some(list) = params.get("tools").filter(|v| !v.is_null()) {
        let arr = list.as_array().ok_or_else(|| {
            ToolError::InvalidParams("'tools' must be an array of strings".into())
        })?;
        for item in arr {
            let name = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::InvalidParams("'tools' entries must be non-empty strings".into())
                })?;
            if seen.insert(name.to_string()) {
                names.push(name.to_string());
            }
        }
    }
    if names.is_empty() {
        return Err(ToolError::InvalidParams(
            "inspect needs 'tool' or a non-empty 'tools' array".to_string(),
        ));
    }
    if names.len() > MAX_INSPECT {
        return Err(ToolError::InvalidParams(format!(
            "inspect accepts at most {MAX_INSPECT} tool names"
        )));
    }
    Ok(names)
}

/// Keep registered identifiers whole. For near misses search by server and
/// tool words, without treating the shared prefix as a match.
pub fn query_tokens(query: &str, registered: impl Fn(&str) -> bool) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut tokens = Vec::new();
    for raw in query.split(|c: char| !c.is_alphanumeric() && c != '_') {
        let lower = raw.to_lowercase();
        let suffix = lower.strip_prefix("mcp_");
        let qualified = suffix.is_some() && registered(&lower);
        let term = if qualified {
            &lower
        } else {
            suffix.unwrap_or(&lower)
        };
        for part in term.split(|c| !qualified && c == '_') {
            if !part.is_empty() && seen.insert(part.to_owned()) {
                tokens.push(part.to_owned());
            }
        }
    }
    if tokens.len() > 1 {
        tokens.retain(|t| t != "mcp");
    }
    // A digit can distinguish numbered tools in a free-text query. Once a
    // registered name is present, stray digits and initials add only noise.
    if tokens.iter().any(|t| t.len() > 1) {
        let named = tokens.iter().any(|t| t.starts_with("mcp_"));
        tokens.retain(|t| t.len() > 1 || (!named && t.as_bytes()[0].is_ascii_digit()));
    }
    tokens
}

/// Rank whole name components first. Substrings and schema details break ties.
pub fn search_score(schema: &ToolSchema, tokens: &[String]) -> (usize, usize) {
    if tokens.is_empty() {
        return (0, 0);
    }
    let name = schema.name.to_lowercase();
    // An explicit identifier wins even when embedded in an instruction.
    if tokens.contains(&name) {
        return (usize::MAX, 0);
    }
    let description = schema.description.to_lowercase();
    let params: Vec<_> = schema
        .parameters
        .properties
        .iter()
        .flat_map(|map| map.keys())
        .map(|key| key.to_lowercase())
        .collect();
    let mut components = 0;
    let mut score = 0;
    for token in tokens {
        if name
            .split(|c: char| !c.is_alphanumeric())
            .any(|word| word == token)
        {
            components += 1;
        }
        let by_name = name.contains(token);
        let by_param = params.iter().any(|param| param.contains(token));
        score += usize::from(by_name) + usize::from(by_param) * 2;
        if !by_name && !by_param && description.contains(token) {
            score += 1;
        }
    }
    (components, score)
}

// Keep complete names only. A clipped name would point to a different argument.
fn preview_names<'a>(names: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut available = 224usize;
    names
        .take_while(|name| {
            if let Some(left) = available.checked_sub(name.len() + 3) {
                available = left;
                true
            } else {
                false
            }
        })
        .collect()
}

fn index_card(schema: &ToolSchema) -> Value {
    let mut chars = schema.description.chars();
    let summary: String = chars.by_ref().take(INDEX_SUMMARY_CHARS).collect();
    let mut keys: Vec<_> = schema
        .parameters
        .properties
        .iter()
        .flat_map(|map| map.keys())
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    let required = schema.parameters.required.as_deref().unwrap_or(&[]);
    let params = preview_names(keys.iter().copied());
    let needed = preview_names(required.iter().map(String::as_str));
    let omits_schema_details = schema.parameters != JsonSchema::new("object");
    let truncated = chars.next().is_some() || omits_schema_details;
    let schema_bytes = serialized_json_bytes(&schema.parameters);
    json!({
        "name": schema.name,
        "summary": summary,
        "truncated": truncated,
        "description_bytes": schema.description.len(),
        "schema_bytes": schema_bytes,
        "parameter_names": params,
        "required": needed,
    })
}

/// Count the encoded bytes without allocating a second copy of a schema.
/// An unencodable value cannot fit any finite budget.
pub fn serialized_json_bytes<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    let result = serde_json::to_writer(&mut count, value);
    let _ = std::io::Write::flush(&mut count);
    result.map_or(usize::MAX, |()| count.0)
}

fn encode_response(value: &impl serde::Serialize) -> Result<String, ToolError> {
    serde_json::to_string(value)
        .map_err(|err| ToolError::ExecutionFailed(format!("encoding MCP response: {err}")))
}

/// The tools in `scope` matching most of `query`'s tokens, then by name.
fn search(
    schemas: Vec<&ToolSchema>,
    query: &str,
    limit: usize,
    detail: SearchDetail,
    max_bytes: usize,
) -> Result<String, ToolError> {
    let tokens = query_tokens(query, |name| {
        schemas.iter().any(|s| s.name.eq_ignore_ascii_case(name))
    });
    let list_all = !query.chars().any(char::is_alphanumeric);
    let mut hits: Vec<_> = schemas
        .into_iter()
        .filter_map(|schema| {
            let score = search_score(schema, &tokens);
            (list_all || score != (0, 0)).then_some((score, schema))
        })
        .collect();
    hits.sort_unstable_by(|(a, x), (b, y)| b.cmp(a).then_with(|| x.name.cmp(&y.name)));
    let total = hits.len();
    hits.truncate(limit);

    if detail != SearchDetail::Index {
        #[derive(serde::Serialize)]
        struct Full<'a> {
            detail: &'static str,
            total: usize,
            tools: Vec<&'a ToolSchema>,
        }
        let full = Full {
            detail: "full",
            total,
            tools: hits.iter().map(|(_, schema)| *schema).collect(),
        };
        if detail == SearchDetail::Full {
            return encode_definitions(&full, full.tools.len() == 1, max_bytes);
        }
        if serialized_json_bytes(&full) <= max_bytes {
            return encode_response(&full);
        }
    }
    let mut index = format!(r#"{{"detail":"index","total":{total},"tools":["#);
    for (i, (_, schema)) in hits.into_iter().enumerate() {
        // Count separators and the closing brackets. Never split a JSON card.
        let available = max_bytes.saturating_sub(index.len() + usize::from(i > 0) + 2);
        let mut card = index_card(schema).to_string();
        if card.len() > available {
            if i > 0 {
                break;
            }
            // Preserve the first identifier so the caller can inspect the match.
            card = json!({"name": schema.name, "truncated": true}).to_string();
        }
        if i > 0 {
            index.push(',');
        }
        index.push_str(&card);
    }
    index.push_str("]}");
    if index.len() > max_bytes {
        return Err(ToolError::ExecutionFailed(
            "MCP index exceeds the result limit. Search with detail 'full'.".into(),
        ));
    }
    Ok(index)
}

// An explicit request for one tool must still be able to retrieve a wide schema.
fn encode_definitions(
    value: &impl serde::Serialize,
    single: bool,
    max_bytes: usize,
) -> Result<String, ToolError> {
    if !single && serialized_json_bytes(value) > max_bytes {
        return Err(ToolError::ExecutionFailed(
            "MCP definitions exceed the result limit. Request one tool at a time.".into(),
        ));
    }
    encode_response(value)
}

/// Fetch exact, untruncated descriptions and input schemas for specific in-scope tools.
fn inspect(
    schemas: Vec<&ToolSchema>,
    requested: &[String],
    max_bytes: usize,
) -> Result<String, ToolError> {
    #[derive(serde::Serialize)]
    struct Inspection<'a> {
        tools: Vec<&'a ToolSchema>,
        missing: Vec<&'a str>,
    }
    let by_name: HashMap<_, _> = schemas.into_iter().map(|s| (&s.name, s)).collect();
    let mut result = Inspection {
        tools: Vec::new(),
        missing: Vec::new(),
    };
    for name in requested {
        if let Some(schema) = by_name.get(name) {
            result.tools.push(schema);
        } else {
            result.missing.push(name);
        }
    }
    let single = result.tools.len() == 1 && result.missing.is_empty();
    encode_definitions(&result, single, max_bytes)
}

#[cfg(test)]
mod tests;
