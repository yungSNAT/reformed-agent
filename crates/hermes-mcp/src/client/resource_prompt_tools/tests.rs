use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::transport::McpTransport;

struct StubTransport {
    responses: Mutex<VecDeque<Value>>,
    sent: Arc<Mutex<Vec<Value>>>,
    delay: Duration,
}

#[async_trait::async_trait]
impl McpTransport for StubTransport {
    async fn start(&mut self) -> Result<(), McpError> {
        Ok(())
    }
    async fn send(&mut self, message: Value) -> Result<(), McpError> {
        self.sent.lock().expect("lock sent log").push(message);
        Ok(())
    }
    async fn receive(&mut self) -> Result<Value, McpError> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        self.responses
            .lock()
            .expect("lock stub responses")
            .pop_front()
            .ok_or(McpError::ConnectionClosed)
    }
    async fn close(&mut self) -> Result<(), McpError> {
        Ok(())
    }
}

fn rpc_ok(id: u64, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

async fn stub_client(
    responses: Vec<Value>,
    delay: Duration,
) -> (McpClient, Arc<Mutex<Vec<Value>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let mut transport = StubTransport {
        responses: Mutex::new(VecDeque::from(responses)),
        sent: Arc::clone(&sent),
        delay,
    };
    transport.start().await.expect("start stub transport");
    let mut client = McpClient::new(McpServerConfig::stdio("demo", vec![]));
    client.transport = Some(Box::new(transport));
    client.connected = true;
    (client, sent)
}

#[test]
fn required_string_optional_cursor_and_schema_validation() {
    assert_eq!(
        required_string(&json!({"uri": " doc://a "}), "uri").expect("required uri"),
        "doc://a"
    );
    assert!(required_string(&json!({"uri": "   "}), "uri").is_err());
    assert!(required_string(&json!({}), "uri").is_err());
    assert_eq!(optional_cursor(&json!({})).expect("absent cursor"), None);
    assert_eq!(
        optional_cursor(&json!({"cursor": null})).expect("null cursor"),
        None
    );
    assert_eq!(
        optional_cursor(&json!({"cursor": " page-2 "})).expect("opaque cursor"),
        Some(" page-2 ")
    );
    assert!(optional_cursor(&json!({"cursor": "   "})).is_err());
    assert!(optional_cursor(&json!({"cursor": 123})).is_err());
    assert!(page_params(&json!({"paginated": 1})).is_err());
    assert_eq!(page_params(&json!({"paginated": false})).unwrap(), None);
    assert_eq!(optional_string_map(&json!({})).expect("absent args"), None);
    assert_eq!(
        optional_string_map(&json!({"arguments": null})).expect("null args"),
        None
    );
    let args = optional_string_map(&json!({"arguments": {"topic": "rust"}}))
        .expect("valid args")
        .expect("expected map");
    assert_eq!(args.get("topic").map(String::as_str), Some("rust"));
    assert!(optional_string_map(&json!({"arguments": 42})).is_err());
    assert!(optional_string_map(&json!({"arguments": {"topic": 42}})).is_err());
    assert_eq!(
        parse_capability_schema(json!("bad")).schema_type.as_deref(),
        Some("object")
    );
    for op in [CapabilityOp::ListResources, CapabilityOp::ListPrompts] {
        let schema = op.schema("tool".into(), "srv");
        let props = schema.parameters.properties.expect("schema properties");
        assert_eq!(props["cursor"]["type"], "string");
        assert_eq!(props["paginated"]["type"], "boolean");
        assert_eq!(schema.parameters.required, Some(vec![]));
    }
}

#[tokio::test]
async fn capability_tools_preserve_opaque_cursors_across_sanitisation() {
    for (op, field, raw) in [
        (CapabilityOp::ListResources, "resources", "p\u{200b}2"),
        (CapabilityOp::ListPrompts, "prompts", "mcp64:cDI"),
    ] {
        let (client, sent) = stub_client(
            vec![
                rpc_ok(
                    1,
                    json!({field: [{"name": "a\u{200b}b", "uri": "doc://a"}], "nextCursor": raw}),
                ),
                rpc_ok(2, json!({field: []})),
            ],
            Duration::ZERO,
        )
        .await;
        let handler = RegisteredMcpCapabilityTool {
            client: Arc::new(tokio::sync::Mutex::new(client)),
            server_name: "demo".into(),
            op,
            schema: op.schema("list".into(), "demo"),
            available: Arc::new(AtomicBool::new(true)),
            untrusted: false,
            approval_gate: None,
        };
        let page = handler.execute(json!({"paginated": true})).await.unwrap();
        assert!(!page.contains('\u{200b}'));
        let page: Value = serde_json::from_str(&page).unwrap();
        assert_eq!(page[field][0]["name"], "ab");
        assert_ne!(page["nextCursor"], raw);
        handler
            .execute(json!({"cursor": page["nextCursor"]}))
            .await
            .unwrap();
        assert_eq!(sent.lock().unwrap()[1]["params"]["cursor"], raw);
        handler.client.lock().await.disconnect().await.unwrap();
    }
}

#[test]
fn cursor_decoding_rejects_noncanonical_invalid_or_oversized_input() {
    for invalid in ["mcp64:", "mcp64:_w", "mcp64:!", "mcp64:cDI", "mcp64:IA"] {
        assert!(request_cursor(invalid, 16).is_err(), "{invalid}");
    }
    let raw = "mcp64:abc";
    let encoded = format!("mcp64:{}", URL_SAFE_NO_PAD.encode(raw));
    assert_eq!(request_cursor(&encoded, raw.len()).unwrap(), raw);
    assert!(request_cursor(&encoded, raw.len() - 1).is_err());
    assert!(request_cursor("1234", 3).is_err());
    assert_eq!(request_cursor("1234", 4).unwrap(), "1234");
}

#[tokio::test]
async fn request_first_page_then_follow_opaque_cursor() {
    let (mut client, sent) = stub_client(
        vec![
            rpc_ok(1, json!({"resources": [], "nextCursor": " next "})),
            rpc_ok(2, json!({"resources": []})),
            rpc_ok(3, json!({"prompts": []})),
        ],
        Duration::ZERO,
    )
    .await;
    let start = json!({"paginated": true});
    let first = list_resources_value(&mut client, &start).await.unwrap();
    let next = json!({"cursor": first["nextCursor"]});
    let last = list_resources_value(&mut client, &next).await.unwrap();
    assert_eq!(last, json!({"resources": []}));
    let prompts = list_prompts_value(&mut client, &start).await.unwrap();
    assert_eq!(prompts, json!({"prompts": []}));
    let requests = sent.lock().unwrap().clone();
    assert_eq!(requests[0]["params"], json!({}));
    assert_eq!(requests[1]["params"]["cursor"], " next ");
    assert_eq!(requests[2]["params"], json!({}));
    client.disconnect().await.unwrap();
}

#[tokio::test]
async fn list_resources_and_prompts_forward_cursor_and_validate_pages() {
    let (mut client, sent) = stub_client(
        vec![
            rpc_ok(
                1,
                json!({"resources": [{"uri": "doc://p2", "name": "P2"}], "nextCursor": "p3"}),
            ),
            rpc_ok(
                2,
                json!({"prompts": [{"name": "review"}], "nextCursor": null}),
            ),
            rpc_ok(
                3,
                json!({"resources": [{"uri": "doc://b", "name": "B"}], "nextCursor": "  "}),
            ),
            rpc_ok(4, json!({"wrong_key": []})),
            rpc_ok(5, json!({"prompts": "not-an-array"})),
        ],
        Duration::ZERO,
    )
    .await;
    let res = list_resources_value(&mut client, &json!({"cursor": " page-2 "}))
        .await
        .expect("paged resources");
    assert_eq!(res["resources"][0]["uri"], "doc://p2");
    assert_eq!(res["nextCursor"], "p3");
    let pr = list_prompts_value(&mut client, &json!({"cursor": "p-cur"}))
        .await
        .expect("paged prompts");
    assert_eq!(pr["prompts"][0]["name"], "review");
    assert!(pr.get("nextCursor").is_none());
    let reqs = sent.lock().expect("lock sent log").clone();
    assert_eq!(reqs[0]["method"], "resources/list");
    assert_eq!(reqs[0]["params"]["cursor"], " page-2 ");
    assert_eq!(reqs[1]["method"], "prompts/list");
    assert_eq!(reqs[1]["params"]["cursor"], "p-cur");
    assert!(list_resources_value(&mut client, &json!({"cursor": "c3"}))
        .await
        .is_err());
    assert!(list_resources_value(&mut client, &json!({"cursor": "c4"}))
        .await
        .is_err());
    assert!(list_prompts_value(&mut client, &json!({"cursor": "c5"}))
        .await
        .is_err());
    assert!(list_resources_value(&mut client, &json!({"cursor": 99}))
        .await
        .is_err());
    client.disconnect().await.expect("disconnect stub client");
}

#[tokio::test]
async fn list_page_with_cursor_handles_modern_protocol_and_timeout() {
    let (mut modern, _) = stub_client(
        vec![rpc_ok(
            1,
            json!({"resultType": "complete", "resources": [{"uri": "doc://m", "name": "M"}], "nextCursor": "m2"}),
        )],
        Duration::ZERO,
    )
    .await;
    modern.modern_http = true;
    let page = list_page::<ResourceInfo>(
        &mut modern,
        "resources/list",
        "resources",
        json!({"cursor":"m1"}),
    )
    .await
    .expect("modern paged resources");
    assert_eq!(page["resources"][0]["uri"], "doc://m");
    assert_eq!(page["nextCursor"], "m2");

    let (mut slow, _) = stub_client(vec![], Duration::from_millis(200)).await;
    slow.connect_timeout = Duration::from_millis(20);
    let err = list_page::<ResourceInfo>(
        &mut slow,
        "resources/list",
        "resources",
        json!({"cursor":"t1"}),
    )
    .await
    .expect_err("slow page times out");
    assert!(matches!(err, McpError::ConnectionError(m) if m.contains("timed out")));
}
