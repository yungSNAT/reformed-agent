use super::*;
use crate::client::make_managed_client;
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

#[tokio::test]
async fn manager_registers_and_executes_resource_and_prompt_tools() {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let transport = FakeTransport::new(
        vec![
            init_with_caps(json!({"tools": {}, "resources": {}, "prompts": {}})),
            // Duplicate tool name "list_resources" verifies collision guard skips cleanly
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
        let handler = registry.get_tool(name).expect("capability tool registered");
        assert_eq!(handler.schema().name, name);
    }

    let list_res = registry
        .get_tool("mcp_docs_list_resources")
        .unwrap()
        .execute(json!({}))
        .await
        .expect("list_resources");
    assert!(list_res.contains("doc://guide"), "{list_res}");

    let read_res = registry
        .get_tool("mcp_docs_read_resource")
        .unwrap()
        .execute(json!({"uri": "doc://guide"}))
        .await
        .expect("read_resource");
    assert!(read_res.contains("hello resource"), "{read_res}");

    let list_pr = registry
        .get_tool("mcp_docs_list_prompts")
        .unwrap()
        .execute(json!({}))
        .await
        .expect("list_prompts");
    assert!(list_pr.contains("summarize"), "{list_pr}");

    let get_pr = registry
        .get_tool("mcp_docs_get_prompt")
        .unwrap()
        .execute(json!({"name": "summarize", "arguments": {"topic": "Rust"}}))
        .await
        .expect("get_prompt with args");
    assert!(get_pr.contains("Summarize Rust"), "{get_pr}");

    let get_pr_none = registry
        .get_tool("mcp_docs_get_prompt")
        .unwrap()
        .execute(json!({"name": "summarize"}))
        .await
        .expect("get_prompt without args");
    assert!(get_pr_none.contains("No args"), "{get_pr_none}");

    let get_pr_null = registry
        .get_tool("mcp_docs_get_prompt")
        .unwrap()
        .execute(json!({"name": "summarize", "arguments": null}))
        .await
        .expect("get_prompt null args");
    assert!(get_pr_null.contains("Null args"), "{get_pr_null}");

    // Validation & error paths
    let bad_uri = registry
        .get_tool("mcp_docs_read_resource")
        .unwrap()
        .execute(json!({}))
        .await
        .expect_err("missing uri");
    assert!(matches!(bad_uri, hermes_core::ToolError::InvalidParams(_)));

    let bad_args_type = registry
        .get_tool("mcp_docs_get_prompt")
        .unwrap()
        .execute(json!({"name": "summarize", "arguments": "not-an-object"}))
        .await
        .expect_err("non-object arguments");
    assert!(matches!(
        bad_args_type,
        hermes_core::ToolError::InvalidParams(_)
    ));

    let bad_arg_val = registry
        .get_tool("mcp_docs_get_prompt")
        .unwrap()
        .execute(json!({"name": "summarize", "arguments": {"topic": 42}}))
        .await
        .expect_err("non-string arg value");
    assert!(matches!(
        bad_arg_val,
        hermes_core::ToolError::InvalidParams(_)
    ));

    let read_err = registry
        .get_tool("mcp_docs_read_resource")
        .unwrap()
        .execute(json!({"uri": "doc://missing"}))
        .await
        .expect_err("server error");
    assert!(matches!(
        read_err,
        hermes_core::ToolError::ExecutionFailed(_)
    ));

    let prompt_err = registry
        .get_tool("mcp_docs_get_prompt")
        .unwrap()
        .execute(json!({"name": "missing"}))
        .await
        .expect_err("server error");
    assert!(matches!(
        prompt_err,
        hermes_core::ToolError::ExecutionFailed(_)
    ));

    // Keep handle before disconnect to verify unavailable guard
    let read_handle = registry.get_tool("mcp_docs_read_resource").unwrap();
    manager.disconnect("docs").await.expect("disconnect");
    assert!(registry.get_tool("mcp_docs_read_resource").is_none());
    let gone = read_handle
        .execute(json!({"uri": "doc://guide"}))
        .await
        .expect_err("disconnected tool");
    assert!(matches!(gone, hermes_core::ToolError::NotFound(_)));
}

#[tokio::test]
async fn capability_tool_collision_and_untrusted_approval_are_enforced() {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let transport = FakeTransport::new(
        vec![
            init_with_caps(json!({"tools": {}, "resources": {}})),
            response(
                2,
                json!({"tools": [{"name": "list_resources", "inputSchema": {"type": "object"}}]}),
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

    // Server already exposed list_resources, so capability tool skips collision;
    // read_resource is registered and requires approval because untrusted=true.
    let read = registry
        .get_tool("mcp_untrusted_read_resource")
        .expect("read_resource registered");
    let denied = read
        .execute(json!({"uri": "doc://secret"}))
        .await
        .expect_err("untrusted without approval gate must fail");
    assert!(denied.to_string().contains("approval"), "{denied}");
}
