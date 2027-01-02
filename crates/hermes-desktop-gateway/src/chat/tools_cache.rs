// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Cached desktop offered tool schemas and toolset listing for [`super::GatewayTools`].

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use hermes_config::GatewayConfig;
use hermes_core::ToolSchema;
use hermes_tools::ToolRegistry;

use super::{OFFERED, PLATFORM};

/// Pre-resolved desktop offered tool schemas and toolset listing keyed by the
/// tool-planning fields of [`GatewayConfig`].
pub(super) struct OfferedCache {
    platform_toolsets: Option<Vec<String>>,
    enabled_tools: Vec<String>,
    disabled_tools: Vec<String>,
    disabled_toolsets: Vec<String>,
    coding_context: String,
    mcp_server_names: Vec<String>,
    schemas: Vec<ToolSchema>,
    by_toolset: BTreeMap<String, Vec<String>>,
}

impl OfferedCache {
    pub(super) fn new(registry: &Arc<ToolRegistry>, config: &GatewayConfig) -> Self {
        let schemas = resolve_offered(registry, config);
        let by_toolset = group_by_toolset(registry, &schemas);
        Self {
            platform_toolsets: config.platform_toolsets.get(PLATFORM).cloned(),
            enabled_tools: config.tools_config.enabled.clone(),
            disabled_tools: config.tools_config.disabled.clone(),
            disabled_toolsets: config.agent.disabled_toolsets.clone(),
            coding_context: config.agent.coding_context.clone(),
            mcp_server_names: config
                .mcp_servers
                .iter()
                .map(|server| server.name.clone())
                .collect(),
            schemas,
            by_toolset,
        }
    }

    pub(super) fn matches(&self, config: &GatewayConfig) -> bool {
        self.platform_toolsets.as_ref() == config.platform_toolsets.get(PLATFORM)
            && self.enabled_tools == config.tools_config.enabled
            && self.disabled_tools == config.tools_config.disabled
            && self.disabled_toolsets == config.agent.disabled_toolsets
            && self.coding_context == config.agent.coding_context
            && self.mcp_server_names.len() == config.mcp_servers.len()
            && self
                .mcp_server_names
                .iter()
                .zip(&config.mcp_servers)
                .all(|(name, server)| name == &server.name)
    }

    pub(super) fn schemas(
        &self,
        registry: &Arc<ToolRegistry>,
        config: &GatewayConfig,
    ) -> Vec<ToolSchema> {
        if self.matches(config) {
            return self.schemas.clone();
        }
        resolve_offered(registry, config)
    }

    pub(super) fn by_toolset<'a>(
        &'a self,
        registry: &Arc<ToolRegistry>,
        config: &GatewayConfig,
    ) -> Cow<'a, BTreeMap<String, Vec<String>>> {
        if self.matches(config) {
            return Cow::Borrowed(&self.by_toolset);
        }
        let schemas = resolve_offered(registry, config);
        Cow::Owned(group_by_toolset(registry, &schemas))
    }
}

pub(super) fn resolve_offered(
    registry: &Arc<ToolRegistry>,
    config: &GatewayConfig,
) -> Vec<ToolSchema> {
    let mut offered =
        hermes_tool_planning::resolve_platform_tool_schemas(config, PLATFORM, registry);
    offered.retain(|schema| OFFERED.contains(&schema.name.as_str()));
    for schema in offered
        .iter_mut()
        .filter(|schema| schema.name == "terminal")
    {
        if let Some(properties) = schema.parameters.properties.as_mut() {
            properties.shift_remove("background");
        }
    }
    offered
}

pub(super) fn group_by_toolset(
    registry: &ToolRegistry,
    schemas: &[ToolSchema],
) -> BTreeMap<String, Vec<String>> {
    let mut by_toolset: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for schema in schemas {
        let toolset = registry.get_tool(&schema.name).map(|tool| tool.toolset);
        by_toolset
            .entry(toolset.unwrap_or_default())
            .or_default()
            .push(schema.name.clone());
    }
    by_toolset
}
