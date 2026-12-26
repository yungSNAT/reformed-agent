// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Tool wiring shared by every host that runs agent turns: the bridge from
//! the tool registry to the agent's registry, and the terminal's approval
//! binding.

use std::collections::HashSet;
use std::sync::Arc;

use hermes_agent::agent_loop::ToolRegistry as AgentToolRegistry;
use hermes_core::{TerminalBackend, ToolSchema};
use hermes_tools::gateway_approval::GatewayApprovalBinding;
use hermes_tools::register_builtins::command_tool_handlers;
use hermes_tools::{ToolOverrides, ToolRegistry};
use serde_json::Value;

/// The agent's registry over every tool in `tools`, dispatching each tool
/// named in `overrides` to that handler; see [`ToolRegistry::dispatch_with`].
pub fn bridge_tool_registry_with(
    tools: &ToolRegistry,
    overrides: ToolOverrides,
) -> AgentToolRegistry {
    let tools_clone = tools.clone();
    let overrides = Arc::new(overrides);
    bridge_schemas_from_defs(tools, tools.get_definitions(), move |name, params| {
        Ok(tools_clone.dispatch_with(name, params, &overrides))
    })
}

/// The agent's tools for a session: those in `offered`, the list planned for
/// the model, with `overrides`. A run given no list of its own (a sub-agent
/// with its own toolset, the background review) then reaches no tool the
/// session hides.
pub fn bridge_offered_tools_with(
    tools: &ToolRegistry,
    offered: &[ToolSchema],
    overrides: ToolOverrides,
) -> AgentToolRegistry {
    let tools_clone = tools.clone();
    let overrides = Arc::new(overrides);
    bridge_offered_schemas(tools, offered, move |name, params| {
        Ok(tools_clone.dispatch_with(name, params, &overrides))
    })
}

/// The agent's registry over the tools in `offered` that are registered and
/// available in `tools`, each call going to `dispatch`. No other tool's
/// availability check runs.
pub fn bridge_offered_schemas(
    tools: &ToolRegistry,
    offered: &[ToolSchema],
    dispatch: impl Fn(&str, Value) -> Result<String, hermes_core::ToolError>
        + Clone
        + Send
        + Sync
        + 'static,
) -> AgentToolRegistry {
    let wanted: HashSet<String> = offered.iter().map(|schema| schema.name.clone()).collect();
    bridge_schemas_from_defs(tools, tools.get_definitions_for_names(&wanted), dispatch)
}

fn bridge_schemas_from_defs(
    tools: &ToolRegistry,
    defs: Vec<ToolSchema>,
    dispatch: impl Fn(&str, Value) -> Result<String, hermes_core::ToolError>
        + Clone
        + Send
        + Sync
        + 'static,
) -> AgentToolRegistry {
    let mut agent_registry = AgentToolRegistry::new();
    // In gateway mode MCP server tools are reached only through the gateway,
    // which holds each call to the session's MCP scope.
    let gateway = hermes_tools::mcp_gateway::is_mcp_gateway_registered(tools);
    for schema in defs {
        if gateway && hermes_tools::mcp_gateway::is_mcp_server_tool(tools, &schema.name) {
            continue;
        }
        let name = schema.name.clone();
        let dispatch = dispatch.clone();
        agent_registry.register(
            name.clone(),
            schema,
            Arc::new(move |params: Value| dispatch(&name, params)),
        );
    }
    agent_registry
}

/// Puts in `overrides` the `terminal` and `process` tools on `backend`. For text
/// needing confirmation, each asks the user `binding` names instead of refusing it.
pub fn bind_terminal_approval(
    overrides: &mut ToolOverrides,
    backend: Arc<dyn TerminalBackend>,
    binding: GatewayApprovalBinding,
) {
    for (name, handler) in command_tool_handlers(backend, Some(binding)) {
        overrides.insert(name.to_string(), handler);
    }
}

#[cfg(test)]
#[path = "tool_wiring_tests.rs"]
mod tests;
