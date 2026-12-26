// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use hermes_config::GatewayConfig;
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};
use hermes_tool_planning::resolve_platform_tool_schemas;
use hermes_tools::ToolRegistry;

struct NoopTool;

#[async_trait]
impl ToolHandler for NoopTool {
    async fn execute(&self, _params: serde_json::Value) -> Result<String, ToolError> {
        Ok(String::new())
    }

    fn schema(&self) -> ToolSchema {
        tool_schema("execute_code", "probe", JsonSchema::new("object"))
    }
}

/// Collects the message of every event.
struct Messages(Arc<Mutex<Vec<String>>>);

impl tracing::field::Visit for Messages {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.0.lock().unwrap().push(format!("{value:?}"));
        }
    }
}

impl tracing::Subscriber for Messages {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut Messages(self.0.clone()));
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// In a file of its own, because the warning appears once per process.
#[test]
fn a_withheld_tool_enabled_by_name_is_warned_about_once() {
    let registry = Arc::new(ToolRegistry::new());
    registry.register(
        "execute_code",
        "code_execution",
        NoopTool.schema(),
        Arc::new(NoopTool),
        Arc::new(|| true),
        Vec::new(),
        true,
        "probe",
        "x",
        None,
    );
    let mut config = GatewayConfig::default();
    config.tools_config.enabled = vec!["execute_code".to_string()];

    let messages = Arc::new(Mutex::new(Vec::new()));
    tracing::subscriber::with_default(Messages(messages.clone()), || {
        for _ in 0..2 {
            resolve_platform_tool_schemas(&config, "cli", &registry);
        }
    });

    let messages = messages.lock().unwrap();
    let withheld: Vec<&String> = messages
        .iter()
        .filter(|line| line.contains("this release withholds"))
        .collect();
    assert_eq!(withheld.len(), 1, "{messages:?}");
    assert!(withheld[0].contains("'execute_code'"), "{messages:?}");
    assert!(
        withheld[0].contains("withholds execute_code and ultra-feature-13."),
        "{messages:?}"
    );
}
