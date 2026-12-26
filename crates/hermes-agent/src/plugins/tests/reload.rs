// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Replacing a plugin must replace all its contributions in the original slot.
use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture {
    name: &'static str,
    label: &'static str,
    registrations: AtomicUsize,
}

fn plugin(name: &'static str, label: &'static str) -> Arc<Fixture> {
    Arc::new(Fixture {
        name,
        label,
        registrations: AtomicUsize::new(0),
    })
}

#[async_trait::async_trait]
impl Plugin for Fixture {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            name: self.name.into(),
            version: self.label.into(),
            ..TestPlugin.meta()
        }
    }

    async fn initialize(&self) -> Result<(), AgentError> {
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), AgentError> {
        Ok(())
    }

    fn register(&self, ctx: &mut PluginContext) {
        self.registrations.fetch_add(1, Ordering::SeqCst);
        let label = self.label;
        let mut schema = TestPlugin.schema();
        schema.name = label.into();
        ctx.register_tool(schema, Arc::new(TestPlugin));
        ctx.register_cli_command(PluginCliCommand {
            plugin_name: self.name.into(),
            name: label.into(),
            description: label.into(),
        });
        ctx.on(
            HookType::PreLlmCall,
            Arc::new(move |_| HookResult::InjectContext(label.into())),
        );
        ctx.on_tool_request(Arc::new(move |call| {
            let mut args = call.args.clone();
            args.as_array_mut().unwrap().push(json!(label));
            Some(ToolRequestMiddlewareUpdate::new(args))
        }));
        ctx.on_tool_execution(Arc::new(move |_, next| {
            let mut result = next(None);
            result.content.insert_str(0, label);
            result
        }));
        assert_ne!(label, "broken", "registration failed");
    }
}

fn assert_pair(manager: &PluginManager) {
    let tools = manager.all_tools();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].0.name, "new");
    assert_eq!(tools[1].0.name, "peer");
    let commands = manager.get_plugin_cli_commands();
    assert_eq!(commands.len(), 2);
    assert_eq!(commands[0].name, "new");
    assert_eq!(commands[1].name, "peer");
    let hooks = manager.invoke_hook(HookType::PreLlmCall, &Value::Null);
    assert!(matches!(
        &hooks[..],
        [HookResult::InjectContext(first), HookResult::InjectContext(second)]
            if first == "new" && second == "peer"
    ));
    let request = manager.apply_tool_request_middleware("demo", json!([]), 1);
    assert_eq!(request.args, json!(["new", "peer"]));
    let result = manager.run_tool_execution_middleware(
        ToolExecutionMiddlewareContext {
            tool_name: "demo".into(),
            tool_call_id: "call".into(),
            args: request.args,
            original_args: request.original_args,
            turn: 1,
        },
        |_| ToolResult::ok("call", "!"),
    );
    assert_eq!(result.content, "newpeer!");
}

#[test]
fn replacement_keeps_peer_order_and_registers_only_the_new_instance() {
    let mut manager = PluginManager::new();
    let peer = plugin("second", "peer");
    manager.register(plugin("first", "old"));
    manager.register(peer.clone());
    manager.register(plugin("first", "new"));
    assert_eq!(peer.registrations.load(Ordering::SeqCst), 1);
    assert_eq!(manager.get("first").unwrap().meta().version, "new");
    assert_pair(&manager);
}

#[test]
fn failed_registration_never_publishes_partial_contributions() {
    let mut manager = PluginManager::new();
    manager.register(plugin("first", "new"));
    manager.register(plugin("second", "peer"));
    for name in ["first", "third"] {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            manager.register(plugin(name, "broken"));
        }));
        assert!(result.is_err());
        assert!(manager.get("third").is_none());
        assert_eq!(manager.get("first").unwrap().meta().version, "new");
        assert_pair(&manager);
    }
}
