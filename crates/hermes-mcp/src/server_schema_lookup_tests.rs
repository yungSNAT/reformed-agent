// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Scoped lookup regression tests for `McpServer::tool_schema_for_name`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use hermes_core::{tool_schema, ToolError, ToolHandler, ToolSchema};
use hermes_tools::ToolRegistry;
use serde_json::{json, Value};

use super::McpServer;

struct SchemaProbeHandler {
    schema: ToolSchema,
}

impl SchemaProbeHandler {
    fn new(name: &str) -> Self {
        let params = serde_json::from_value(json!({
            "type": "object",
            "properties": {
                "limit": { "type": "integer" },
                "enabled": { "type": "boolean" }
            }
        }))
        .expect("probe schema");
        Self {
            schema: tool_schema(name, "Probe tool", params),
        }
    }
}

#[async_trait]
impl ToolHandler for SchemaProbeHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        Ok(params.to_string())
    }

    fn schema(&self) -> ToolSchema {
        self.schema.clone()
    }
}

fn register_probe(
    registry: &ToolRegistry,
    key: &str,
    schema_name: &str,
    check_fn: Arc<dyn Fn() -> bool + Send + Sync>,
) {
    let handler = Arc::new(SchemaProbeHandler::new(schema_name));
    registry.register(
        key,
        "test",
        handler.schema(),
        handler,
        check_fn,
        vec![],
        false,
        "Probe tool",
        "test",
        None,
    );
}

fn counting_check(counter: &Arc<AtomicUsize>) -> Arc<dyn Fn() -> bool + Send + Sync> {
    let counter = Arc::clone(counter);
    Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
        true
    })
}

fn registry_with_counted_peers(
    peer_count: usize,
) -> (Arc<ToolRegistry>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let registry = Arc::new(ToolRegistry::new());
    let target_checks = Arc::new(AtomicUsize::new(0));
    let unrelated_checks = Arc::new(AtomicUsize::new(0));
    register_probe(
        &registry,
        "target_tool",
        "target_tool",
        counting_check(&target_checks),
    );
    for idx in 0..peer_count {
        let name = format!("unrelated_tool_{idx:02}");
        register_probe(&registry, &name, &name, counting_check(&unrelated_checks));
    }
    (registry, target_checks, unrelated_checks)
}

#[tokio::test]
async fn tool_schema_for_name_skips_unrelated_tool_availability_checks() {
    let (registry, target_checks, unrelated_checks) = registry_with_counted_peers(60);
    let server = McpServer::new(registry);

    let looked_up = server
        .tool_schema_for_name("target_tool")
        .expect("target tool schema");
    assert_eq!(looked_up["properties"]["limit"]["type"], "integer");
    assert_eq!(unrelated_checks.load(Ordering::Relaxed), 0);
    assert_eq!(target_checks.load(Ordering::Relaxed), 1);

    let reply = server
        .handle_request(
            "tools/call",
            json!({
                "name": "target_tool",
                "arguments": { "limit": "42", "enabled": "true" }
            }),
        )
        .await
        .expect("tools/call succeeds");
    let body: Value =
        serde_json::from_str(reply["content"][0]["text"].as_str().expect("text")).expect("json");
    assert_eq!(body, json!({ "limit": 42, "enabled": true }));
    assert_eq!(unrelated_checks.load(Ordering::Relaxed), 0);
    assert_eq!(target_checks.load(Ordering::Relaxed), 2);
}

#[test]
fn tool_schema_for_name_handles_missing_unavailable_mismatched_and_dynamic_tools() {
    let registry = Arc::new(ToolRegistry::new());
    register_probe(&registry, "disabled", "disabled", Arc::new(|| false));
    register_probe(&registry, "alias_key", "other_name", Arc::new(|| true));

    let server = McpServer::new(Arc::clone(&registry));
    assert!(server.tool_schema_for_name("missing").is_none());
    assert!(server.tool_schema_for_name("disabled").is_none());
    assert!(server.tool_schema_for_name("alias_key").is_none());

    register_probe(&registry, "dynamic", "dynamic", Arc::new(|| true));
    assert!(server.tool_schema_for_name("dynamic").is_some());
    assert!(registry.deregister("dynamic"));
    assert!(server.tool_schema_for_name("dynamic").is_none());
}
