//! Exposes an MCP server's advertised resources and prompts as callable tools
//! in `ToolRegistry` alongside the server's regular tools.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use hermes_core::{JsonSchema, ToolError, ToolHandler, ToolSchema};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use tracing::warn;

use crate::McpError;

use super::{
    mcp_registered_tool_name, mcp_toolset_name, McpClient, McpServerConfig, PromptInfo,
    ResourceInfo, SharedMcpClient, ToolRegistry,
};

#[derive(Debug, Clone, Copy)]
enum CapabilityOp {
    ListResources,
    ReadResource,
    ListPrompts,
    GetPrompt,
}

impl CapabilityOp {
    const fn suffix(self) -> &'static str {
        match self {
            Self::ListResources => "list_resources",
            Self::ReadResource => "read_resource",
            Self::ListPrompts => "list_prompts",
            Self::GetPrompt => "get_prompt",
        }
    }

    fn schema(self, registered_name: String, server_name: &str) -> ToolSchema {
        let (description, raw_params) = self.description_and_params(server_name);
        ToolSchema {
            name: registered_name,
            description,
            parameters: parse_capability_schema(raw_params),
        }
    }

    fn description_and_params(self, server_name: &str) -> (String, Value) {
        match self {
            Self::ListResources => (
                format!("List available MCP resources from server '{server_name}'"),
                cursor_schema("list_resources"),
            ),
            Self::ReadResource => (
                format!("Read an MCP resource by URI from server '{server_name}'"),
                json!({
                    "type": "object",
                    "properties": {"uri": {"type": "string", "description": "Resource URI returned by list_resources"}},
                    "required": ["uri"]
                }),
            ),
            Self::ListPrompts => (
                format!("List available MCP prompts from server '{server_name}'"),
                cursor_schema("list_prompts"),
            ),
            Self::GetPrompt => (
                format!("Render an MCP prompt from server '{server_name}'"),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "Prompt name returned by list_prompts"},
                        "arguments": {"type": "object", "description": "Optional string arguments for the prompt"}
                    },
                    "required": ["name"]
                }),
            ),
        }
    }
}

fn cursor_schema(operation: &str) -> Value {
    json!({
        "type": "object",
        "properties": {"cursor": {"type": "string", "description": format!("Optional pagination cursor returned by a previous {operation} call")}},
        "required": []
    })
}

fn parse_capability_schema(raw_params: Value) -> JsonSchema {
    match serde_json::from_value(raw_params) {
        Ok(schema) => schema,
        Err(_) => JsonSchema::new("object"),
    }
}

struct RegisteredMcpCapabilityTool {
    client: SharedMcpClient,
    server_name: String,
    op: CapabilityOp,
    schema: ToolSchema,
    available: Arc<AtomicBool>,
    untrusted: bool,
    approval_gate: Option<crate::boundary::McpApprovalGate>,
}

fn required_string<'a>(params: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::InvalidParams(format!("missing required string '{key}'")))
}

fn optional_cursor(params: &Value) -> Result<Option<&str>, ToolError> {
    let Some(raw) = params.get("cursor").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let trimmed = raw
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ToolError::InvalidParams("'cursor' must be a non-empty string".into()))?;
    Ok(Some(trimmed))
}

fn optional_string_map(params: &Value) -> Result<Option<HashMap<String, String>>, ToolError> {
    let Some(raw) = params.get("arguments") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let obj = raw
        .as_object()
        .ok_or_else(|| ToolError::InvalidParams("'arguments' must be an object".to_string()))?;
    let mut map = HashMap::with_capacity(obj.len());
    for (k, v) in obj {
        let s = v.as_str().ok_or_else(|| {
            ToolError::InvalidParams(format!("prompt argument '{k}' must be a string"))
        })?;
        map.insert(k.clone(), s.to_string());
    }
    Ok(Some(map))
}

async fn execute_capability_op(
    client: &mut McpClient,
    op: CapabilityOp,
    params: &Value,
) -> Result<Value, ToolError> {
    match op {
        CapabilityOp::ListResources => list_resources_value(client, params).await,
        CapabilityOp::ReadResource => {
            let uri = required_string(params, "uri")?;
            client.read_resource(uri).await.map_err(map_err)
        }
        CapabilityOp::ListPrompts => list_prompts_value(client, params).await,
        CapabilityOp::GetPrompt => {
            let name = required_string(params, "name")?;
            let args = optional_string_map(params)?;
            let res = client
                .get_prompt(name, args.unwrap_or_default())
                .await
                .map_err(map_err)?;
            Ok(json!(res))
        }
    }
}

async fn list_resources_value(client: &mut McpClient, params: &Value) -> Result<Value, ToolError> {
    match optional_cursor(params)? {
        Some(cursor) => {
            list_page_with_cursor::<ResourceInfo>(client, "resources/list", "resources", cursor)
                .await
                .map_err(map_err)
        }
        None => Ok(json!(client.list_resources().await.map_err(map_err)?)),
    }
}

async fn list_prompts_value(client: &mut McpClient, params: &Value) -> Result<Value, ToolError> {
    match optional_cursor(params)? {
        Some(cursor) => {
            list_page_with_cursor::<PromptInfo>(client, "prompts/list", "prompts", cursor)
                .await
                .map_err(map_err)
        }
        None => Ok(json!(client.list_prompts().await.map_err(map_err)?)),
    }
}

async fn list_page_with_cursor<T: DeserializeOwned + Serialize>(
    client: &mut McpClient,
    method: &str,
    field: &str,
    cursor: &str,
) -> Result<Value, McpError> {
    client.recover_modern_stdio().await?;
    let timeout = client.connect_timeout;
    let params = json!({ "cursor": cursor });
    let mut page = if client.uses_modern_protocol() {
        client.send_modern_request(method, params, timeout).await?
    } else {
        tokio::time::timeout(timeout, client.send_legacy_request(method, params))
            .await
            .map_err(|_| {
                McpError::ConnectionError(format!(
                    "MCP {method} timed out after {:.1}s",
                    timeout.as_secs_f64()
                ))
            })??
    };
    let values = page
        .get_mut(field)
        .ok_or_else(|| McpError::Serialization(format!("MCP {method} response missing {field}")))?;
    let items: Vec<T> = serde_json::from_value(values.take())
        .map_err(|err| McpError::Serialization(err.to_string()))?;
    build_paginated_page_value(field, items, page.get("nextCursor"), method)
}

fn build_paginated_page_value<T: Serialize>(
    field: &str,
    items: Vec<T>,
    next_cursor: Option<&Value>,
    method: &str,
) -> Result<Value, McpError> {
    match next_cursor {
        None | Some(Value::Null) => Ok(json!({ field: items })),
        Some(Value::String(next)) if !next.trim().is_empty() => {
            Ok(json!({ field: items, "nextCursor": next }))
        }
        _ => Err(McpError::Serialization(format!(
            "MCP {method} returned an invalid nextCursor"
        ))),
    }
}

#[async_trait::async_trait]
impl ToolHandler for RegisteredMcpCapabilityTool {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        if !self.available.load(Ordering::SeqCst) {
            return Err(ToolError::NotFound(crate::boundary::sanitize_model_text(
                &self.schema.name,
            )));
        }
        crate::boundary::enforce_untrusted_mcp_approval(
            &self.server_name,
            self.op.suffix(),
            &params,
            self.untrusted,
            self.approval_gate.as_ref(),
        )?;
        let mut client = self.client.lock().await;
        let value = execute_capability_op(&mut client, self.op, &params).await?;
        let sanitized = crate::boundary::sanitize_model_value(value);
        Ok(match sanitized {
            Value::String(text) => text,
            other => other.to_string(),
        })
    }

    fn schema(&self) -> ToolSchema {
        self.schema.clone()
    }
}

fn map_err(err: McpError) -> ToolError {
    ToolError::ExecutionFailed(crate::boundary::sanitize_model_text(&err.to_string()))
}

fn supported_capability_ops(supports_resources: bool, supports_prompts: bool) -> Vec<CapabilityOp> {
    let mut ops = Vec::with_capacity(4);
    if supports_resources {
        ops.push(CapabilityOp::ListResources);
        ops.push(CapabilityOp::ReadResource);
    }
    if supports_prompts {
        ops.push(CapabilityOp::ListPrompts);
        ops.push(CapabilityOp::GetPrompt);
    }
    ops
}

#[allow(clippy::too_many_arguments)]
pub(super) fn register_mcp_capability_tools(
    registry: &ToolRegistry,
    server_name: &str,
    config: &McpServerConfig,
    client: SharedMcpClient,
    available: Arc<AtomicBool>,
    supports_resources: bool,
    supports_prompts: bool,
    seen: &mut HashSet<String>,
) -> Vec<String> {
    let toolset_name = mcp_toolset_name(server_name);
    let mut registered = Vec::new();
    for op in supported_capability_ops(supports_resources, supports_prompts) {
        let registered_name = mcp_registered_tool_name(server_name, op.suffix());
        if !seen.insert(registered_name.clone()) || registry.get_tool(&registered_name).is_some() {
            warn!("Skipping duplicate MCP capability tool '{registered_name}' on '{server_name}'");
            continue;
        }
        let schema = op.schema(registered_name.clone(), server_name);
        let summary = schema.description.clone();
        let handler = Arc::new(RegisteredMcpCapabilityTool {
            client: Arc::clone(&client),
            server_name: server_name.to_string(),
            op,
            schema,
            available: Arc::clone(&available),
            untrusted: config.untrusted,
            approval_gate: config.approval_gate.clone(),
        });
        let avail_flag = Arc::clone(&available);
        registry.register(
            &registered_name,
            &toolset_name,
            handler.schema(),
            handler,
            Arc::new(move || avail_flag.load(Ordering::SeqCst)),
            Vec::new(),
            true,
            summary,
            "mcp",
            None,
        );
        registered.push(registered_name);
    }
    registered
}

#[cfg(test)]
mod tests {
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
            optional_cursor(&json!({"cursor": " page-2 "})).expect("trimmed cursor"),
            Some("page-2")
        );
        assert!(optional_cursor(&json!({"cursor": "   "})).is_err());
        assert!(optional_cursor(&json!({"cursor": 123})).is_err());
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
            assert_eq!(schema.parameters.required, Some(vec![]));
        }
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
        let res = list_resources_value(&mut client, &json!({"cursor": "page-2"}))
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
        assert_eq!(reqs[0]["params"]["cursor"], "page-2");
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
        let page =
            list_page_with_cursor::<ResourceInfo>(&mut modern, "resources/list", "resources", "m1")
                .await
                .expect("modern paged resources");
        assert_eq!(page["resources"][0]["uri"], "doc://m");
        assert_eq!(page["nextCursor"], "m2");

        let (mut slow, _) = stub_client(vec![], Duration::from_millis(200)).await;
        slow.connect_timeout = Duration::from_millis(20);
        let err =
            list_page_with_cursor::<ResourceInfo>(&mut slow, "resources/list", "resources", "t1")
                .await
                .expect_err("slow page times out");
        assert!(matches!(err, McpError::ConnectionError(m) if m.contains("timed out")));
    }
}
