//! Resource and prompt operations share the native MCP registry and its policy.
use super::*;
use crate::boundary::sanitize_model_text;
use serde_json::json;

#[derive(Clone, Copy)]
pub(super) enum Utility {
    ListResources,
    ReadResource,
    ListPrompts,
    GetPrompt,
}

impl Utility {
    pub(super) const ALL: [Self; 4] = [
        Self::ListResources,
        Self::ReadResource,
        Self::ListPrompts,
        Self::GetPrompt,
    ];

    pub(super) fn enabled(self, families: McpToolFamilies) -> bool {
        match self {
            Self::ListResources | Self::ReadResource => families.resources,
            Self::ListPrompts | Self::GetPrompt => families.prompts,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::ListResources => "list_resources",
            Self::ReadResource => "read_resource",
            Self::ListPrompts => "list_prompts",
            Self::GetPrompt => "get_prompt",
        }
    }

    pub(super) fn schema(self, server: &str) -> ToolSchema {
        let (description, properties, required) = match self {
            Self::ListResources => ("List resources", json!({}), vec![]),
            Self::ReadResource => (
                "Read a resource by URI",
                json!({"uri":{"type":"string","minLength":1}}),
                vec!["uri"],
            ),
            Self::ListPrompts => ("List prompts", json!({}), vec![]),
            Self::GetPrompt => (
                "Get a prompt by name",
                json!({
                    "name":{"type":"string","minLength":1},
                    "arguments":{"type":"object","additionalProperties":{"type":"string"}}
                }),
                vec!["name"],
            ),
        };
        ToolSchema {
            name: self.name().into(),
            description: format!(
                "{description} from MCP server '{}'",
                sanitize_model_text(server)
            ),
            parameters: mcp_input_schema_to_json_schema(json!({
                "type":"object", "properties":properties, "required":required, "additionalProperties":false
            })),
        }
    }

    // Validate before approval. The shared schema check enforces required keys
    // but does not enforce property types or reject undeclared keys.
    pub(super) fn validate(self, params: &Value) -> Result<(), ToolError> {
        let invalid = || ToolError::InvalidParams(format!("Invalid arguments for {}", self.name()));
        let args = params.as_object().ok_or_else(invalid)?;
        let valid = match self {
            Self::ListResources | Self::ListPrompts => args.is_empty(),
            Self::ReadResource => args.len() == 1 && params["uri"].as_str().is_some_and(exact),
            Self::GetPrompt => {
                args.keys()
                    .all(|k| matches!(k.as_str(), "name" | "arguments"))
                    && params["name"].as_str().is_some_and(exact)
                    && args.get("arguments").is_none_or(|map| {
                        map.as_object()
                            .is_some_and(|m| m.iter().all(|(k, v)| exact(k) && v.is_string()))
                    })
            }
        };
        valid.then_some(()).ok_or_else(invalid)
    }
}

// Never display a sanitised identifier that would select a different item.
fn exact(id: &str) -> bool {
    !id.trim().is_empty() && sanitize_model_text(id) == id
}

pub(super) fn prompt_text<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let content = Value::deserialize(de)?;
    match content {
        Value::String(text) => Ok(text),
        block if block["type"] == "text" => block["text"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| serde::de::Error::custom("Missing prompt text")),
        block if block["type"] == "resource" => Ok(block["resource"]["text"]
            .as_str()
            .unwrap_or("[embedded resource omitted]")
            .to_owned()),
        block if block["type"] == "image" => Ok("[image omitted]".into()),
        block if block["type"] == "audio" => Ok("[audio omitted]".into()),
        _ => Err(serde::de::Error::custom("Unsupported MCP prompt content")),
    }
}

impl McpClient {
    pub(super) fn enabled_families(&self) -> McpToolFamilies {
        McpToolFamilies {
            resources: self.config.tools.resources && self.capabilities["resources"].is_object(),
            prompts: self.config.tools.prompts && self.capabilities["prompts"].is_object(),
        }
    }

    // Use the transport's own cancellation path for modern stdio.
    pub(super) async fn timed_request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        if self.uses_modern_protocol() {
            return self.send_modern_request(method, params, timeout).await;
        }
        let result = tokio::time::timeout(timeout, self.send_legacy_request(method, params))
            .await
            .unwrap_or_else(|_| Err(McpError::ConnectionError(format!("MCP {method} timed out"))));
        if self.connected
            && self.config.is_stdio()
            && matches!(result, Err(McpError::ConnectionError(_)))
        {
            self.abort_stdio();
        }
        result
    }

    /// Follow opaque cursors under one deadline. A partial native tool list
    /// cannot establish that a generated name is free.
    pub(super) async fn list_pages<T: serde::de::DeserializeOwned>(
        &mut self,
        method: &str,
        field: &str,
        timeout: Duration,
    ) -> Result<Vec<T>, McpError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut items = Vec::new();
        let mut seen = HashSet::new();
        let mut params = json!({});
        for _ in 0..50 {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(McpError::ConnectionError(format!("MCP {method} timed out")));
            }
            let mut page = match self.timed_request(method, params, remaining).await {
                // Some servers offer native tools without advertising them.
                // Only the first page of an unadvertised method is optional.
                Err(McpError::MethodNotFound(_))
                    if method == "tools/list"
                        && seen.is_empty()
                        && self.capabilities["tools"].is_null()
                        && !self.enabled_families().is_empty() =>
                {
                    return Ok(items);
                }
                other => other?,
            };
            let rows = page.get_mut(field).ok_or_else(|| {
                McpError::Serialization(format!("Missing {field} in {method} response"))
            })?;
            items.extend(
                serde_json::from_value::<Vec<T>>(rows.take())
                    .map_err(|e| McpError::Serialization(e.to_string()))?,
            );
            match page.get("nextCursor") {
                None | Some(Value::Null) => return Ok(items),
                Some(Value::String(cursor)) if seen.insert(cursor.clone()) => {
                    params = json!({"cursor": cursor});
                }
                _ => {
                    return Err(McpError::Serialization(format!(
                        "Invalid or repeated {method} cursor"
                    )))
                }
            }
        }
        Err(McpError::Serialization(format!(
            "Exceeded 50 pages for {method}"
        )))
    }

    pub(super) fn utility_available(&self, utility: Utility) -> bool {
        self.connected
            && utility.enabled(self.enabled_families())
            && !self
                .tools
                .iter()
                .any(|t| sanitize_mcp_name_component(&t.name) == utility.name())
    }

    pub(super) async fn run_utility(
        &mut self,
        utility: Utility,
        params: Value,
    ) -> Result<Value, McpError> {
        // Recovery can replace the negotiated capabilities and native tools.
        // Hold the same client lock from this check through the request.
        self.recover_stdio().await?;
        if !self.utility_available(utility) {
            return Err(McpError::MethodNotFound(utility.name().into()));
        }
        match utility {
            Utility::ListResources => {
                let resources = self.list_resources().await?;
                let mut rows = Vec::with_capacity(resources.len());
                for r in resources {
                    if !exact(&r.uri) {
                        return Err(McpError::Serialization("Invalid MCP resource URI".into()));
                    }
                    let mut row = json!({"uri":r.uri, "name":r.name});
                    if let Some(description) = r.description {
                        row["description"] = Value::String(description);
                    }
                    if let Some(mime) = r.mime_type {
                        row["mimeType"] = Value::String(mime);
                    }
                    rows.push(row);
                }
                Ok(json!({"resources":rows}))
            }
            Utility::ReadResource => {
                let result = self
                    .read_resource(params["uri"].as_str().unwrap_or_default())
                    .await?;
                let blocks = result["contents"].as_array().ok_or_else(|| {
                    McpError::Serialization("Missing MCP resource contents".into())
                })?;
                let mut parts = Vec::with_capacity(blocks.len());
                for block in blocks {
                    if let Some(text) = block["text"].as_str() {
                        parts.push(text);
                    } else if block["blob"].is_string() {
                        parts.push("[binary data omitted]");
                    } else {
                        return Err(McpError::Serialization(
                            "Invalid MCP resource content".into(),
                        ));
                    }
                }
                Ok(json!({"result":parts.join("\n")}))
            }
            Utility::ListPrompts => {
                let prompts = self.list_prompts().await?;
                if prompts
                    .iter()
                    .any(|p| !exact(&p.name) || p.arguments.iter().any(|a| !exact(&a.name)))
                {
                    return Err(McpError::Serialization(
                        "Invalid MCP prompt identifier".into(),
                    ));
                }
                Ok(json!({"prompts":prompts}))
            }
            Utility::GetPrompt => {
                let args = params
                    .get("arguments")
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|e| McpError::InvalidParams(e.to_string()))?
                    .unwrap_or_default();
                let result = self
                    .get_prompt(params["name"].as_str().unwrap_or_default(), args)
                    .await?;
                Ok(json!(result))
            }
        }
    }
}
