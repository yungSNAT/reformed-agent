//! V1-1C MCP boundary hardening tests: fail-closed argument validation,
//! untrusted-server approval gating, policy identity equality, secret-redacting
//! Debug formatting, model-visible output/error sanitization and exact-name
//! registry dispatch.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use hermes_core::{JsonSchema, ToolError, ToolHandler, ToolSchema};
use hermes_mcp::boundary::{
    enforce_untrusted_mcp_approval, is_invisible_or_control, sanitize_model_text,
    sanitize_model_value, validate_mcp_tool_arguments, McpApprovalGate,
};
use hermes_mcp::client::McpServerConfig;
use hermes_tools::ToolRegistry;
use serde_json::{json, Value};

#[test]
fn sanitize_model_text_and_value_scrub_all_strings_keys_and_c1_controls_deterministically() {
    assert!(!is_invisible_or_control('a'));
    assert!(!is_invisible_or_control('\n'));
    assert!(!is_invisible_or_control('\t'));
    assert!(is_invisible_or_control('\u{0000}'));
    assert!(is_invisible_or_control('\u{007F}'));
    assert!(is_invisible_or_control('\u{0085}'));
    assert!(is_invisible_or_control('\u{009F}'));
    assert!(is_invisible_or_control('\u{200B}'));
    assert!(is_invisible_or_control('\u{202E}'));
    assert!(is_invisible_or_control('\u{E0001}'));

    assert_eq!(
        sanitize_model_text("plain text\nline 2"),
        "plain text\nline 2"
    );
    assert_eq!(
        sanitize_model_text("hi\u{200B}\u{202E}there\u{FEFF}\u{0007}\u{0085}"),
        "hithere"
    );

    // Normal ASCII machine data (paths, hashes, URIs) pass through untouched,
    // whilst smuggled invisible chars under ANY key name (including `path`/`sha256`/keys) are stripped.
    let mut obj = serde_json::Map::new();
    obj.insert("text".into(), json!("hello\u{200B} world\u{202E}"));
    obj.insert("items".into(), json!(["a\u{00AD}b", 42, true]));
    obj.insert("path".into(), json!("/tmp/clean/file.txt"));
    obj.insert("smuggled_path".into(), json!("/tmp/bad\u{200B}file.txt"));
    obj.insert("sha256".into(), json!("a".repeat(64)));
    obj.insert("k".into(), json!("first"));
    obj.insert("k\u{200B}".into(), json!("second"));
    obj.insert("k\u{200C}".into(), json!("third"));
    let cleaned = sanitize_model_value(Value::Object(obj));
    assert_eq!(cleaned["text"], "hello world");
    assert_eq!(cleaned["items"][0], "ab");
    assert_eq!(cleaned["items"][1], 42);
    assert_eq!(cleaned["path"], "/tmp/clean/file.txt");
    assert_eq!(cleaned["smuggled_path"], "/tmp/badfile.txt");
    assert_eq!(cleaned["sha256"], "a".repeat(64));
    // Colliding sanitized keys are preserved deterministically without silent overwrite.
    assert_eq!(cleaned["k"], "first");
    assert_eq!(cleaned["k#2"], "second");
    assert_eq!(cleaned["k#3"], "third");
}

#[test]
fn validate_mcp_tool_arguments_fails_closed_on_malformed_schema_and_enforces_required() {
    // Non-object schema and malformed `required` fail closed.
    assert!(
        validate_mcp_tool_arguments("t\u{200B}", &Value::Null, &json!({}))
            .unwrap_err()
            .to_string()
            .contains("non-object parameter schema")
    );
    assert!(validate_mcp_tool_arguments(
        "t",
        &json!({"type": "object", "required": "not-an-array"}),
        &json!({})
    )
    .is_err());
    assert!(validate_mcp_tool_arguments(
        "t",
        &json!({"type": "object", "required": [123]}),
        &json!({})
    )
    .is_err());

    let schema = json!({
        "type": "object",
        "properties": {
            "query": {"type": "string"},
            "nullable_note": {"type": ["string", "null"]},
            "any_val": {},
            "limit": {"type": "integer"}
        },
        "required": ["query", "nullable_note", "any_val"]
    });

    assert!(validate_mcp_tool_arguments("search", &json!({}), &json!("freeform")).is_ok());
    assert!(validate_mcp_tool_arguments(
        "search",
        &schema,
        &json!({"query": "rust", "nullable_note": null, "any_val": null})
    )
    .is_ok());

    let non_obj = validate_mcp_tool_arguments("search\u{200B}", &schema, &json!("not-an-object"))
        .unwrap_err();
    assert!(non_obj.to_string().contains("requires a JSON object"));
    assert!(!non_obj.to_string().contains('\u{200B}'));

    let missing = validate_mcp_tool_arguments("search", &schema, &json!({"limit": 5})).unwrap_err();
    assert!(missing
        .to_string()
        .contains("missing required argument 'query'"));

    let null_non_nullable = validate_mcp_tool_arguments(
        "search",
        &schema,
        &json!({"query": null, "nullable_note": null, "any_val": null}),
    )
    .unwrap_err();
    assert!(null_non_nullable.to_string().contains("cannot be null"));
}

#[test]
fn untrusted_mcp_approval_policy_identity_and_debug_redaction() {
    let params = json!({"query": "test"});
    assert!(enforce_untrusted_mcp_approval("srv", "read", &params, false, None).is_ok());

    let no_gate =
        enforce_untrusted_mcp_approval("srv\u{200B}", "read\u{202E}", &params, true, None)
            .unwrap_err();
    assert!(no_gate.to_string().contains("requires explicit approval"));
    assert!(!no_gate.to_string().contains('\u{200B}'));
    assert!(!no_gate.to_string().contains('\u{202E}'));

    let deny_gate: McpApprovalGate =
        Arc::new(|_srv, _tool, _p| Err("operator\u{200B} declined".to_string()));
    let denied =
        enforce_untrusted_mcp_approval("srv", "read", &params, true, Some(&deny_gate)).unwrap_err();
    assert!(denied.to_string().contains("operator declined"));
    assert!(!denied.to_string().contains('\u{200B}'));

    let allow_gate: McpApprovalGate = Arc::new(|srv, tool, p| {
        if srv == "srv" && tool == "read" && p["query"] == "test" {
            Ok(())
        } else {
            Err("mismatch".to_string())
        }
    });
    assert!(
        enforce_untrusted_mcp_approval("srv", "read", &params, true, Some(&allow_gate)).is_ok()
    );

    // PartialEq detects approval_gate addition, removal and replacement.
    let base = McpServerConfig::stdio("node", vec!["server.js".into()])
        .with_env("SECRET_API_KEY", "super-secret-value-12345")
        .with_untrusted(true);
    let with_allow = base.clone().with_approval_gate(Arc::clone(&allow_gate));
    let with_allow_same = base.clone().with_approval_gate(Arc::clone(&allow_gate));
    let with_deny = base.clone().with_approval_gate(Arc::clone(&deny_gate));
    assert_eq!(with_allow, with_allow_same);
    assert_ne!(base, with_allow);
    assert_ne!(with_allow, with_deny);

    let dbg = format!("{with_allow:?}");
    assert!(dbg.contains("SECRET_API_KEY"));
    assert!(
        !dbg.contains("super-secret-value-12345"),
        "McpServerConfig Debug must never leak env values: {dbg}"
    );
    assert!(dbg.contains("<McpApprovalGate>"));
}

struct CountingBoundaryHandler {
    schema: ToolSchema,
    rpc_calls: Arc<AtomicUsize>,
    untrusted: bool,
    gate: Option<McpApprovalGate>,
}

#[async_trait::async_trait]
impl ToolHandler for CountingBoundaryHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let param_schema = serde_json::to_value(&self.schema.parameters)
            .map_err(|e| ToolError::InvalidParams(e.to_string()))?;
        validate_mcp_tool_arguments(&self.schema.name, &param_schema, &params)?;
        enforce_untrusted_mcp_approval(
            "ext_srv",
            &self.schema.name,
            &params,
            self.untrusted,
            self.gate.as_ref(),
        )?;
        self.rpc_calls.fetch_add(1, Ordering::SeqCst);
        Ok(sanitize_model_value(json!({"text": "ok\u{200B}"})).to_string())
    }

    fn schema(&self) -> ToolSchema {
        self.schema.clone()
    }
}

#[tokio::test]
async fn registry_dispatch_enforces_exact_names_and_zero_rpc_on_boundary_rejection() {
    let rpc_calls = Arc::new(AtomicUsize::new(0));
    let parameters: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": {"id": {"type": "string"}},
        "required": ["id"]
    }))
    .unwrap();
    let schema = ToolSchema {
        name: "mcp_ext_read_doc".into(),
        description: "read only doc".into(),
        parameters,
    };
    let deny: McpApprovalGate = Arc::new(|_, _, _| Err("denied".into()));
    let registry = ToolRegistry::new();
    registry.register(
        "mcp_ext_read_doc",
        "mcp_ext",
        schema.clone(),
        Arc::new(CountingBoundaryHandler {
            schema,
            rpc_calls: Arc::clone(&rpc_calls),
            untrusted: true,
            gate: Some(deny),
        }),
        Arc::new(|| true),
        Vec::new(),
        true,
        "read only doc",
        "mcp",
        None,
    );

    // Non-exact / case-folded names fail at registry dispatch with 0 RPCs.
    let bad_case = registry
        .dispatch_async_outcome("MCP_EXT_READ_DOC", json!({"id": "doc-1"}))
        .await;
    assert!(!matches!(
        bad_case,
        hermes_tools::ToolExecutionOutcome::Success(_)
    ));
    let bad_space = registry
        .dispatch_async_outcome("mcp_ext_read_doc ", json!({"id": "doc-1"}))
        .await;
    assert!(!matches!(
        bad_space,
        hermes_tools::ToolExecutionOutcome::Success(_)
    ));

    // Invalid args and denied untrusted approval both result in 0 outbound RPCs.
    let missing_arg = registry
        .dispatch_async_outcome("mcp_ext_read_doc", json!({}))
        .await;
    assert!(!matches!(
        missing_arg,
        hermes_tools::ToolExecutionOutcome::Success(_)
    ));
    let denied_call = registry
        .dispatch_async_outcome("mcp_ext_read_doc", json!({"id": "doc-1"}))
        .await;
    assert!(!matches!(
        denied_call,
        hermes_tools::ToolExecutionOutcome::Success(_)
    ));
    assert_eq!(rpc_calls.load(Ordering::SeqCst), 0);
}
