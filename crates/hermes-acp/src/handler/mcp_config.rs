fn acp_mcp_servers_from_params(p: Option<&serde_json::Map<String, Value>>) -> Vec<McpServerConfig> {
    let Some(value) = p.and_then(|p| p.get("mcpServers").or_else(|| p.get("mcp_servers"))) else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        tracing::warn!("ACP mcp_servers parameter was not an array; ignoring");
        return Vec::new();
    };
    let workspace = p
        .and_then(|params| params.get("cwd"))
        .and_then(Value::as_str)
        .and_then(|cwd| crate::session::WorkspaceBoundary::bind("acp-mcp-params", cwd).ok());
    let mut seen_names = std::collections::HashSet::new();
    items
        .iter()
        .filter_map(parse_acp_mcp_server_item)
        .filter(|server| accept_session_mcp_server(server, &mut seen_names, workspace.as_ref()))
        .collect()
}

fn accept_session_mcp_server(
    server: &McpServerConfig,
    seen_names: &mut std::collections::HashSet<String>,
    workspace: Option<&crate::session::WorkspaceBoundary>,
) -> bool {
    let dedup_key = mcp_config_validation::sanitized_server_name_for_dedup(server);
    if !dedup_key.is_empty() && !seen_names.insert(dedup_key.clone()) {
        tracing::warn!("Ignoring duplicate ACP MCP server '{}'", dedup_key);
        return false;
    }
    if let Some(boundary) = workspace {
        if let Err(err) = mcp_config_validation::validate_stdio_workspace_binding(server, boundary)
        {
            tracing::warn!("Ignoring workspace-escaping ACP MCP server: {}", err);
            return false;
        }
    }
    true
}

fn parse_acp_mcp_server_item(item: &Value) -> Option<McpServerConfig> {
    // ACP's stdio server has no `type`; only http and sse name one.
    let mut item = item.clone();
    if let Some(server) = item.as_object_mut() {
        if !server.contains_key("type") {
            server.insert("type".to_string(), Value::from("stdio"));
        }
    }
    match serde_json::from_value::<McpServerConfig>(item) {
        Ok(server) => Some(server),
        Err(err) => {
            tracing::warn!("Ignoring invalid ACP MCP server entry: {}", err);
            None
        }
    }
}

fn acp_mcp_server_to_hermes_config(
    server: &McpServerConfig,
) -> Option<(String, HermesMcpServerConfig)> {
    match mcp_config_validation::validate_mcp_server_config(server, None) {
        Ok(config) => Some(config),
        Err(err) => {
            tracing::warn!("Ignoring invalid ACP MCP server config: {}", err);
            None
        }
    }
}

fn bearer_auth_from_headers(headers: &[EnvVar]) -> Option<Arc<BearerTokenAuth>> {
    mcp_config_validation::bearer_token_from_headers(headers)
        .map(|token| Arc::new(BearerTokenAuth::new(token)))
}

#[path = "mcp_config_validation.rs"]
mod mcp_config_validation;

pub use mcp_config_validation::{
    validate_mcp_server_config, validate_session_mcp_servers, McpConfigValidationError,
};

#[cfg(test)]
#[path = "mcp_config_tests.rs"]
mod mcp_config_tests;

fn expand_acp_enabled_toolsets(
    toolsets: impl IntoIterator<Item = String>,
    mcp_server_names: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut expanded = Vec::new();
    for name in toolsets {
        let name = name.trim();
        if !name.is_empty() && !expanded.iter().any(|existing| existing == name) {
            expanded.push(name.to_string());
        }
    }
    if expanded.is_empty() {
        expanded.push("hermes-acp".to_string());
    }
    for server_name in mcp_server_names {
        let safe = sanitize_mcp_name_component(server_name.trim());
        if safe.is_empty() {
            continue;
        }
        let toolset_name = format!("mcp-{safe}");
        if !expanded.iter().any(|existing| existing == &toolset_name) {
            expanded.push(toolset_name);
        }
    }
    expanded
}

// ---------------------------------------------------------------------------
// HermesAcpHandler
// ---------------------------------------------------------------------------

/// Full ACP handler wrapping Hermes agent capabilities.
pub struct HermesAcpHandler {
    pub session_manager: Arc<SessionManager>,
    pub event_sink: Arc<EventSink>,
    pub permission_store: Arc<PermissionStore>,
    tool_registry: Arc<ToolRegistry>,
    mcp_manager: Arc<AsyncMutex<McpManager>>,
    version: String,
    prompt_executor: Option<Arc<dyn AcpPromptExecutor>>,
    auth_provider_resolver: Arc<dyn Fn() -> Option<String> + Send + Sync>,
}
