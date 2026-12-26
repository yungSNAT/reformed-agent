// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Lossless MCP tool selection for direct tool-list planning.
//!
//! Instead of truncating tool descriptions or schemas (which drops trailing
//! guidance suffixes and fails to shrink large JSON schemas), this selector
//! chooses which in-scope MCP tools are emitted whilst preserving every
//! selected `ToolSchema` byte-for-byte. Built-in tools and underlying
//! `ToolRegistry` entries are never altered.

use std::collections::HashSet;
use std::sync::Arc;

use hermes_config::GatewayConfig;
use hermes_core::ToolSchema;
use hermes_tools::mcp_gateway::{
    is_mcp_gateway_registered, is_mcp_server_tool, query_tokens, search_score,
    serialized_json_bytes,
};
use hermes_tools::ToolRegistry;

use crate::resolve_platform_tool_schemas;

/// Narrow direct MCP tools only for a query with an explicit budget.
#[must_use]
pub fn resolve_query_tool_schemas(
    config: &GatewayConfig,
    registry: &Arc<ToolRegistry>,
    query: Option<&str>,
) -> Vec<ToolSchema> {
    let resolved = resolve_platform_tool_schemas(config, "cli", registry);
    let tools = &config.tools_config;
    let max_tools = tools.mcp_query_max_tools;
    let max_bytes = tools.mcp_query_max_bytes;
    let Some(query) = query.filter(|_| max_tools.is_some() || max_bytes.is_some()) else {
        return resolved;
    };
    if is_mcp_gateway_registered(registry) {
        return resolved;
    }

    // Resolve the platform and disabled lists before applying any pins.
    let pins: HashSet<_> = tools.enabled.iter().map(|name| name.trim()).collect();
    let (mut builtins, candidates): (Vec<_>, Vec<_>) = resolved
        .into_iter()
        .partition(|schema| !is_mcp_server_tool(registry, &schema.name));
    builtins.extend(pick_lossless_mcp_tools(
        candidates, query, &pins, max_tools, max_bytes,
    ));
    builtins.sort_by(|a, b| a.name.cmp(&b.name));
    builtins
}

fn pick_lossless_mcp_tools(
    candidates: Vec<ToolSchema>,
    query: &str,
    pins: &HashSet<&str>,
    max_tools: Option<usize>,
    max_bytes: Option<usize>,
) -> Vec<ToolSchema> {
    let (mut selected, unpinned): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|schema| pins.contains(schema.name.as_str()));
    let tokens = query_tokens(query, |name| {
        selected
            .iter()
            .chain(&unpinned)
            .any(|s| s.name.eq_ignore_ascii_case(name))
    });
    let list_all = !query.chars().any(char::is_alphanumeric);
    let mut ranked: Vec<_> = unpinned
        .into_iter()
        .filter_map(|schema| {
            let score = search_score(&schema, &tokens);
            (list_all || score != (0, 0)).then_some((score, schema))
        })
        .collect();
    ranked.sort_by(|(a, x), (b, y)| b.cmp(a).then_with(|| x.name.cmp(&y.name)));

    let pin_satisfies_floor = selected
        .iter()
        .any(|schema| tokens.is_empty() || search_score(schema, &tokens) != (0, 0));
    let pinned = selected.len();
    // A count-only limit does not need to serialise any schemas.
    let mut used = max_bytes.map(|_| serialized_json_bytes(&selected));
    for (_, schema) in ranked {
        if max_tools.is_some_and(|cap| selected.len() - pinned >= cap) {
            break;
        }
        if let (Some(limit), Some(bytes)) = (max_bytes, &mut used) {
            let next = bytes
                .saturating_add(usize::from(!selected.is_empty()))
                .saturating_add(serialized_json_bytes(&schema));
            if next > limit && (pin_satisfies_floor || selected.len() > pinned) {
                continue;
            }
            *bytes = next;
        }
        selected.push(schema);
    }
    selected
}
