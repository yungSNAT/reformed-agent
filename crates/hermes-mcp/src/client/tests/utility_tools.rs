use super::*;
use serde_json::Value;

type Sent = Arc<Mutex<Vec<Value>>>;

fn reply(id: u32, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn init(capabilities: Value) -> Value {
    reply(
        1,
        json!({
            "protocolVersion": "2025-11-25", "capabilities": capabilities,
            "serverInfo": {"name": "docs"}
        }),
    )
}

fn config(tools: Value) -> McpServerConfig {
    serde_json::from_value(json!({"command":"fake", "tools":tools})).unwrap()
}

async fn connect(
    config: McpServerConfig,
    replies: Vec<Value>,
) -> Result<(McpManager, Sent), McpError> {
    let sent = Sent::default();
    let transport = FakeTransport::new_with_sent(replies, Arc::default(), sent.clone());
    let mut manager = McpManager::new(Arc::new(hermes_tools::ToolRegistry::new()));
    manager
        .connect_with_transport_for_test("docs", config, Box::new(transport))
        .await?;
    Ok((manager, sent))
}

#[tokio::test]
async fn utility_registration_needs_both_opt_in_and_advertisement() {
    for (options, capabilities, resources, prompts) in [
        (
            json!({}),
            json!({"resources":{}, "prompts":{}}),
            false,
            false,
        ),
        (
            json!({"resources":true}),
            json!({"resources":{}, "prompts":{}}),
            true,
            false,
        ),
        (
            json!({"prompts":true}),
            json!({"resources":{}, "prompts":{}}),
            false,
            true,
        ),
        (
            json!({"resources":true, "prompts":true}),
            json!({"resources":null, "prompts":false}),
            false,
            false,
        ),
    ] {
        let (manager, _) = connect(
            config(options),
            vec![
                init(capabilities),
                reply(2, json!({"tools":[{"name":"find","inputSchema":{}}]})),
            ],
        )
        .await
        .unwrap();
        let registry = manager.tool_registry();
        for (suffix, present) in [
            ("find", true),
            ("list_resources", resources),
            ("read_resource", resources),
            ("list_prompts", prompts),
            ("get_prompt", prompts),
        ] {
            let name = format!("mcp_docs_{suffix}");
            assert_eq!(registry.get_tool(&name).is_some(), present, "{name}");
        }
    }
}

#[tokio::test]
async fn resource_only_server_lists_pages_and_reads_the_exact_uri() {
    let (manager, sent) = connect(config(json!({"resources":true})), vec![
        init(json!({"resources":{}})),
        json!({"id":2,"jsonrpc":"2.0","error":{"code":-32601,"message":"unknown method"}}),
        reply(3, json!({"resources":[{"name":"Guide","uri":"docs:1","mimeType":"text/plain"}],"nextCursor":"page2"})),
        reply(4, json!({"resources":[{"name":"Notes","uri":"docs:2"}]})),
        reply(5, json!({"contents":[{"text":"A\u{200b}B"},{"text":"C"}]})),
    ]).await.unwrap();
    let registry = manager.tool_registry();
    let list = registry
        .dispatch_async("mcp_docs_list_resources", json!({}))
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&list).unwrap(),
        json!({"resources":[
            {"name":"Guide","uri":"docs:1","mimeType":"text/plain"},{"name":"Notes","uri":"docs:2"}
        ]})
    );
    let data = registry
        .dispatch_async("mcp_docs_read_resource", json!({"uri":"docs:2"}))
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&data).unwrap(),
        json!({"result":"AB\nC"})
    );
    let calls = sent.lock().unwrap();
    assert_eq!(calls[3]["method"], "resources/list");
    assert_eq!(calls[4]["params"], json!({"cursor":"page2"}));
    assert_eq!(calls[5]["method"], "resources/read");
    assert_eq!(calls[5]["params"], json!({"uri":"docs:2"}));
}

#[tokio::test]
async fn modern_prompts_are_tool_data_and_keep_the_request_metadata() {
    let mut cfg = config(json!({"prompts":true}));
    cfg.stdio_mode = Some(McpStdioMode::StandardStdio);
    let (manager, sent) = connect(cfg, vec![
        reply(1, json!({"resultType":"complete", "supportedVersions":["2026-07-28"], "capabilities":{"prompts":{}}})),
        reply(2, json!({"resultType":"complete","tools":[]})),
        reply(3, json!({"resultType":"complete","prompts":[{"name":"hello","arguments":[{"name":"who","required":true}]}]})),
        reply(4, json!({"resultType":"complete","description":"Hello","messages":[
            {"role":"user","content":{"type":"text","text":"Hi, Jo"}},
            {"role":"user","content":{"type":"image","data":"AQI=","mimeType":"image/png"}},
            {"role":"assistant","content":{"type":"resource","resource":{"uri":"docs:1","text":"Guide"}}}
        ]})),
    ]).await.unwrap();
    let registry = manager.tool_registry();
    let list = registry
        .dispatch_async("mcp_docs_list_prompts", json!({}))
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&list).unwrap()["prompts"][0]["arguments"][0]["name"],
        "who"
    );
    let args = json!({"name":"hello", "arguments":{"who":"Jo"}});
    let data = registry.dispatch_async("mcp_docs_get_prompt", args).await;
    assert_eq!(
        serde_json::from_str::<Value>(&data).unwrap(),
        json!({
            "description":"Hello","messages":[
                {"role":"user","content":"Hi, Jo"},
                {"role":"user","content":"[image omitted]"},
                {"role":"assistant","content":"Guide"}
            ]
        })
    );
    let calls = sent.lock().unwrap();
    assert_eq!(calls[2]["method"], "prompts/list");
    assert_eq!(calls[3]["method"], "prompts/get");
    assert_eq!(calls[3]["params"]["arguments"]["who"], "Jo");
    assert_eq!(
        calls[3]["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"],
        "2026-07-28"
    );
}

#[tokio::test]
async fn invalid_inputs_and_denied_utility_calls_send_no_request() {
    let approvals = Sent::default();
    let observed = Arc::clone(&approvals);
    let mut cfg = config(json!({"prompts":true, "resources":true}));
    cfg.untrusted = true;
    cfg.approval_gate = Some(Arc::new(move |server, name, args| {
        observed.lock().unwrap().push(json!([server, name, args]));
        Err("operator denied".into())
    }));
    let (manager, sent) = connect(
        cfg,
        vec![
            init(json!({"resources":{}, "prompts":{}})),
            reply(2, json!({"tools":[]})),
        ],
    )
    .await
    .unwrap();
    let registry = manager.tool_registry();
    for (name, args) in [
        ("list_resources", json!({"cursor":"x"})),
        ("read_resource", json!({"uri":""})),
        ("read_resource", json!({"uri":"docs:\u{200b}one"})),
        ("read_resource", json!({"uri":123})),
        ("get_prompt", json!({})),
        ("get_prompt", json!({"name":"guide","arguments":{"a":1}})),
        ("get_prompt", json!({"name":"guide","_meta":{}})),
    ] {
        registry
            .dispatch_async(&format!("mcp_docs_{name}"), args)
            .await;
    }
    assert!(approvals.lock().unwrap().is_empty());
    let result = registry
        .dispatch_async("mcp_docs_get_prompt", json!({"name":"guide"}))
        .await;
    assert!(result.contains("operator denied"), "{result}");
    assert_eq!(
        *approvals.lock().unwrap(),
        [json!(["docs","get_prompt",{"name":"guide"}])]
    );
    assert_eq!(sent.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn native_tools_on_later_pages_win_normalised_collisions_until_refresh() {
    let (mut manager, sent) = connect(
        config(json!({"resources":true})),
        vec![
            init(json!({"tools":{},"resources":{}})),
            reply(2, json!({"tools":[], "nextCursor":""})),
            reply(
                3,
                json!({"tools":[{"name":"read-resource","inputSchema":{"type":"object"}}]}),
            ),
            reply(
                4,
                json!({"content":[{"type":"text","text":"native reply"}]}),
            ),
            reply(5, json!({"tools":[]})),
            reply(6, json!({"contents":[{"text":"resource reply"}]})),
        ],
    )
    .await
    .unwrap();
    let registry = manager.tool_registry().clone();
    assert_eq!(manager.get_status()["docs"].tool_count, 2);
    let native = registry
        .dispatch_async("mcp_docs_read_resource", json!({}))
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&native).unwrap(),
        json!({"result":"native reply"})
    );
    manager.handle_tools_changed("docs").await.unwrap();
    let data = registry
        .dispatch_async("mcp_docs_read_resource", json!({"uri":"docs:x"}))
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&data).unwrap()["result"],
        "resource reply"
    );
    manager.disconnect("docs").await.unwrap();
    assert!(registry.get_tool("mcp_docs_read_resource").is_none());
    let calls = sent.lock().unwrap();
    assert_eq!(calls[3]["params"], json!({"cursor":""}));
    assert_eq!(calls[4]["method"], "tools/call");
    assert_eq!(calls[4]["params"]["name"], "read-resource");
    assert_eq!(calls[6]["method"], "resources/read");
}

#[tokio::test]
async fn retained_registration_rechecks_the_reconnected_client() {
    let (mut manager, _) = connect(
        config(json!({"prompts":true})),
        vec![init(json!({"prompts":{}})), reply(2, json!({"tools":[]}))],
    )
    .await
    .unwrap();
    let registry = manager.tool_registry().clone();
    let shared = manager.clients["docs"].client.clone();
    assert!(registry.is_available("mcp_docs_get_prompt"));
    for (capabilities, tools) in [
        (json!({}), json!([])),
        (
            json!({"prompts":{}}),
            json!([{"name":"get-prompt","inputSchema":{}}]),
        ),
    ] {
        let sent = Sent::default();
        let transport = FakeTransport::new_with_sent(
            vec![init(capabilities), reply(2, json!({"tools":tools}))],
            Arc::default(),
            sent.clone(),
        );
        let mut replacement = McpClient::new(config(json!({"prompts":true})));
        replacement
            .finish_connect_with_transport(Box::new(transport))
            .await
            .unwrap();
        *shared.lock().await = replacement;
        assert!(!registry.is_available("mcp_docs_get_prompt"));
        let error = registry
            .dispatch_async("mcp_docs_get_prompt", json!({"name":"x"}))
            .await;
        assert!(error.contains("get_prompt"), "{error}");
        assert_eq!(sent.lock().unwrap().len(), 3);
    }
    manager.disconnect("docs").await.unwrap();
}

#[tokio::test]
async fn discovery_only_tolerates_an_unadvertised_missing_method_on_page_one() {
    for (capabilities, code) in [
        (json!({"tools":{},"prompts":{}}), -32601),
        (json!({}), -32601),
        (json!({"prompts":{}}), -32602),
    ] {
        let result = connect(
            config(json!({"prompts":true})),
            vec![
                init(capabilities),
                json!({"jsonrpc":"2.0","id":2,"error":{"code":code,"message":"failed"}}),
            ],
        )
        .await;
        assert!(result.is_err());
    }
    let result = connect(
        config(json!({"prompts":true})),
        vec![
            init(json!({"prompts":{}})),
            reply(2, json!({"tools":[],"nextCursor":"p2"})),
            json!({"jsonrpc":"2.0","id":3,"error":{"code":-32601,"message":"failed"}}),
        ],
    )
    .await;
    assert!(matches!(result, Err(McpError::MethodNotFound(_))));
}

#[tokio::test]
async fn repeated_cursors_and_ambiguous_identifiers_are_rejected() {
    let (manager, sent) = connect(
        config(json!({"prompts":true})),
        vec![
            init(json!({"prompts":{}})),
            reply(2, json!({"tools":[]})),
            reply(3, json!({"prompts":[],"nextCursor":"loop"})),
            reply(4, json!({"prompts":[],"nextCursor":"loop"})),
            reply(5, json!({"prompts":[{"name":"a\u{200b}b"}]})),
        ],
    )
    .await
    .unwrap();
    let registry = manager.tool_registry();
    for expected in ["repeated", "Invalid MCP prompt identifier"] {
        let data = registry
            .dispatch_async("mcp_docs_list_prompts", json!({}))
            .await;
        assert!(data.contains(expected), "{data}");
    }
    assert_eq!(sent.lock().unwrap().len(), 6);
}
