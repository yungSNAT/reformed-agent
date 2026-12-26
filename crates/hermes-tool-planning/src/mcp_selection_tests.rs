// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Tests and synthetic payload measurements for lossless MCP tool selection.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use hermes_config::GatewayConfig;
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};
use hermes_tools::mcp_gateway::{register_mcp_gateway, serialized_json_bytes, MCP_GATEWAY_TOOL};
use hermes_tools::ToolRegistry;
use serde_json::{json, Value};

use crate::mcp_selection::resolve_query_tool_schemas;
use crate::{platform_mcp_tool_names, resolve_platform_tool_schemas};

#[path = "mcp_selection_boundary_tests.rs"]
mod boundary_tests;

fn select(
    config: &GatewayConfig,
    registry: &Arc<ToolRegistry>,
    query: &str,
    pins: &[&str],
    max_tools: Option<usize>,
    max_bytes: Option<usize>,
) -> Vec<ToolSchema> {
    let mut config = config.clone();
    config.tools_config.enabled = pins.iter().map(|s| (*s).to_owned()).collect();
    config.tools_config.mcp_query_max_tools = max_tools;
    config.tools_config.mcp_query_max_bytes = max_bytes;
    resolve_query_tool_schemas(&config, registry, Some(query))
}

fn mcp_tools(schemas: &[ToolSchema]) -> Vec<&ToolSchema> {
    schemas
        .iter()
        .filter(|s| s.name.starts_with("mcp_"))
        .collect()
}

struct DummyTool {
    schema: ToolSchema,
}

#[async_trait]
impl ToolHandler for DummyTool {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok("ok".to_string())
    }

    fn schema(&self) -> ToolSchema {
        self.schema.clone()
    }
}

fn register_tool(
    reg: &ToolRegistry,
    name: &str,
    toolset: &str,
    description: &str,
    parameters: JsonSchema,
) {
    let schema = tool_schema(name, description, parameters);
    reg.register(
        name,
        toolset,
        schema.clone(),
        Arc::new(DummyTool { schema }),
        Arc::new(|| true),
        Vec::new(),
        true,
        description,
        "x",
        None,
    );
}

fn register_builtins(reg: &ToolRegistry) {
    for (name, toolset, desc) in [
        ("terminal", "terminal", "Run shell commands"),
        ("read_file", "file", "Read a file"),
        ("write_file", "file", "Write a file"),
        ("patch", "file", "Apply a unified patch"),
        ("web_search", "web", "Search the web"),
    ] {
        register_tool(reg, name, toolset, desc, JsonSchema::new("object"));
    }
}

fn large_description_fixture(
    gateway: bool,
) -> (
    GatewayConfig,
    Arc<ToolRegistry>,
    HashMap<String, ToolSchema>,
) {
    let cfg = GatewayConfig::default();
    let reg = Arc::new(ToolRegistry::new());
    register_builtins(&reg);
    let mut originals = HashMap::new();
    let filler = "Operational context covering UTF-8 café 日本語 boundary handling. ".repeat(44);
    for i in 0..40 {
        let server = format!("srv{}", i / 10);
        let name = format!("mcp_{server}_action_{i:02}");
        let desc = format!(
            "{filler}GUIDANCE_SUFFIX_{i:02}: verify idempotency token and require \
             confirmation before mutating record {i:02}."
        );
        let params: JsonSchema = serde_json::from_value(json!({
            "type": "object",
            "properties": {
                format!("record_key_{i:02}"): {"type": "string"},
                "dry_run": {"type": "boolean"}
            },
            "required": [format!("record_key_{i:02}")]
        }))
        .expect("schema");
        register_tool(&reg, &name, &format!("mcp-{server}"), &desc, params.clone());
        originals.insert(name.clone(), tool_schema(&name, desc, params));
    }
    if gateway {
        let cfg_clone = cfg.clone();
        register_mcp_gateway(
            &reg,
            &["srv0".into(), "srv1".into(), "srv2".into(), "srv3".into()],
            Arc::new(move |r: &ToolRegistry| {
                platform_mcp_tool_names(&cfg_clone, "cli", &Arc::new(r.clone()))
            }),
        );
    }
    (cfg, reg, originals)
}

fn large_schema_fixture(
    gateway: bool,
) -> (
    GatewayConfig,
    Arc<ToolRegistry>,
    HashMap<String, ToolSchema>,
) {
    let cfg = GatewayConfig::default();
    let reg = Arc::new(ToolRegistry::new());
    register_builtins(&reg);
    let mut originals = HashMap::new();
    for i in 0..40 {
        let server = format!("schema{}", i / 10);
        let name = format!("mcp_{server}_query_{i:02}");
        let desc =
            format!("Run structured query {i:02}. GUIDANCE_SCHEMA_{i:02}: obey filter bounds.");
        let mut props = serde_json::Map::new();
        for f in 0..16 {
            props.insert(
                format!("field_{i:02}_{f:02}"),
                json!({
                    "type": "string",
                    "description": format!(
                        "Structured filter field {f:02} for query {i:02} with strict validation."
                    ),
                    "enum": ["alpha", "beta", "gamma", "delta"]
                }),
            );
        }
        let params: JsonSchema = serde_json::from_value(json!({
            "type": "object",
            "properties": props,
            "required": [format!("field_{i:02}_00")],
            "additionalProperties": false
        }))
        .expect("large schema");
        register_tool(&reg, &name, &format!("mcp-{server}"), &desc, params.clone());
        originals.insert(name.clone(), tool_schema(&name, desc, params));
    }
    if gateway {
        let cfg_clone = cfg.clone();
        register_mcp_gateway(
            &reg,
            &[
                "schema0".into(),
                "schema1".into(),
                "schema2".into(),
                "schema3".into(),
            ],
            Arc::new(move |r: &ToolRegistry| {
                platform_mcp_tool_names(&cfg_clone, "cli", &Arc::new(r.clone()))
            }),
        );
    }
    (cfg, reg, originals)
}

fn snapshot_registry(reg: &ToolRegistry) -> Vec<ToolSchema> {
    let mut defs = reg.get_definitions();
    defs.sort_by(|a, b| a.name.cmp(&b.name));
    defs
}

#[test]
fn query_budgets_only_narrow_explicitly_configured_direct_queries() {
    let (mut cfg, reg, originals) = large_description_fixture(false);
    let baseline = resolve_platform_tool_schemas(&cfg, "cli", &reg);
    let query = Some("operational");
    assert_eq!(resolve_query_tool_schemas(&cfg, &reg, query), baseline);
    let saved = serde_json::to_value(&cfg.tools_config).unwrap();
    assert!(saved.get("mcp_query_max_tools").is_none());
    assert!(saved.get("mcp_query_max_bytes").is_none());
    for key in ["mcp_query_max_tools", "mcp_query_max_bytes"] {
        cfg.tools_config = serde_json::from_value(json!({(key): 1})).unwrap();
        assert_eq!(resolve_query_tool_schemas(&cfg, &reg, None), baseline);
        let schemas = resolve_query_tool_schemas(&cfg, &reg, query);
        let mut expected = baseline.clone();
        expected.retain(|s| !originals.contains_key(&s.name) || s.name == "mcp_srv0_action_00");
        assert_eq!(schemas, expected, "{key}");
    }
    let (mut gateway, registry, _) = large_description_fixture(true);
    gateway.tools_config = cfg.tools_config;
    assert_eq!(
        resolve_query_tool_schemas(&gateway, &registry, query),
        resolve_platform_tool_schemas(&gateway, "cli", &registry)
    );
}

#[test]
fn query_pins_cannot_restore_disabled_tools_or_expand_the_platform() {
    let (mut cfg, reg, originals) = large_description_fixture(false);
    cfg.tools_config = serde_json::from_value(json!({
        "enabled": [" mcp_srv0_action_02 ", "mcp_srv0_action_03"],
        "disabled": ["mcp_srv0_action_03"],
        "mcp_query_max_tools": 0
    }))
    .unwrap();
    let schemas = resolve_query_tool_schemas(&cfg, &reg, Some("operational"));
    let selected: Vec<_> = schemas
        .into_iter()
        .filter(|s| originals.contains_key(&s.name))
        .collect();
    assert_eq!(selected, [originals["mcp_srv0_action_02"].clone()]);
    cfg.platform_toolsets.insert("cli".into(), Vec::new());
    assert!(resolve_query_tool_schemas(&cfg, &reg, Some("operational")).is_empty());
}

#[test]
fn lossless_selection_preserves_guidance_suffixes_builtins_and_registry() {
    let (cfg, reg, originals) = large_description_fixture(false);
    let before_registry = snapshot_registry(&reg);
    let baseline = resolve_platform_tool_schemas(&cfg, "cli", &reg);
    let baseline_bytes = serde_json::to_vec(&baseline).expect("json").len();
    assert!(baseline_bytes > 100_000, "baseline_bytes={baseline_bytes}");

    // Every single one of the 40 guidance suffixes can be selected losslessly.
    for i in 0..40 {
        let query = format!("GUIDANCE_SUFFIX_{i:02}");
        let report = select(&cfg, &reg, &query, &[], Some(1), None);
        assert_eq!(mcp_tools(&baseline).len(), 40);
        assert_eq!(mcp_tools(&report).len(), 1);
        assert_eq!(baseline.len() - report.len(), 39);
        assert!(serialized_json_bytes(&report) < baseline_bytes / 15);
        let expected_name = format!("mcp_srv{}_action_{i:02}", i / 10);
        let found = report
            .iter()
            .find(|s| s.name == expected_name)
            .expect("selected matching MCP tool");
        assert_eq!(found, &originals[&expected_name], "must be 100% lossless");
        // All 5 built-ins preserved untouched.
        for builtin in ["patch", "read_file", "terminal", "web_search", "write_file"] {
            assert!(report.iter().any(|s| s.name == builtin));
        }
    }

    // Repeated call with pinned tool + max_tools=2 unpinned is deterministic and byte-identical.
    let pins = ["mcp_srv0_action_00"];
    let first = select(&cfg, &reg, "record_key_17", &pins, Some(2), None);
    let second = select(&cfg, &reg, "record_key_17", &pins, Some(2), None);
    assert_eq!(first, second);
    assert_eq!(mcp_tools(&first).len(), 3); // 1 pinned + 2 ranked unpinned
    assert!(first.iter().any(|s| s.name == "mcp_srv0_action_00"));
    assert!(first.iter().any(|s| s.name == "mcp_srv1_action_17"));
    assert_eq!(snapshot_registry(&reg), before_registry);
}

#[test]
fn lossless_selection_handles_large_schemas_skewed_sizes_and_filters() {
    let (cfg, reg, originals) = large_schema_fixture(false);
    let baseline_bytes = serde_json::to_vec(&resolve_platform_tool_schemas(&cfg, "cli", &reg))
        .expect("json")
        .len();
    assert!(baseline_bytes > 100_000, "baseline_bytes={baseline_bytes}");

    let report = select(&cfg, &reg, "field_23_00", &[], Some(1), None);
    assert_eq!(mcp_tools(&report).len(), 1);
    assert!(serialized_json_bytes(&report) < baseline_bytes / 15);
    let selected = report
        .iter()
        .find(|s| s.name == "mcp_schema2_query_23")
        .expect("matched by parameter property");
    assert_eq!(selected, &originals["mcp_schema2_query_23"]);

    // Skewed fixture: 1 giant 48 KB tool + 39 small 400 B tools.
    let skew_reg = Arc::new(ToolRegistry::new());
    register_builtins(&skew_reg);
    let giant_desc = format!("{} GIANT_TARGET_SUFFIX", "x".repeat(48_000));
    register_tool(
        &skew_reg,
        "mcp_skew_giant",
        "mcp-skew",
        &giant_desc,
        JsonSchema::new("object"),
    );
    for i in 0..39 {
        register_tool(
            &skew_reg,
            &format!("mcp_skew_small_{i:02}"),
            "mcp-skew",
            &format!("Compact helper {i:02} for small_query_token."),
            JsonSchema::new("object"),
        );
    }
    // Budget skips giant when a small tool matches first, keeping bytes tiny.
    let small_report = select(&cfg, &skew_reg, "small_query_token", &[], None, Some(2_000));
    assert!(!mcp_tools(&small_report).is_empty());
    assert!(serialized_json_bytes(&mcp_tools(&small_report)) <= 2_000);
    assert!(!small_report.iter().any(|s| s.name == "mcp_skew_giant"));

    // Budget floor keeps the giant tool verbatim when it is the top match.
    let giant_report = select(&cfg, &skew_reg, "mcp_skew_giant", &[], Some(3), Some(4_000));
    assert_eq!(mcp_tools(&giant_report).len(), 1);
    let giant = giant_report
        .iter()
        .find(|s| s.name == "mcp_skew_giant")
        .expect("top-1 floor keeps giant verbatim");
    assert_eq!(giant.description, giant_desc);

    // Empty query ranks alphabetically, so `mcp_skew_giant` is first and the
    // top-1 floor keeps it verbatim even when it exceeds `soft_max_bytes`.
    let empty_report = select(&cfg, &skew_reg, "   ---   ", &[], None, Some(1_000));
    assert!(!mcp_tools(&empty_report).is_empty());
    assert!(empty_report.iter().any(|s| s.name == "mcp_skew_giant"));

    // Disabled tool and disabled toolset remain excluded even if pinned.
    let mut filtered_cfg = GatewayConfig::default();
    filtered_cfg.tools_config.disabled = vec!["mcp_schema0_query_00".to_string()];
    filtered_cfg.agent.disabled_toolsets = vec!["mcp-schema1".to_string()];
    let filtered = select(
        &filtered_cfg,
        &reg,
        "schema0 query 00",
        &["mcp_schema0_query_00", "mcp_schema1_query_10"],
        Some(usize::MAX),
        None,
    );
    assert!(!filtered.iter().any(|s| s.name == "mcp_schema0_query_00"));
    assert!(!filtered.iter().any(|s| s.name == "mcp_schema1_query_10"));
}

#[tokio::test]
async fn measure_direct_selection_and_two_stage_gateway_losslessly() {
    // 1. Large descriptions fixture (~106 KB direct)
    let (d_cfg, d_reg, d_orig) = large_description_fixture(false);
    let d_base = serde_json::to_vec(&resolve_platform_tool_schemas(&d_cfg, "cli", &d_reg))
        .expect("json")
        .len();
    let d_sel3 = select(
        &d_cfg,
        &d_reg,
        "GUIDANCE_SUFFIX_12 srv1 action",
        &[],
        Some(3),
        None,
    );

    let (g_cfg, g_reg, _) = large_description_fixture(true);
    let g_report = select(&g_cfg, &g_reg, "anything", &[], Some(1), None);
    assert_eq!(mcp_tools(&g_report).len(), 0);
    assert!(g_report.iter().any(|s| s.name == MCP_GATEWAY_TOOL));
    let g_prompt_mcp_only = serde_json::to_vec(
        &g_report
            .iter()
            .find(|s| s.name == MCP_GATEWAY_TOOL)
            .expect("gateway"),
    )
    .expect("json")
    .len();
    let g_index_resp = g_reg
        .dispatch_async(
            MCP_GATEWAY_TOOL,
            json!({
                "action": "search",
                "query": "GUIDANCE_SUFFIX_12",
                "detail": "index",
                "limit": 5
            }),
        )
        .await;
    let g_inspect_resp = g_reg
        .dispatch_async(
            MCP_GATEWAY_TOOL,
            json!({"action": "inspect", "tool": "mcp_srv1_action_12"}),
        )
        .await;
    let g_inspect_json: Value = serde_json::from_str(&g_inspect_resp).expect("json");
    assert_eq!(
        g_inspect_json["tools"][0]["description"],
        d_orig["mcp_srv1_action_12"].description
    );

    // 2. Large schemas fixture (~126 KB direct)
    let (s_cfg, s_reg, s_orig) = large_schema_fixture(false);
    let s_base = serde_json::to_vec(&resolve_platform_tool_schemas(&s_cfg, "cli", &s_reg))
        .expect("json")
        .len();
    let s_sel3 = select(
        &s_cfg,
        &s_reg,
        "field_23_00 schema2 query",
        &[],
        Some(3),
        None,
    );

    let (_sg_cfg, sg_reg, _) = large_schema_fixture(true);
    let sg_index_resp = sg_reg
        .dispatch_async(
            MCP_GATEWAY_TOOL,
            json!({"action": "search", "query": "schema2", "detail": "index", "limit": 10}),
        )
        .await;
    let sg_inspect_resp = sg_reg
        .dispatch_async(
            MCP_GATEWAY_TOOL,
            json!({"action": "inspect", "tool": "mcp_schema2_query_23"}),
        )
        .await;
    let sg_inspect_json: Value = serde_json::from_str(&sg_inspect_resp).expect("json");
    let sg_params: JsonSchema =
        serde_json::from_value(sg_inspect_json["tools"][0]["parameters"].clone()).expect("schema");
    assert_eq!(sg_params, s_orig["mcp_schema2_query_23"].parameters);

    assert!(g_index_resp.len() < d_base / 15);
    assert!(serialized_json_bytes(&d_sel3) < d_base / 5);
    assert!(serialized_json_bytes(&s_sel3) < s_base / 5);
    assert!(sg_index_resp.len() < s_base / 15);
    assert!(g_prompt_mcp_only < 1_500);
}

#[test]
fn unrelated_pin_exhausting_budget_still_preserves_top_matching_tool() {
    let cfg = GatewayConfig::default();
    let reg = Arc::new(ToolRegistry::new());
    register_builtins(&reg);
    register_tool(
        &reg,
        "mcp_weather_forecast",
        "mcp-weather",
        "Get local weather forecast.",
        JsonSchema::new("object"),
    );
    register_tool(
        &reg,
        "mcp_journal_write",
        "mcp-journal",
        "Append a journal entry verbatim.",
        JsonSchema::new("object"),
    );
    register_tool(
        &reg,
        "mcp_journal_read",
        "mcp-journal",
        "Read saved journal entries.",
        JsonSchema::new("object"),
    );

    let report = select(
        &cfg,
        &reg,
        "journal",
        &["mcp_weather_forecast"],
        Some(1),
        Some(1),
    );
    assert_eq!(mcp_tools(&report).len(), 2);
    assert!(report.iter().any(|s| s.name == "mcp_weather_forecast"));
    assert!(report.iter().any(|s| s.name == "mcp_journal_read"));

    // Even when `max_tools` allows more, only the floor matching tool exceeds the exhausted budget.
    let report_cap2 = select(
        &cfg,
        &reg,
        "journal",
        &["mcp_weather_forecast"],
        Some(2),
        Some(1),
    );
    assert_eq!(mcp_tools(&report_cap2).len(), 2);

    // When the pinned tool itself already matches the query, the soft budget stops extra tools.
    let matching_pin_report = select(
        &cfg,
        &reg,
        "journal",
        &["mcp_journal_write"],
        Some(2),
        Some(1),
    );
    assert_eq!(mcp_tools(&matching_pin_report).len(), 1);
    assert!(matching_pin_report
        .iter()
        .any(|s| s.name == "mcp_journal_write"));

    // Empty query with a pin already present satisfies the floor without adding over-budget tools.
    let empty_pin_report = select(&cfg, &reg, "   ", &["mcp_weather_forecast"], None, Some(1));
    assert_eq!(mcp_tools(&empty_pin_report).len(), 1);
    assert!(empty_pin_report
        .iter()
        .any(|s| s.name == "mcp_weather_forecast"));
}
