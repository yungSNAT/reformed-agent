//! V1-1C MCP boundary hardening tests: required-argument validation,
//! untrusted-server approval gating, exact tool matching, secret-redacting
//! Debug formatting and invisible-Unicode output sanitization.

use std::sync::Arc;

use hermes_mcp::boundary::{
    enforce_untrusted_mcp_approval, ensure_exact_tool_name, is_invisible_or_control,
    sanitize_model_text, sanitize_model_value, validate_mcp_tool_arguments, McpApprovalGate,
};
use hermes_mcp::client::McpServerConfig;
use serde_json::json;

#[test]
fn sanitize_model_text_and_value_strip_invisibles_but_preserve_machine_fields() {
    assert!(!is_invisible_or_control('a'));
    assert!(!is_invisible_or_control('\n'));
    assert!(is_invisible_or_control('\u{200B}'));
    assert!(is_invisible_or_control('\u{202E}'));
    assert!(is_invisible_or_control('\u{E0001}'));

    assert_eq!(
        sanitize_model_text("plain text\nline 2"),
        "plain text\nline 2"
    );
    assert_eq!(
        sanitize_model_text("hi\u{200B}\u{202E}there\u{FEFF}\u{0007}"),
        "hithere"
    );

    let payload = json!({
        "text": "hello\u{200B} world\u{202E}",
        "items": ["a\u{00AD}b", 42, true],
        "path": "/tmp/raw\u{200B}file.txt",
        "sha256": "abc\u{200D}123",
        "nested": {
            "message": "err\u{2066}or",
            "uri": "file:///raw\u{200C}uri"
        }
    });
    let cleaned = sanitize_model_value(payload);
    assert_eq!(cleaned["text"], "hello world");
    assert_eq!(cleaned["items"][0], "ab");
    assert_eq!(cleaned["items"][1], 42);
    assert_eq!(cleaned["path"], "/tmp/raw\u{200B}file.txt");
    assert_eq!(cleaned["sha256"], "abc\u{200D}123");
    assert_eq!(cleaned["nested"]["message"], "error");
    assert_eq!(cleaned["nested"]["uri"], "file:///raw\u{200C}uri");
}

#[test]
fn validate_mcp_tool_arguments_rejects_non_object_and_missing_required() {
    let schema = json!({
        "type": "object",
        "properties": {
            "query": {"type": "string"},
            "limit": {"type": "integer"}
        },
        "required": ["query"]
    });

    assert!(validate_mcp_tool_arguments("search", &json!({}), &json!("freeform")).is_ok());
    assert!(validate_mcp_tool_arguments("search", &schema, &json!({"query": "rust"})).is_ok());

    let non_obj =
        validate_mcp_tool_arguments("search", &schema, &json!("not-an-object")).unwrap_err();
    assert!(non_obj.to_string().contains("requires a JSON object"));

    let missing = validate_mcp_tool_arguments("search", &schema, &json!({"limit": 5})).unwrap_err();
    assert!(missing
        .to_string()
        .contains("missing required argument 'query'"));

    let null_req =
        validate_mcp_tool_arguments("search", &schema, &json!({"query": null})).unwrap_err();
    assert!(null_req
        .to_string()
        .contains("missing required argument 'query'"));
}

#[test]
fn ensure_exact_tool_name_rejects_fuzzy_or_case_folded_names() {
    assert!(ensure_exact_tool_name("read_doc", "read_doc").is_ok());
    let err = ensure_exact_tool_name("Read_Doc\u{200B}", "read_doc").unwrap_err();
    assert!(err.to_string().contains("does not exactly match"));
    assert!(!err.to_string().contains('\u{200B}'));
}

#[test]
fn untrusted_mcp_requires_explicit_approval_gate_and_redacts_env_in_debug() {
    let params = json!({"query": "test"});
    assert!(enforce_untrusted_mcp_approval("srv", "read", &params, false, None).is_ok());

    let no_gate = enforce_untrusted_mcp_approval("srv", "read", &params, true, None).unwrap_err();
    assert!(no_gate.to_string().contains("requires explicit approval"));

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

    let cfg = McpServerConfig::stdio("node", vec!["server.js".into()])
        .with_env("SECRET_API_KEY", "super-secret-value-12345")
        .with_untrusted(true)
        .with_approval_gate(allow_gate);
    assert!(cfg.untrusted);
    let dbg = format!("{cfg:?}");
    assert!(dbg.contains("SECRET_API_KEY"));
    assert!(
        !dbg.contains("super-secret-value-12345"),
        "McpServerConfig Debug must never leak env values: {dbg}"
    );
    assert!(dbg.contains("<McpApprovalGate>"));
}
