// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Regression and cache-key tests for desktop gateway offered-tool caching.

use std::borrow::Cow;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use hermes_config::{GatewayConfig, McpServerEntry};
use hermes_core::{tool_schema, ToolError, ToolHandler, ToolSchema};
use hermes_tools::ToolRegistry;
use serde_json::{json, Value};

use super::cache::{group_by_toolset, resolve_offered, OfferedCache};
use super::{offered, offered_by_toolset, OFFERED, PLATFORM};

struct StubTool(ToolSchema);

#[async_trait]
impl ToolHandler for StubTool {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok("{}".to_string())
    }

    fn schema(&self) -> ToolSchema {
        self.0.clone()
    }
}

fn stub_schema(name: &str) -> ToolSchema {
    let params = if name == "terminal" {
        json!({
            "type": "object",
            "properties": {
                "command": { "type": "string" },
                "background": { "type": "boolean" }
            }
        })
    } else {
        json!({
            "type": "object",
            "properties": { "input": { "type": "string" } }
        })
    };
    tool_schema(
        name,
        format!("Description for {name}"),
        serde_json::from_value(params).expect("valid schema"),
    )
}

fn seeded_registry(total_tools: usize) -> (Arc<ToolRegistry>, Arc<AtomicUsize>) {
    let registry = Arc::new(ToolRegistry::new());
    let checks = Arc::new(AtomicUsize::new(0));
    let builtins = [
        ("read_file", "file"),
        ("skill_view", "skills"),
        ("skills_list", "skills"),
        ("terminal", "terminal"),
        ("todo", "todo"),
        ("web_search", "web"),
    ];
    for idx in 0..total_tools {
        let (name, toolset) = if let Some(&(n, t)) = builtins.get(idx) {
            (n.to_string(), t.to_string())
        } else {
            (
                format!("extra_tool_{idx:03}"),
                format!("extra-set-{}", idx % 6),
            )
        };
        let schema = stub_schema(&name);
        let counter = Arc::clone(&checks);
        registry.register(
            &name,
            toolset,
            schema.clone(),
            Arc::new(StubTool(schema)),
            Arc::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                true
            }),
            vec![],
            false,
            "stub",
            "",
            None,
        );
    }
    (registry, checks)
}

#[test]
fn offered_cache_hit_matches_fresh_resolution_and_skips_rechecking_tools() {
    let (registry, checks) = seeded_registry(60);
    let config = GatewayConfig::default();
    let cache = OfferedCache::new(&registry, &config);
    checks.store(0, Ordering::Relaxed);

    let cached_map = cache.by_toolset(&registry, &config);
    assert!(matches!(cached_map, Cow::Borrowed(_)));
    let cached_schemas = cache.schemas(&registry, &config);
    assert_eq!(checks.load(Ordering::Relaxed), 0);

    let fresh_schemas = resolve_offered(&registry, &config);
    let fresh_map = group_by_toolset(&registry, &fresh_schemas);
    assert_eq!(cached_schemas, fresh_schemas);
    assert_eq!(cached_map.as_ref(), &fresh_map);

    let terminal = cached_schemas
        .iter()
        .find(|schema| schema.name == "terminal")
        .expect("terminal schema");
    let props = terminal
        .parameters
        .properties
        .as_ref()
        .expect("terminal properties");
    assert!(props.contains_key("command"));
    assert!(!props.contains_key("background"));
}

fn assert_cache_miss_matches_fresh(
    cache: &OfferedCache,
    registry: &Arc<ToolRegistry>,
    changed: &GatewayConfig,
) {
    assert!(!cache.matches(changed));
    let by_toolset = cache.by_toolset(registry, changed);
    assert!(matches!(by_toolset, Cow::Owned(_)));
    let fresh_schemas = resolve_offered(registry, changed);
    let fresh_map = group_by_toolset(registry, &fresh_schemas);
    assert_eq!(cache.schemas(registry, changed), fresh_schemas);
    assert_eq!(by_toolset.as_ref(), &fresh_map);
}

fn config_with_mcp(name: &str) -> GatewayConfig {
    let mut cfg = GatewayConfig::default();
    cfg.mcp_servers.push(McpServerEntry {
        name: name.to_string(),
        ..Default::default()
    });
    cfg
}

fn mutate(base: &GatewayConfig, f: impl FnOnce(&mut GatewayConfig)) -> GatewayConfig {
    let mut cfg = base.clone();
    f(&mut cfg);
    cfg
}

#[test]
fn offered_cache_misses_when_any_tool_planning_field_changes() {
    let (registry, _) = seeded_registry(20);
    let base = config_with_mcp("srv-a");
    let cache = OfferedCache::new(&registry, &base);
    assert!(cache.matches(&base));

    let variants = [
        mutate(&base, |c| {
            c.platform_toolsets.insert(PLATFORM.to_string(), Vec::new());
        }),
        mutate(&base, |c| {
            c.platform_toolsets
                .insert(PLATFORM.to_string(), vec!["web".to_string()]);
        }),
        mutate(&base, |c| {
            c.tools_config.enabled.push("read_file".to_string());
        }),
        mutate(&base, |c| {
            c.tools_config.disabled.push("web_search".to_string());
        }),
        mutate(&base, |c| c.agent.disabled_toolsets.push("web".to_string())),
        mutate(&base, |c| c.agent.coding_context = "off".to_string()),
        mutate(&base, |c| c.mcp_servers[0].name = "srv-b".to_string()),
        mutate(&base, |c| {
            c.mcp_servers.push(McpServerEntry {
                name: "srv-c".to_string(),
                ..Default::default()
            });
        }),
    ];
    for variant in &variants {
        assert_cache_miss_matches_fresh(&cache, &registry, variant);
    }
    assert!(cache.schemas(&registry, &variants[0]).is_empty());
    let disabled_schemas = cache.schemas(&registry, &variants[3]);
    assert!(!disabled_schemas.iter().any(|s| s.name == "web_search"));
}

#[test]
fn gateway_tools_offered_and_offered_by_toolset_borrow_on_hit_and_fallback_on_miss() {
    let home = tempfile::tempdir().expect("tempdir");
    let chat = super::super::admissions_tests::gateway(home.path(), "http://127.0.0.1:9/v1");
    let tools = chat.gateway_tools();

    let borrowed = offered_by_toolset(tools, &chat.config);
    assert!(matches!(borrowed, Cow::Borrowed(_)));
    let mut names: Vec<&str> = borrowed
        .values()
        .flat_map(|list| list.iter().map(String::as_str))
        .collect();
    names.sort_unstable();
    assert_eq!(names, OFFERED);

    let schemas = offered(tools, &chat.config);
    let schema_names: Vec<&str> = schemas.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(schema_names, OFFERED);

    let modified = mutate(&chat.config, |c| {
        c.tools_config.disabled.push("web_search".to_string());
    });
    let fallback = offered_by_toolset(tools, &modified);
    assert!(matches!(fallback, Cow::Owned(_)));
    assert!(!fallback.values().flatten().any(|n| n == "web_search"));
    let fallback_schemas = offered(tools, &modified);
    assert!(!fallback_schemas.iter().any(|s| s.name == "web_search"));
}
