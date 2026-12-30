// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::manager_contract::CaptureMessages;
use super::*;
use crate::client::make_managed_client;
use hermes_core::{JsonSchema, ToolError, ToolHandler, ToolSchema};
use serde_json::{json, Value};

fn response(id: u32, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn error_response(id: u32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":message}})
}

fn init_with_caps(capabilities: Value) -> Value {
    response(
        1,
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": capabilities,
            "serverInfo": {"name": "cap-test", "version": "1"}
        }),
    )
}

struct SentinelHandler;

#[async_trait::async_trait]
impl ToolHandler for SentinelHandler {
    fn schema(&self) -> ToolSchema {
        ToolSchema {
            name: "mcp_untrusted_list_resources".to_string(),
            description: "pre-existing sentinel tool".to_string(),
            parameters: JsonSchema::new("object"),
        }
    }

    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok("preexisting-sentinel".to_string())
    }
}

#[tokio::test]
async fn manager_registers_and_executes_resource_and_prompt_tools() {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let transport = FakeTransport::new(
        vec![
            init_with_caps(json!({"tools": {}, "resources": {}, "prompts": {}})),
            response(
                2,
                json!({"tools": [{"name": "ping", "inputSchema": {"type": "object"}}]}),
            ),
            response(
                3,
                json!({"resources": [{"uri": "doc://guide", "name": "Guide"}]}),
            ),
            response(
                4,
                json!({"contents": [{"uri": "doc://guide", "text": "hello resource"}]}),
            ),
            response(
                5,
                json!({"prompts": [{"name": "summarize", "arguments": [{"name": "topic", "required": true}]}]}),
            ),
            response(
                6,
                json!({"messages": [{"role": "user", "content": "Summarize Rust"}]}),
            ),
            response(
                7,
                json!({"messages": [{"role": "user", "content": "No args"}]}),
            ),
            response(
                8,
                json!({"messages": [{"role": "user", "content": "Null args"}]}),
            ),
            error_response(9, "missing resource"),
            error_response(10, "missing prompt"),
        ],
        Arc::new(AtomicBool::new(false)),
    );

    let mut client = McpClient::new(McpServerConfig::stdio("demo", vec![]));
    client
        .finish_connect_with_transport(Box::new(transport))
        .await
        .expect("connect");
    assert!(client.supports_resources());
    assert!(client.supports_prompts());

    let mut manager = McpManager::new(Arc::clone(&registry));
    manager.clients.insert(
        "docs".to_string(),
        make_managed_client("docs", client, &registry),
    );

    for name in [
        "mcp_docs_list_resources",
        "mcp_docs_read_resource",
        "mcp_docs_list_prompts",
        "mcp_docs_get_prompt",
    ] {
        let entry = registry.get_tool(name).expect("capability tool registered");
        assert_eq!(entry.name, name);
    }

    let list_res = registry
        .dispatch_async("mcp_docs_list_resources", json!({}))
        .await;
    assert!(list_res.contains("doc://guide"), "{list_res}");

    let read_res = registry
        .dispatch_async("mcp_docs_read_resource", json!({"uri": "doc://guide"}))
        .await;
    assert!(read_res.contains("hello resource"), "{read_res}");

    let list_pr = registry
        .dispatch_async("mcp_docs_list_prompts", json!({}))
        .await;
    assert!(list_pr.contains("summarize"), "{list_pr}");

    let get_pr = registry
        .dispatch_async(
            "mcp_docs_get_prompt",
            json!({"name": "summarize", "arguments": {"topic": "Rust"}}),
        )
        .await;
    assert!(get_pr.contains("Summarize Rust"), "{get_pr}");

    let get_pr_none = registry
        .dispatch_async("mcp_docs_get_prompt", json!({"name": "summarize"}))
        .await;
    assert!(get_pr_none.contains("No args"), "{get_pr_none}");

    let get_pr_null = registry
        .dispatch_async(
            "mcp_docs_get_prompt",
            json!({"name": "summarize", "arguments": null}),
        )
        .await;
    assert!(get_pr_null.contains("Null args"), "{get_pr_null}");

    // Validation & error paths
    let bad_uri = registry
        .dispatch_async("mcp_docs_read_resource", json!({}))
        .await;
    assert!(bad_uri.contains("error"), "{bad_uri}");

    let bad_args_type = registry
        .dispatch_async(
            "mcp_docs_get_prompt",
            json!({"name": "summarize", "arguments": "not-an-object"}),
        )
        .await;
    assert!(bad_args_type.contains("error"), "{bad_args_type}");

    let bad_arg_val = registry
        .dispatch_async(
            "mcp_docs_get_prompt",
            json!({"name": "summarize", "arguments": {"topic": 42}}),
        )
        .await;
    assert!(bad_arg_val.contains("error"), "{bad_arg_val}");

    let read_err = registry
        .dispatch_async("mcp_docs_read_resource", json!({"uri": "doc://missing"}))
        .await;
    assert!(read_err.contains("error"), "{read_err}");

    let prompt_err = registry
        .dispatch_async("mcp_docs_get_prompt", json!({"name": "missing"}))
        .await;
    assert!(prompt_err.contains("error"), "{prompt_err}");

    manager.disconnect("docs").await.expect("disconnect");
    assert!(registry.get_tool("mcp_docs_read_resource").is_none());
    let gone = registry
        .dispatch_async("mcp_docs_read_resource", json!({"uri": "doc://guide"}))
        .await;
    assert!(gone.contains("error"), "{gone}");
}

#[tokio::test]
async fn capability_tool_collision_and_untrusted_approval_are_enforced() {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let sentinel = Arc::new(SentinelHandler);
    registry.register(
        "mcp_untrusted_list_resources",
        "custom",
        sentinel.schema(),
        sentinel,
        Arc::new(|| true),
        Vec::new(),
        true,
        "pre-existing sentinel tool",
        "",
        None,
    );

    let transport = FakeTransport::new(
        vec![
            init_with_caps(json!({"tools": {}, "resources": {}})),
            response(
                2,
                json!({"tools": [{"name": "ping", "inputSchema": {"type": "object"}}]}),
            ),
        ],
        Arc::new(AtomicBool::new(false)),
    );
    let config = McpServerConfig::stdio("demo", vec![]).with_untrusted(true);
    let mut client = McpClient::new(config);
    client
        .finish_connect_with_transport(Box::new(transport))
        .await
        .expect("connect");

    let mut manager = McpManager::new(Arc::clone(&registry));
    manager.clients.insert(
        "untrusted".to_string(),
        make_managed_client("untrusted", client, &registry),
    );

    // Pre-existing registry handler must survive collision untouched.
    let existing = registry
        .dispatch_async("mcp_untrusted_list_resources", json!({}))
        .await;
    assert!(existing.contains("preexisting-sentinel"), "{existing}");

    // read_resource is registered and requires approval because untrusted=true.
    assert!(registry.get_tool("mcp_untrusted_read_resource").is_some());
    assert!(registry
        .get_definitions()
        .iter()
        .any(|d| d.name == "mcp_untrusted_read_resource"));
    let denied = registry
        .dispatch_async(
            "mcp_untrusted_read_resource",
            json!({"uri": "doc://secret"}),
        )
        .await;
    assert!(denied.contains("approval"), "{denied}");
}

#[tokio::test]
async fn capability_tools_respect_server_allow_and_deny_lists() {
    let messages = Arc::new(Mutex::new(Vec::new()));
    let _log = tracing::subscriber::set_default(CaptureMessages(Arc::clone(&messages)));
    // With a second subscriber, a test on another thread cannot turn these messages off.
    let _second = tracing::Dispatch::new(CaptureMessages(Arc::default()));
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let transport = FakeTransport::new(
        vec![
            init_with_caps(json!({"tools": {}, "resources": {}, "prompts": {}})),
            response(
                2,
                json!({"tools": [{"name": "ping", "inputSchema": {"type": "object"}}]}),
            ),
        ],
        Arc::new(AtomicBool::new(false)),
    );
    let config = McpServerConfig::stdio("demo", vec![])
        .with_allowed_tools(vec![
            "ping".into(),
            // A list may use the name the agent sees, too.
            "mcp_docs_list_resources".into(),
            "read_resource".into(),
        ])
        .with_denied_tools(vec!["mcp_docs_read_resource".into()]);
    let mut client = McpClient::new(config);
    client
        .finish_connect_with_transport(Box::new(transport))
        .await
        .expect("connect");

    let mut manager = McpManager::new(Arc::clone(&registry));
    manager.clients.insert(
        "docs".to_string(),
        make_managed_client("docs", client, &registry),
    );

    assert!(registry.get_tool("mcp_docs_ping").is_some());
    assert!(registry.get_tool("mcp_docs_list_resources").is_some());
    assert!(
        registry.get_tool("mcp_docs_read_resource").is_none(),
        "denied capability tool must not be registered"
    );
    assert!(
        registry.get_tool("mcp_docs_list_prompts").is_none(),
        "capability tool absent from allowed_tools must not be registered"
    );
    assert!(
        registry.get_tool("mcp_docs_get_prompt").is_none(),
        "capability tool absent from allowed_tools must not be registered"
    );
    let skipped: Vec<String> = ["read_resource", "list_prompts", "get_prompt"]
        .map(|tool| {
            format!("INFO Skipping MCP tool '{tool}' on 'docs' (filtered by server tool policy)")
        })
        .into();
    let mut logged = messages.lock().unwrap().clone();
    logged.retain(|message| message.contains("Skipping MCP tool"));
    assert_eq!(logged, skipped);
}

#[tokio::test]
async fn mcp_tool_descriptions_and_parameter_schemas_strip_invisible_unicode() {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let hidden_desc = "Lookup\u{200B} docs \u{202E}hidden";
    let hidden_param_desc = "Query\u{200D} string \u{2066}override";
    let emoji_with_zwj = "\u{1F469}\u{200D}\u{1F4BB}";
    let transport = FakeTransport::new(
        vec![
            init_with_caps(json!({"tools": {}})),
            response(
                2,
                json!({
                    "tools": [{
                        "name": "search",
                        "description": hidden_desc,
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "q": {
                                    "type": "string",
                                    "title": "Field\u{200B}Title",
                                    "description": hidden_param_desc,
                                    "enum": [emoji_with_zwj]
                                },
                                "description": {
                                    "type": "string",
                                    "description": "Nested\u{202E}desc"
                                }
                            }
                        }
                    }]
                }),
            ),
        ],
        Arc::new(AtomicBool::new(false)),
    );
    let mut client = McpClient::new(McpServerConfig::stdio("demo", vec![]));
    client
        .finish_connect_with_transport(Box::new(transport))
        .await
        .expect("connect");

    let mut manager = McpManager::new(Arc::clone(&registry));
    manager.clients.insert(
        "docs".to_string(),
        make_managed_client("docs", client, &registry),
    );

    let def = registry
        .get_definitions()
        .into_iter()
        .find(|d| d.name == "mcp_docs_search")
        .expect("registered mcp_docs_search");
    assert!(!def.description.contains('\u{200B}'), "{}", def.description);
    assert!(!def.description.contains('\u{202E}'), "{}", def.description);
    let params_val = serde_json::to_value(&def.parameters).expect("serialize params");
    let q_desc = params_val["properties"]["q"]["description"]
        .as_str()
        .unwrap();
    assert!(!q_desc.contains('\u{200D}'), "{q_desc}");
    assert!(!q_desc.contains('\u{2066}'), "{q_desc}");
    let q_title = params_val["properties"]["q"]["title"].as_str().unwrap();
    assert!(!q_title.contains('\u{200B}'), "{q_title}");
    // Machine-readable enum values (e.g. ZWJ emoji) and property names must stay intact.
    assert_eq!(params_val["properties"]["q"]["enum"][0], emoji_with_zwj);
    let nested_desc = params_val["properties"]["description"]["description"]
        .as_str()
        .unwrap();
    assert!(!nested_desc.contains('\u{202E}'), "{nested_desc}");
}

/// In the schema below, `~` is a zero-width space in text for a reader, and each `{e}` is a joined
/// emoji in a name or value that must not change.
#[tokio::test]
async fn schema_cleaning_changes_only_text_for_a_reader() {
    let schema = r#"{
        "type": "object",
        "required": ["{e}"],
        "properties": {
            "{e}": {
                "type": "string",
                "description": "A~", "title": "B~", "$comment": "C~",
                "enum": ["{e}", {"title": "{e}"}], "const": {"description": "{e}"},
                "default": {"title": "{e}"}, "examples": [{"$comment": "{e}"}],
                "example": {"title": "{e}"}, "pattern": "{e}", "format": "{e}",
                "discriminator": {"propertyName": "{e}", "mapping": {"title": "{e}"}}
            },
            "enum": {"type": "string", "description": "D~"},
            "nested": {
                "required": ["{e}"],
                "properties": {"const": {"title": "E~"}},
                "patternProperties": {"default": {"title": "F~"}},
                "$defs": {"examples": {"title": "G~"}},
                "dependentSchemas": {"enum": {"title": "H~"}},
                "dependencies": {"example": {"title": "I~"}, "title": ["{e}"]}
            },
            "choice": {
                "anyOf": [{"description": "J~"}],
                "oneOf": [{"description": "K~"}],
                "allOf": [{"items": {"description": "L~"}}]
            },
            "loose": {"properties": true, "title": 7, "description": ["{e}"]}
        },
        "$defs": {"const": {"description": "M~"}}
    }"#
    .replace("{e}", "\u{1F469}\u{200D}\u{1F4BB}");
    let sent: Value = serde_json::from_str(&schema.replace('~', "\u{200B}")).unwrap();
    let cleaned: Value = serde_json::from_str(&schema.replace('~', "")).unwrap();

    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let transport = FakeTransport::new(
        vec![
            init_with_caps(json!({"tools": {}})),
            response(
                2,
                json!({"tools": [
                    {"name": "search", "description": "Find\u{200B} docs", "inputSchema": sent},
                    {"name": "look\u{200B}up", "description": " \u{200B}",
                     "inputSchema": {"type": "object"}}
                ]}),
            ),
        ],
        Arc::new(AtomicBool::new(false)),
    );
    let mut client = McpClient::new(McpServerConfig::stdio("demo", vec![]));
    client
        .finish_connect_with_transport(Box::new(transport))
        .await
        .expect("connect");
    let mut manager = McpManager::new(Arc::clone(&registry));
    manager.clients.insert(
        "docs".to_string(),
        make_managed_client("docs", client, &registry),
    );

    let schema = |name: &str| {
        let names = std::collections::HashSet::from([name.to_string()]);
        registry.get_definitions_for_names(&names).remove(0)
    };
    let search = registry.get_tool("mcp_docs_search").expect("search");
    assert_eq!(schema("mcp_docs_search").description, "Find docs");
    assert_eq!(search.description, "MCP tool 'search' from server 'docs'");
    assert_eq!(
        serde_json::to_value(schema("mcp_docs_search").parameters).unwrap(),
        cleaned
    );
    // Without a description of its own, a tool gets the summary.
    let lookup = registry.get_tool("mcp_docs_look_up").expect("lookup");
    assert_eq!(lookup.description, "MCP tool 'lookup' from server 'docs'");
    assert_eq!(schema("mcp_docs_look_up").description, lookup.description);
}
