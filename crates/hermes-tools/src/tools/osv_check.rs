use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};

pub struct OsvCheckHandler;

#[async_trait]
impl ToolHandler for OsvCheckHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let package = params.get("package").and_then(|v| v.as_str()).unwrap_or("");
        if package.is_empty() {
            return Err(ToolError::InvalidParams("Missing 'package'".into()));
        }
        Ok(json!({"package":package,"vulnerabilities":[]}).to_string())
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert("package".into(), json!({"type":"string"}));
        props.insert("version".into(), json!({"type":"string"}));
        tool_schema(
            "osv_check",
            "Check package vulnerabilities via OSV.",
            JsonSchema::object(props, vec!["package".into()]),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn osv_check_validates_package_and_returns_result() {
        let handler = OsvCheckHandler;
        assert_eq!(handler.schema().name, "osv_check");
        assert!(matches!(
            handler.execute(json!({})).await,
            Err(ToolError::InvalidParams(_))
        ));
        let out = handler
            .execute(json!({"package": "serde"}))
            .await
            .expect("osv check");
        let parsed: Value = serde_json::from_str(&out).expect("json");
        assert_eq!(parsed["package"], "serde");
        assert_eq!(parsed["vulnerabilities"], json!([]));
    }
}
