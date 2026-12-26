// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Boundary, scoring-weight, and framing-byte tests for lossless MCP tool selection.

use std::sync::Arc;

use async_trait::async_trait;
use hermes_config::GatewayConfig;
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};
use hermes_tools::ToolRegistry;
use serde_json::{json, Value};

use super::select;
use hermes_tools::mcp_gateway::serialized_json_bytes;

struct StubTool(ToolSchema);

#[async_trait]
impl ToolHandler for StubTool {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok("ok".to_string())
    }

    fn schema(&self) -> ToolSchema {
        self.0.clone()
    }
}

fn add_mcp_tool(reg: &ToolRegistry, name: &str, desc: &str, params: JsonSchema) -> ToolSchema {
    let schema = tool_schema(name, desc, params);
    reg.register(
        name,
        "mcp-bound",
        schema.clone(),
        Arc::new(StubTool(schema.clone())),
        Arc::new(|| true),
        Vec::new(),
        true,
        desc,
        "x",
        None,
    );
    schema
}

#[test]
fn non_matching_tools_are_excluded_and_individual_field_weights_score_and_rank() {
    let cfg = GatewayConfig::default();
    let reg = Arc::new(ToolRegistry::new());
    add_mcp_tool(
        &reg,
        "mcp_alpha_only",
        "Unrelated text.",
        JsonSchema::new("object"),
    );
    let beta_params: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": { "beta_field": { "type": "string" } }
    }))
    .expect("schema");
    add_mcp_tool(&reg, "mcp_second", "Unrelated text.", beta_params);
    add_mcp_tool(
        &reg,
        "mcp_third",
        "Mentions gamma detail only.",
        JsonSchema::new("object"),
    );
    add_mcp_tool(
        &reg,
        "mcp_zzz",
        "Nothing matches.",
        JsonSchema::new("object"),
    );

    for (query, expected) in [
        ("alpha", "mcp_alpha_only"),
        ("beta", "mcp_second"),
        ("gamma", "mcp_third"),
        ("MCP_SECOND", "mcp_second"),
        ("mcp_second_extra", "mcp_second"),
        ("mcp_ beta", "mcp_second"),
        ("a beta", "mcp_second"),
    ] {
        let report = select(&cfg, &reg, query, &[], Some(usize::MAX), None);
        assert_eq!(report.len(), 1, "query={query}");
        assert_eq!(report[0].name, expected, "query={query}");
    }

    // Verify field ranking (exact name > name > param > desc) using shared query token.
    let rank_reg = Arc::new(ToolRegistry::new());
    add_mcp_tool(
        &rank_reg,
        "mcp_a_desc",
        "Probe description.",
        JsonSchema::new("object"),
    );
    let probe_params: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": { "probe_id": { "type": "string" } }
    }))
    .expect("schema");
    add_mcp_tool(&rank_reg, "mcp_b_param", "Plain.", probe_params);
    add_mcp_tool(
        &rank_reg,
        "mcp_probe_name",
        "Plain.",
        JsonSchema::new("object"),
    );

    let r1 = select(&cfg, &rank_reg, "probe", &[], Some(1), None);
    assert_eq!(r1[0].name, "mcp_probe_name");

    let r2 = select(&cfg, &rank_reg, "probe", &[], Some(2), None);
    let names2: Vec<&str> = r2.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names2, vec!["mcp_b_param", "mcp_probe_name"]);
}

#[test]
fn prompt_words_inside_other_names_do_not_displace_a_whole_name_component() {
    let registry = Arc::new(ToolRegistry::new());
    let index_params = serde_json::from_value(json!({
        "type": "object",
        "properties": { "index_path": { "type": "string" } }
    }))
    .expect("index schema");
    add_mcp_tool(
        &registry,
        "mcp_files_index",
        "List files in the index",
        index_params,
    );
    for name in [
        "mcp_linear_create_issue",
        "mcp_weather_forecast",
        "mcp_get_1",
        "mcp_get_2",
        "mcp_get_12",
    ] {
        add_mcp_tool(&registry, name, "", JsonSchema::new("object"));
    }
    for (query, expected) in [
        ("get 2", "mcp_get_2"),
        ("mcp 2", "mcp_get_2"),
        ("What is the weather in Paris?", "mcp_weather_forecast"),
        ("Create a weather issue", "mcp_linear_create_issue"),
        (
            "Use mcp_weather_forecast to create an issue",
            "mcp_weather_forecast",
        ),
        ("forec", "mcp_weather_forecast"),
    ] {
        let tools = select(
            &GatewayConfig::default(),
            &registry,
            query,
            &[],
            Some(1),
            None,
        );
        assert_eq!(tools.len(), 1, "{query}");
        assert_eq!(tools[0].name, expected, "{query}");
    }
}

#[test]
fn soft_max_bytes_counts_exact_json_and_comma_framing() {
    let cfg = GatewayConfig::default();
    let reg = Arc::new(ToolRegistry::new());
    let s1 = add_mcp_tool(
        &reg,
        "mcp_b_1",
        "Shared budget token.",
        JsonSchema::new("object"),
    );
    let s2 = add_mcp_tool(
        &reg,
        "mcp_b_2",
        "Shared budget token.",
        JsonSchema::new("object"),
    );
    let s3 = add_mcp_tool(
        &reg,
        "mcp_b_3",
        "Shared budget token.",
        JsonSchema::new("object"),
    );

    let one_bytes = serde_json::to_vec(std::slice::from_ref(&s1))
        .expect("json")
        .len();
    let two_bytes = serde_json::to_vec(&[s1.clone(), s2.clone()])
        .expect("json")
        .len();
    let three_bytes = serde_json::to_vec(&[s1, s2, s3]).expect("json").len();

    // Exact equality fits two tools with the exact serialised byte count.
    let rep_two = select(&cfg, &reg, "budget", &[], None, Some(two_bytes));
    assert_eq!(rep_two.len(), 2);
    assert_eq!(serialized_json_bytes(&rep_two), two_bytes);
    assert_eq!(
        serialized_json_bytes(&rep_two),
        serde_json::to_vec(&rep_two).expect("json").len()
    );

    // One byte below three tools rejects the third tool (proves comma framing byte).
    let rep_under_three = select(&cfg, &reg, "budget", &[], None, Some(three_bytes - 1));
    assert_eq!(rep_under_three.len(), 2);
    assert_eq!(serialized_json_bytes(&rep_under_three), two_bytes);

    // With a matching pin already in `selected`, one byte below two tools rejects the second.
    let rep_pin = select(
        &cfg,
        &reg,
        "budget",
        &["mcp_b_1"],
        None,
        Some(two_bytes - 1),
    );
    assert_eq!(rep_pin.len(), 1);
    assert_eq!(serialized_json_bytes(&rep_pin), one_bytes);
}
