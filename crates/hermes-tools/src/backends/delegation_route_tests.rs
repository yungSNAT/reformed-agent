use std::sync::Arc;

use serde_json::{json, Value};

use super::*;
use crate::tools::delegation::{
    evaluate_route_cap, is_inherited_mcp_toolset, resolve_child_role, validate_route_persona,
    ChildRole, DelegateRequest, DelegateTaskHandler, DelegationBackend, DelegationRoutePersona,
    MAX_ROUTE_INSTRUCTIONS_BYTES, MAX_ROUTE_TOOLSETS, MAX_ROUTE_TOOLSET_NAME_LEN,
};
use hermes_core::ToolHandler;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn resolve_child_role_enforces_delegation_cap_and_depth() {
    assert_eq!(ChildRole::Leaf.as_str(), "leaf");
    assert_eq!(ChildRole::Orchestrator.as_str(), "orchestrator");

    let file_only = vec!["file".to_string()];
    let delegation_only = vec!["delegation".to_string()];
    let mixed = vec!["file".to_string(), "delegation".to_string()];

    assert_eq!(
        resolve_child_role(Some(&file_only), true, 1, 4),
        ChildRole::Leaf
    );
    assert_eq!(
        resolve_child_role(Some(&delegation_only), true, 1, 4),
        ChildRole::Orchestrator
    );
    assert_eq!(
        resolve_child_role(Some(&mixed), true, 1, 4),
        ChildRole::Orchestrator
    );
    assert_eq!(
        resolve_child_role(None, true, 1, 4),
        ChildRole::Orchestrator
    );
    assert_eq!(
        resolve_child_role(Some(&delegation_only), false, 1, 4),
        ChildRole::Leaf
    );
    assert_eq!(
        resolve_child_role(Some(&delegation_only), true, 4, 4),
        ChildRole::Leaf
    );
}

#[test]
fn validate_route_persona_accepts_valid_and_rejects_malformed() {
    let ok = validate_route_persona(
        Some(&json!("  Stay concise.\nUse citations.\t")),
        Some(&json!(["file", "search", "file"])),
    )
    .expect("valid route persona");
    assert_eq!(
        ok.instructions.as_deref(),
        Some("Stay concise.\nUse citations.")
    );
    assert_eq!(
        ok.toolsets,
        Some(vec!["file".to_string(), "search".to_string()])
    );

    let empty_defaults = validate_route_persona(Some(&Value::Null), Some(&Value::Null))
        .expect("null persona fields");
    assert_eq!(empty_defaults, DelegationRoutePersona::default());

    let blank_instr =
        validate_route_persona(Some(&json!("   ")), None).expect("blank instructions");
    assert_eq!(blank_instr.instructions, None);

    assert!(validate_route_persona(Some(&json!(123)), None).is_err());
    assert!(validate_route_persona(Some(&json!("bad\x00nul")), None).is_err());
    assert!(validate_route_persona(
        Some(&json!("x".repeat(MAX_ROUTE_INSTRUCTIONS_BYTES + 1))),
        None
    )
    .is_err());

    assert!(validate_route_persona(None, Some(&json!("file"))).is_err());
    assert!(validate_route_persona(None, Some(&json!([]))).is_err());
    assert!(validate_route_persona(None, Some(&json!([42]))).is_err());
    assert!(validate_route_persona(None, Some(&json!([""]))).is_err());
    assert!(validate_route_persona(None, Some(&json!(["bad/name"]))).is_err());
    assert!(validate_route_persona(
        None,
        Some(&json!(["a".repeat(MAX_ROUTE_TOOLSET_NAME_LEN + 1)]))
    )
    .is_err());
    let too_many: Vec<String> = (0..=MAX_ROUTE_TOOLSETS).map(|i| format!("t{i}")).collect();
    assert!(validate_route_persona(None, Some(&json!(too_many))).is_err());
}

#[test]
fn evaluate_route_cap_uses_selector_and_excludes_inherited_mcp() {
    assert!(is_inherited_mcp_toolset("mcp-github"));
    assert!(is_inherited_mcp_toolset("MCP_docs"));
    assert!(!is_inherited_mcp_toolset("file"));

    let parent_enabled = vec!["file".into(), "mcp-github".into()];
    let parent_disabled = vec!["file".into()];

    // MCP-only cap must fail even though mcp-github is enabled on parent.
    let mcp_err = evaluate_route_cap(
        &parent_enabled,
        &[],
        &["mcp-github".into()],
        ChildRole::Leaf,
        |enabled, _, _| enabled.to_vec(),
    );
    assert!(mcp_err
        .expect_err("mcp-only cap must fail")
        .to_string()
        .contains("non-MCP"));

    // Real selector preserving a core tool under disabled bundle keeps the cap valid.
    let preserved = evaluate_route_cap(
        &parent_enabled,
        &parent_disabled,
        &["file".into(), "mcp-github".into()],
        ChildRole::Leaf,
        |enabled, disabled, _| {
            assert_eq!(enabled, &["file".to_string()]);
            assert_eq!(disabled, &["file".to_string()]);
            vec!["read_file".into(), "mcp-github".into()]
        },
    )
    .expect("core tool preserved by selector");
    assert_eq!(preserved, vec!["read_file".to_string()]);

    // Selector returning only MCP tools fails per-task.
    let empty_err = evaluate_route_cap(
        &parent_enabled,
        &parent_disabled,
        &["file".into()],
        ChildRole::Leaf,
        |_, _, _| vec!["mcp_extra".into()],
    );
    assert!(empty_err
        .expect_err("empty non-MCP selection must fail")
        .to_string()
        .contains("zero selectable"));
}

#[tokio::test]
async fn delegate_task_handler_forwards_route_persona_and_keeps_schema_clean() {
    let handler = DelegateTaskHandler::new(Arc::new(SignalDelegationBackend::default()));
    let schema_json = serde_json::to_string(&handler.schema()).expect("schema json");
    assert!(!schema_json.contains("route_instructions"));
    assert!(!schema_json.contains("route_toolsets"));

    let out = handler
        .execute(json!({
            "task": "Review diff",
            "route_instructions": "Be terse",
            "route_toolsets": ["file"],
        }))
        .await
        .expect("routed delegation");
    let envelope: Value = serde_json::from_str(&out).expect("envelope json");
    assert_eq!(envelope["route_instructions"], "Be terse");
    assert_eq!(envelope["route_toolsets"], json!(["file"]));
    assert_eq!(envelope["child_role"], "leaf");

    let bad = handler
        .execute(json!({
            "task": "Bad route",
            "route_toolsets": [],
        }))
        .await;
    assert!(matches!(bad, Err(ToolError::InvalidParams(_))));
}

async fn spawn_ok_server() -> (std::net::SocketAddr, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let task = tokio::spawn(async move {
        let (mut sock, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .expect("accept timeout")
            .expect("accept");
        let mut req = Vec::new();
        let mut buf = [0u8; 2048];
        while let Ok(Ok(n)) =
            tokio::time::timeout(Duration::from_millis(250), sock.read(&mut buf)).await
        {
            if n == 0 {
                break;
            }
            req.extend_from_slice(&buf[..n]);
            if req.windows(4).any(|w| w == b"\r\n\r\n") && req.contains(&b'}') {
                break;
            }
        }
        let ok_resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        let _ = sock.write_all(ok_resp).await;
        let _ = sock.shutdown().await;
        String::from_utf8_lossy(&req).into_owned()
    });
    (addr, task)
}

#[tokio::test]
async fn rpc_backend_sends_route_envelopes() {
    let persona = DelegationRoutePersona {
        instructions: Some("Follow checklist".into()),
        toolsets: Some(vec!["file".into()]),
    };
    let (addr, server_task) = spawn_ok_server().await;
    let backend = RpcDelegationBackend::new(format!("http://{addr}/delegate"));
    let res = backend
        .delegate_with_route(&DelegateRequest {
            task: "remote",
            context: None,
            toolset: None,
            model: None,
            child_depth: Some(1),
            max_depth: Some(4),
            parent_budget_remaining_usd: None,
            background: Some(false),
            route_persona: Some(&persona),
            child_role: ChildRole::Leaf,
        })
        .await
        .expect("rpc routed delegate");
    assert_eq!(res, "ok");
    let raw_req = server_task.await.expect("server join");
    let body = raw_req
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .expect("http body");
    let payload: Value = serde_json::from_str(body).expect("rpc payload json");
    assert_eq!(payload["route_instructions"], "Follow checklist");
    assert_eq!(payload["route_toolsets"], json!(["file"]));
    assert_eq!(payload["child_role"], "leaf");
}
