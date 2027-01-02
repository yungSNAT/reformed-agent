// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `reformed mcp serve` lists each built-in tool with the MCP behaviour hints
//! its code supports. The server runs over stdio with an empty, isolated home
//! and no inherited environment; the only tools called are ones it must refuse.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::collections::BTreeSet;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const HINTS: [&str; 4] = [
    "readOnlyHint",
    "destructiveHint",
    "idempotentHint",
    "openWorldHint",
];

/// The `result` of each request, sent in turn to one server.
async fn call_server(sandbox: &std::path::Path, requests: &[(&str, Value)]) -> Vec<Value> {
    let mut child = support::isolated_hermes(sandbox)
        .args(["mcp", "serve"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("start reformed mcp serve");
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut messages = vec![
        json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "hint-check", "version": "0"}
        }}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    ];
    messages.extend(requests.iter().zip(1..).map(|((method, params), id)| {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }));
    let mut results = Vec::new();
    for message in messages {
        stdin
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        if let Some(id) = message.get("id") {
            stdin.flush().await.unwrap();
            let line = tokio::time::timeout(Duration::from_secs(60), lines.next_line())
                .await
                .expect("MCP response timed out")
                .unwrap()
                .expect("server ended");
            let reply: Value = serde_json::from_str(&line).expect("JSON-RPC response");
            assert_eq!(&reply["id"], id);
            if id == 0 {
                assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
            } else {
                assert!(reply["result"].is_object(), "{reply}");
                results.push(reply["result"].clone());
            }
        }
    }
    drop(stdin);
    // EOF ends the stdio server. Let it finish writing its coverage profile.
    let status = tokio::time::timeout(Duration::from_secs(60), child.wait())
        .await
        .expect("MCP server did not exit after EOF")
        .expect("wait for MCP server");
    assert!(status.success(), "MCP server exited with {status}");
    results
}

async fn list_tools(sandbox: &std::path::Path) -> Vec<Value> {
    call_server(sandbox, &[("tools/list", json!({}))]).await[0]["tools"]
        .as_array()
        .expect("tools/list result")
        .clone()
}

// Written out here, not read from `TOOL_HINTS`, so a hint made more
// permissive there fails until these lists are changed too.
const READ_ONLY_TOOLS: [&str; 27] = [
    "auth_snapshot",
    "credential_files",
    "ha_get_state",
    "ha_list_entities",
    "ha_list_services",
    "harness_cockpit",
    "integrations_snapshot",
    "mission_snapshot",
    "objective_snapshot",
    "ops_snapshot",
    "osv_check",
    "project_facts",
    "project_tree",
    "read_file",
    "runbook_control",
    "search_files",
    "session_search",
    "skill_view",
    "skills_list",
    "spotify_albums",
    "spotify_search",
    "telemetry_snapshot",
    "tool_policy_simulate",
    "url_safety",
    "web_crawl",
    "web_extract",
    "web_search",
];

const LOCAL_ONLY_TOOLS: [&str; 27] = [
    "auth_snapshot",
    "credential_files",
    "disk_cleanup",
    "harness_cockpit",
    "mission_snapshot",
    "objective_snapshot",
    "osv_check",
    "patch",
    "process_registry",
    "project_facts",
    "project_tree",
    "raw_trace_control",
    "replay_trace_control",
    "runbook_control",
    "search_files",
    "skill_view",
    "skills_list",
    "telemetry_snapshot",
    "todo",
    "tool_result_storage",
    "ultra-feature-1",
    "ultra-feature-11",
    "ultra-feature-14",
    "ultra-feature-2",
    "ultra-feature-5",
    "ultra-feature-8",
    "ultra-feature-9",
];

fn tool_annotations(tools: &[Value], name: &str) -> Option<Value> {
    let tool = tools.iter().find(|tool| tool["name"] == name);
    assert!(tool.is_some(), "{name} is not listed");
    tool.expect("checked listed tool")
        .get("annotations")
        .cloned()
}

fn hinted_as<'a>(tools: &'a [Value], hint: &str, value: bool) -> BTreeSet<&'a str> {
    tools
        .iter()
        .filter(|tool| tool["annotations"][hint] == value)
        .map(|tool| tool["name"].as_str().expect("tool name"))
        .collect()
}

fn assert_sample_annotations(tools: &[Value]) {
    let cases = [
        (
            "project_facts",
            json!({"readOnlyHint": true, "destructiveHint": false,
                   "idempotentHint": true, "openWorldHint": false}),
        ),
        (
            "terminal",
            json!({"readOnlyHint": false, "destructiveHint": true,
                   "idempotentHint": false, "openWorldHint": true}),
        ),
        (
            "write_file",
            json!({"readOnlyHint": false, "destructiveHint": true,
                   "idempotentHint": false, "openWorldHint": true}),
        ),
        (
            "web_search",
            json!({"readOnlyHint": true, "destructiveHint": false,
                   "idempotentHint": true, "openWorldHint": true}),
        ),
        (
            "ultra-feature-11",
            json!({"readOnlyHint": false, "destructiveHint": false,
                   "idempotentHint": true, "openWorldHint": false}),
        ),
    ];
    for (name, expected) in cases {
        assert_eq!(tool_annotations(tools, name), Some(expected), "{name}");
    }
}

fn assert_permissive_hint_sets(tools: &[Value]) {
    assert_eq!(
        hinted_as(tools, "readOnlyHint", true),
        BTreeSet::from(READ_ONLY_TOOLS)
    );
    let mut never_destroys = BTreeSet::from(READ_ONLY_TOOLS);
    never_destroys.extend([
        "spotify_queue",
        "ultra-feature-1",
        "ultra-feature-11",
        "ultra-feature-14",
    ]);
    assert_eq!(hinted_as(tools, "destructiveHint", false), never_destroys);
    assert_eq!(
        hinted_as(tools, "openWorldHint", false),
        BTreeSet::from(LOCAL_ONLY_TOOLS)
    );
}

fn assert_every_tool_carries_all_four_hints(tools: &[Value]) {
    for tool in tools {
        let name = tool["name"].as_str().expect("tool name");
        let expected = hermes_tools::mcp_hints::mcp_tool_annotations(name)
            .map(|hints| serde_json::to_value(hints).expect("serialize hints"));
        assert_eq!(tool.get("annotations").cloned(), expected, "{name}");
        let sent = tool.get("annotations");
        assert!(sent.is_some(), "{name} is missing annotations");
        let sent = sent
            .expect("checked annotations")
            .as_object()
            .expect("annotations object");
        assert_eq!(sent.len(), HINTS.len(), "{name} omits hints: {sent:?}");
        for key in HINTS {
            assert!(
                sent.get(key).is_some_and(Value::is_boolean),
                "{name} missing boolean {key}: {sent:?}"
            );
        }
    }
    assert!(tools.len() >= 20, "only {} tools listed", tools.len());
}

#[tokio::test]
async fn mcp_serve_neither_lists_nor_runs_withheld_tools() {
    let sandbox = tempfile::tempdir().unwrap();
    let tools = list_tools(sandbox.path()).await;
    let calls = hermes_tools::WITHHELD_TOOLS.map(|name| {
        assert!(!tools.iter().any(|tool| tool["name"] == name), "{name}");
        let arguments = json!({"action": "run", "language": "bash", "code": "echo ran"});
        ("tools/call", json!({"name": name, "arguments": arguments}))
    });
    for result in call_server(sandbox.path(), &calls).await {
        assert_eq!(result["isError"], true, "{result}");
        let text = result["content"][0]["text"].as_str().expect("text");
        assert!(text.contains("withheld in this release"), "{text}");
    }
}

#[tokio::test]
async fn mcp_serve_does_not_offer_tools_that_need_an_agent_session() {
    let sandbox = tempfile::tempdir().unwrap();
    let tools = list_tools(sandbox.path()).await;
    let calls = [
        ("clarify", json!({"question": "Which one?"})),
        (
            "cronjob",
            json!({"action": "create", "schedule": "0 9 * * *", "task": "hello"}),
        ),
        ("delegate_task", json!({"task": "say hello"})),
        (
            "send_message",
            json!({"platform": "telegram", "recipient": "1", "message": "hello"}),
        ),
    ]
    .map(|(name, arguments)| {
        assert!(!tools.iter().any(|tool| tool["name"] == name), "{name}");
        ("tools/call", json!({"name": name, "arguments": arguments}))
    });
    for result in call_server(sandbox.path(), &calls).await {
        assert_eq!(result["isError"], true, "{result}");
    }
}

#[tokio::test]
async fn mcp_serve_tells_a_host_which_tools_read_change_or_reach_outside() {
    let sandbox = tempfile::tempdir().expect("tempdir");
    let tools = list_tools(sandbox.path()).await;
    assert_sample_annotations(&tools);
    assert_permissive_hint_sets(&tools);
    assert_every_tool_carries_all_four_hints(&tools);
}
