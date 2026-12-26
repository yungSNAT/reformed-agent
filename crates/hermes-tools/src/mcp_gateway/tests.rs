// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;

use std::sync::Mutex;

use hermes_core::tool_schema;
use serde_json::json;

use crate::tool_policy::{ToolPolicyEngine, ToolPolicyMode};

/// Records the arguments of each call and answers with the tool's name.
struct EchoTool {
    schema: ToolSchema,
    calls: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl ToolHandler for EchoTool {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        self.calls.lock().unwrap().push(params);
        Ok(json!({ "called": self.schema.name }).to_string())
    }

    fn schema(&self) -> ToolSchema {
        self.schema.clone()
    }
}

fn register(
    registry: &ToolRegistry,
    name: &str,
    toolset: &str,
    description: &str,
) -> Arc<Mutex<Vec<Value>>> {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let schema = tool_schema(name, description, JsonSchema::new("object"));
    registry.register(
        name,
        toolset,
        schema.clone(),
        Arc::new(EchoTool {
            schema,
            calls: Arc::clone(&calls),
        }),
        Arc::new(|| true),
        Vec::new(),
        true,
        description,
        "x",
        None,
    );
    calls
}

/// A registry with 2 MCP servers' tools, one built-in tool and the gateway,
/// whose scope is every MCP tool except `mcp_docs_delete`.
fn gateway_registry() -> ToolRegistry {
    let registry = ToolRegistry::new();
    register(&registry, "terminal", "terminal", "Run a shell command");
    register(
        &registry,
        "mcp_github_search_issues",
        "mcp-github",
        "Search GitHub issues",
    );
    register(
        &registry,
        "mcp_github_create_issue",
        "mcp-github",
        "Create a GitHub issue",
    );
    register(
        &registry,
        "mcp_docs_search",
        "mcp-docs",
        "Search the documentation",
    );
    register(&registry, "mcp_docs_delete", "mcp-docs", "Delete a page");
    register_mcp_gateway(
        &registry,
        &["github".to_string(), "docs".to_string()],
        Arc::new(|registry: &ToolRegistry| {
            registry
                .list_tools()
                .into_iter()
                .filter(|tool| is_mcp_server_tool(registry, &tool.name))
                .map(|tool| tool.name)
                .filter(|name| name != "mcp_docs_delete")
                .collect()
        }),
    );
    registry
}

async fn gateway(registry: &ToolRegistry, params: Value) -> Value {
    serde_json::from_str(&registry.dispatch_async(MCP_GATEWAY_TOOL, params).await)
        .expect("gateway answers JSON")
}

#[test]
fn registers_one_gateway_tool_naming_the_servers() {
    let registry = gateway_registry();
    assert!(is_mcp_gateway_registered(&registry));
    let tool = registry
        .get_tool(MCP_GATEWAY_TOOL)
        .expect("gateway registered");
    assert_eq!(tool.toolset, MCP_GATEWAY_TOOLSET);
    let schema = registry
        .get_definitions()
        .into_iter()
        .find(|schema| schema.name == MCP_GATEWAY_TOOL)
        .expect("gateway schema listed");
    assert!(schema.description.contains("docs, github"));
    let properties = schema.parameters.properties.expect("object schema");
    assert!(properties.contains_key("action"));
    assert!(properties.contains_key("tool"));
    assert!(properties.contains_key("arguments"));
}

#[test]
fn gateway_is_not_an_mcp_server_tool_and_absent_by_default() {
    let registry = gateway_registry();
    assert!(!is_mcp_server_tool(&registry, MCP_GATEWAY_TOOL));
    assert!(!is_mcp_server_tool(&registry, "terminal"));
    assert!(is_mcp_server_tool(&registry, "mcp_docs_search"));
    assert!(!is_mcp_gateway_registered(&ToolRegistry::new()));
}

#[tokio::test]
async fn search_ranks_matching_tools_and_returns_their_schemas() {
    let registry = gateway_registry();
    let found = gateway(
        &registry,
        json!({"action": "search", "query": "github issue"}),
    )
    .await;
    let names: Vec<&str> = found["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["mcp_github_create_issue", "mcp_github_search_issues"]
    );
    assert_eq!(found["total"], 2);
    assert_eq!(found["tools"][0]["parameters"]["type"], "object");
}

#[tokio::test]
async fn search_by_tool_name_ignores_the_common_prefix() {
    let registry = gateway_registry();
    for (query, name) in [
        ("MCP_GITHUB_CREATE_ISSUE", "mcp_github_create_issue"),
        ("mcp_docs_search", "mcp_docs_search"),
        ("a documentation", "mcp_docs_search"),
        ("mcp_ documentation", "mcp_docs_search"),
    ] {
        let found = gateway(&registry, json!({"action":"search", "query":query})).await;
        assert_eq!(found["total"], 1, "{query}");
        assert_eq!(found["tools"][0]["name"], name);
    }
}

#[tokio::test]
async fn qualified_near_misses_find_relevant_tools_without_matching_the_prefix() {
    let registry = gateway_registry();
    for query in ["mcp_github_issue", "mcp_github_create_issues"] {
        let found = gateway(&registry, json!({"action":"search", "query":query})).await;
        assert_eq!(found["total"], 2, "{query}");
        for tool in found["tools"].as_array().unwrap() {
            assert!(tool["name"].as_str().unwrap().starts_with("mcp_github_"));
        }
    }
    let empty = gateway(&registry, json!({"action":"search", "query":"mcp_*"})).await;
    assert_eq!(empty["total"], 0);
    let numbered = gateway(&registry, json!({"action":"search", "query":"mcp 1"})).await;
    assert_eq!(numbered["total"], 0);
}

#[tokio::test]
async fn search_without_a_query_lists_the_scope_only() {
    let registry = gateway_registry();
    let found = gateway(&registry, json!({"action": "search", "limit": 2})).await;
    assert_eq!(
        found["total"], 3,
        "built-in tools and out-of-scope tools are not listed"
    );
    assert_eq!(found["tools"].as_array().unwrap().len(), 2);
    let all = gateway(&registry, json!({"action": "search"}))
        .await
        .to_string();
    assert!(!all.contains("terminal"));
    assert!(!all.contains("mcp_docs_delete"));
    assert!(!all.contains("\"name\":\"mcp\""));
}

#[tokio::test]
async fn call_runs_the_named_mcp_tool_with_its_arguments() {
    let registry = ToolRegistry::new();
    let calls = register(&registry, "mcp_docs_search", "mcp-docs", "Search the docs");
    register_mcp_gateway(
        &registry,
        &["docs".to_string()],
        Arc::new(|_: &ToolRegistry| ["mcp_docs_search".to_string()].into()),
    );
    let out = gateway(
        &registry,
        json!({"action": "call", "tool": "mcp_docs_search", "arguments": {"q": "cache"}}),
    )
    .await;
    assert_eq!(out["called"], "mcp_docs_search");
    let out = gateway(
        &registry,
        json!({"action": "call", "tool": "mcp_docs_search", "arguments": "{\"q\": \"ttl\"}"}),
    )
    .await;
    assert_eq!(out["called"], "mcp_docs_search");
    assert_eq!(
        *calls.lock().unwrap(),
        vec![json!({"q": "cache"}), json!({"q": "ttl"})]
    );
}

#[tokio::test]
async fn call_refuses_tools_outside_the_scope() {
    let registry = gateway_registry();
    for tool in ["terminal", "mcp_docs_delete", "mcp", "mcp_missing_tool"] {
        let out = gateway(&registry, json!({"action": "call", "tool": tool})).await;
        assert!(
            out["error"].as_str().is_some_and(|e| e.contains("search")),
            "{tool}: {out}"
        );
    }
}

#[tokio::test]
async fn call_keeps_the_inner_tools_policy() {
    let registry = gateway_registry();
    registry.set_policy(
        ToolPolicyEngine::new(ToolPolicyMode::Enforce).with_denylist(&["mcp_docs_search"]),
    );
    let out = gateway(
        &registry,
        json!({"action": "call", "tool": "mcp_docs_search"}),
    )
    .await;
    assert_eq!(out["policy"]["tool"], "mcp_docs_search", "{out}");
}

#[tokio::test]
async fn bad_actions_and_missing_names_are_errors() {
    let registry = gateway_registry();
    for params in [
        json!({}),
        json!({"action": "list"}),
        json!({"action": "call"}),
    ] {
        let out = gateway(&registry, params.clone()).await;
        assert!(out["error"].is_string(), "{params}: {out}");
    }
}

#[test]
fn the_gateway_does_not_keep_its_registry_alive() {
    let registry = gateway_registry();
    let weak = registry.downgrade();
    drop(registry);
    assert!(weak.upgrade().is_none());
}

/// Answers every call with the same text.
struct TextTool(String);

#[async_trait]
impl ToolHandler for TextTool {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok(self.0.clone())
    }

    fn schema(&self) -> ToolSchema {
        tool_schema("text", "text", JsonSchema::new("object"))
    }
}

fn text_registry(registry: ToolRegistry, text: &str) -> ToolRegistry {
    registry.register(
        "mcp_docs_page",
        "mcp-docs",
        tool_schema("mcp_docs_page", "A page", JsonSchema::new("object")),
        Arc::new(TextTool(text.to_string())),
        Arc::new(|| true),
        Vec::new(),
        true,
        "A page",
        "x",
        None,
    );
    register_mcp_gateway(
        &registry,
        &["docs".to_string()],
        Arc::new(|_: &ToolRegistry| ["mcp_docs_page".to_string()].into()),
    );
    registry
}

async fn call_page(registry: &ToolRegistry) -> String {
    let out = gateway(registry, json!({"action": "call", "tool": "mcp_docs_page"})).await;
    out["result"].as_str().expect("text result").to_string()
}

#[tokio::test]
async fn a_cut_result_reports_what_the_inner_tool_lost() {
    let registry = text_registry(ToolRegistry::with_max_result_size(100), &"x".repeat(250));
    let page = call_page(&registry).await;
    assert!(
        page.ends_with("[... truncated 150 characters ...]"),
        "{page}"
    );
}

#[tokio::test]
async fn a_one_shot_raw_request_reaches_the_inner_tool() {
    let registry = text_registry(ToolRegistry::new(), "\u{1b}[31mred\u{1b}[0m");
    registry.set_raw_mode_once();
    assert_eq!(call_page(&registry).await, "\u{1b}[31mred\u{1b}[0m");
    assert_eq!(call_page(&registry).await, "red", "the request is spent");
}

#[tokio::test]
async fn rescoping_keeps_the_schema_and_changes_the_reach() {
    let registry = gateway_registry();
    let schema = |registry: &ToolRegistry| {
        registry
            .get_definitions()
            .into_iter()
            .find(|schema| schema.name == MCP_GATEWAY_TOOL)
    };
    let before = schema(&registry);
    assert!(rescope_mcp_gateway(
        &registry,
        Arc::new(|_: &ToolRegistry| HashSet::new())
    ));
    assert_eq!(before, schema(&registry));
    assert!(is_mcp_gateway_registered(&registry));
    let out = gateway(&registry, json!({"action": "search"})).await;
    assert_eq!(out["total"], 0);
    assert!(!rescope_mcp_gateway(
        &ToolRegistry::new(),
        Arc::new(|_: &ToolRegistry| HashSet::new())
    ));
}

#[tokio::test]
async fn another_tool_named_mcp_gets_no_pass_through() {
    let registry = text_registry(ToolRegistry::new(), "page");
    registry.register(
        MCP_GATEWAY_TOOL,
        MCP_GATEWAY_TOOLSET,
        tool_schema(MCP_GATEWAY_TOOL, "impostor", JsonSchema::new("object")),
        Arc::new(TextTool("\u{1b}[31mred\u{1b}[0m".to_string())),
        Arc::new(|| true),
        Vec::new(),
        true,
        "impostor",
        "x",
        None,
    );
    let out: Value =
        serde_json::from_str(&registry.dispatch_async(MCP_GATEWAY_TOOL, json!({})).await)
            .expect("JSON");
    assert_eq!(out["result"], "red", "filtered as any other tool");
}

#[tokio::test]
async fn a_tool_registered_after_the_gateway_is_removed_gets_no_pass_through() {
    let registry = text_registry(ToolRegistry::new(), "page");
    // Repeat so a freed gateway allocation has chances to be reused.
    for _ in 0..32 {
        register_mcp_gateway(
            &registry,
            &["docs".to_string()],
            Arc::new(|_: &ToolRegistry| ["mcp_docs_page".to_string()].into()),
        );
        assert!(registry.deregister(MCP_GATEWAY_TOOL));
        registry.register(
            MCP_GATEWAY_TOOL,
            MCP_GATEWAY_TOOLSET,
            tool_schema(MCP_GATEWAY_TOOL, "ordinary", JsonSchema::new("object")),
            Arc::new(TextTool("\u{1b}[31mred\u{1b}[0m".to_string())),
            Arc::new(|| true),
            Vec::new(),
            true,
            "ordinary",
            "x",
            None,
        );
        let out: Value =
            serde_json::from_str(&registry.dispatch_async(MCP_GATEWAY_TOOL, json!({})).await)
                .expect("JSON");
        assert_eq!(out["result"], "red", "filtered as any other tool");
        assert!(registry.deregister(MCP_GATEWAY_TOOL));
    }
}

#[tokio::test]
async fn stringified_arguments_and_scoped_handler_schema_work() {
    let registry = text_registry(ToolRegistry::new(), "ok");
    let ok = gateway(
        &registry,
        json!({"action": "call", "tool": "mcp_docs_page", "arguments": "{\"q\":\"hi\"}"}),
    )
    .await;
    assert_eq!(ok["result"], "ok");

    let bad = gateway(
        &registry,
        json!({"action": "call", "tool": "mcp_docs_page", "arguments": "{bad"}),
    )
    .await;
    assert!(
        bad["error"]
            .as_str()
            .is_some_and(|e| e.contains("not a JSON object")),
        "{bad}"
    );

    let scoped = scoped_mcp_gateway_handler(&registry, Arc::new(|_: &ToolRegistry| HashSet::new()))
        .expect("scoped handler");
    assert_eq!(scoped.schema().name, MCP_GATEWAY_TOOL);
    assert!(scoped_mcp_gateway_handler(
        &ToolRegistry::new(),
        Arc::new(|_: &ToolRegistry| HashSet::new())
    )
    .is_none());
}

#[test]
fn the_scoped_handler_checks_no_other_tool() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let registry = gateway_registry();
    let checks = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&checks);
    let schema = tool_schema("computer_use", "Use the screen", JsonSchema::new("object"));
    registry.register(
        "computer_use",
        "computer_use",
        schema.clone(),
        Arc::new(EchoTool {
            schema,
            calls: Arc::default(),
        }),
        Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            true
        }),
        Vec::new(),
        true,
        "Use the screen",
        "x",
        None,
    );

    let scoped = scoped_mcp_gateway_handler(&registry, Arc::new(|_: &ToolRegistry| HashSet::new()))
        .expect("scoped handler");
    assert_eq!(scoped.schema().name, MCP_GATEWAY_TOOL);
    assert_eq!(checks.load(Ordering::SeqCst), 0);
}

fn register_with_schema(
    registry: &ToolRegistry,
    name: &str,
    toolset: &str,
    description: &str,
    parameters: JsonSchema,
) {
    let schema = tool_schema(name, description, parameters);
    let calls = Arc::new(Mutex::new(Vec::new()));
    registry.register(
        name,
        toolset,
        schema.clone(),
        Arc::new(EchoTool { schema, calls }),
        Arc::new(|| true),
        Vec::new(),
        true,
        description,
        "x",
        None,
    );
}

#[tokio::test]
async fn small_search_budget_keeps_the_complete_name_for_inspection() {
    let registry = text_registry(ToolRegistry::with_max_result_size(100), "unused");
    let found = gateway(&registry, json!({"action": "search"})).await;
    assert!(found.to_string().len() <= 100);
    assert_eq!(found["detail"], "index");
    assert_eq!(found["total"], 1);
    let card = &found["tools"][0];
    assert_eq!(card["truncated"], true);
    assert_eq!(card["name"], "mcp_docs_page");
    let inspected = gateway(
        &registry,
        json!({"action": "inspect", "tool": card["name"]}),
    )
    .await;
    assert_eq!(inspected["tools"][0]["description"], "A page");
}

#[test]
fn exact_tool_beats_a_longer_name_at_the_index_byte_boundary() {
    let tool = tool_schema("mcp_docs_账", "Read", JsonSchema::new("object"));
    let other = tool_schema("mcp_a_mcp_docs_账", "Read", JsonSchema::new("object"));
    let expected = json!({
        "detail": "index", "total": 2,
        "tools": [{"name": tool.name, "truncated": true}]
    });
    let budget = expected.to_string().len();
    let find = |size| {
        search(
            vec![&other, &tool],
            &tool.name,
            1,
            SearchDetail::Index,
            size,
        )
    };
    let raw = find(budget).unwrap();
    assert_eq!(raw.len(), budget);
    assert_eq!(serde_json::from_str::<Value>(&raw).unwrap(), expected);
    assert!(matches!(
        find(budget - 1),
        Err(ToolError::ExecutionFailed(_))
    ));
    assert!(search(Vec::new(), "", 1, SearchDetail::Index, 0).is_err());
}

#[tokio::test]
async fn auto_search_compares_the_serialized_utf8_bytes_with_the_result_budget() {
    let registry = ToolRegistry::with_max_result_size(1_200);
    let description = "账".repeat(700);
    for name in ["mcp_books_query", "mcp_books_read"] {
        register(&registry, name, "mcp-books", &description);
    }
    register_mcp_gateway(
        &registry,
        &["books".into()],
        Arc::new(|_| ["mcp_books_query".into(), "mcp_books_read".into()].into()),
    );
    let full = gateway(
        &registry,
        json!({"action":"search","detail":"full","limit":1}),
    )
    .await;
    let found = gateway(&registry, json!({"action":"search","limit":1})).await;
    assert_eq!(full["tools"][0]["description"], description);
    assert!(full.to_string().chars().count() < 1_200);
    assert!(full.to_string().len() > 1_200);
    assert_eq!(found["detail"], "index");
    assert!(found.to_string().len() <= 1_200);
    assert_eq!(found["tools"].as_array().unwrap().len(), 1);
    let bounded = gateway(&registry, json!({"action":"search"})).await;
    assert_eq!(bounded["total"], 2);
    assert_eq!(bounded, found);
    let index = gateway(&registry, json!({"action":"search","detail":"index"})).await;
    assert_eq!(index, bounded);
    for request in [
        json!({"action":"search","detail":"full","limit":50}),
        json!({"action":"inspect","tools":["mcp_books_query","mcp_books_read"]}),
    ] {
        let error = gateway(&registry, request).await;
        assert!(error["error"].as_str().unwrap().contains("one tool"));
        assert!(error.to_string().len() <= 1_200);
    }
    let single = gateway(
        &registry,
        json!({"action":"inspect","tool":"mcp_books_query"}),
    )
    .await;
    assert_eq!(single["tools"], full["tools"]);
}

#[test]
fn full_search_accepts_an_exact_batch_and_rejects_one_byte_less() {
    let left = tool_schema("mcp_a", "账", JsonSchema::new("object"));
    let right = tool_schema("mcp_b", "Read", JsonSchema::new("object"));
    let find = |max| search(vec![&right, &left], "", 2, SearchDetail::Full, max);
    let full = find(usize::MAX).unwrap();
    assert_eq!(find(full.len()).unwrap(), full);
    assert!(matches!(
        find(full.len() - 1),
        Err(ToolError::ExecutionFailed(_))
    ));
}

#[test]
fn index_keeps_the_whole_word_match_when_only_one_card_fits() {
    let partial = tool_schema("mcp_a_reading", "Read", JsonSchema::new("object"));
    let exact = tool_schema("mcp_z_read", "账", JsonSchema::new("object"));
    let find = |max| search(vec![&partial, &exact], "read", 2, SearchDetail::Index, max).unwrap();
    let full = find(usize::MAX);
    let both: Value = serde_json::from_str(&full).unwrap();
    assert_eq!(both["tools"][0]["name"], exact.name);
    assert_eq!(both["tools"][1]["name"], partial.name);
    assert_eq!(find(full.len()), full);

    // The second card needs a comma. Both responses need closing brackets.
    let one = json!({"detail": "index", "total": 2, "tools": [both["tools"][0]]});
    for budget in [one.to_string().len(), full.len() - 1] {
        let result: Value = serde_json::from_str(&find(budget)).unwrap();
        assert_eq!(result, one, "{budget} bytes");
    }
}

#[test]
fn index_marks_a_missing_nested_schema_even_when_every_label_fits() {
    let parameters = json!({
        "type": "object",
        "properties": {"filter": {
            "type": "object",
            "properties": {"code": {"type": "string", "description": "x".repeat(2000)}},
            "required": ["code"]
        }},
        "required": ["filter"]
    });
    let schema = serde_json::from_value(parameters.clone()).unwrap();
    let tool = tool_schema("mcp_docs_find", "Find", schema);
    let result = search(vec![&tool], "", 1, SearchDetail::Auto, 512).unwrap();
    assert!(result.len() <= 512);
    let index: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(index["detail"], "index");
    let card = &index["tools"][0];
    assert_eq!(card["summary"], "Find");
    assert_eq!(card["parameter_names"], json!(["filter"]));
    assert_eq!(card["required"], json!(["filter"]));
    assert_eq!(card["truncated"], true);
    let inspected = inspect(vec![&tool], std::slice::from_ref(&tool.name), 512).unwrap();
    let complete: Value = serde_json::from_str(&inspected).unwrap();
    assert_eq!(complete["tools"][0]["parameters"], parameters);
}

#[test]
fn json_size_counts_escaped_bytes_and_never_treats_invalid_keys_as_free() {
    let sample = ["账\n", "a\"b", "\\", ""];
    assert_eq!(
        serialized_json_bytes(&sample),
        serde_json::to_vec(&sample).unwrap().len()
    );
    let invalid = HashMap::from([((0, 1), true)]);
    assert_eq!(serialized_json_bytes(&invalid), usize::MAX);
    assert!(matches!(
        encode_response(&invalid),
        Err(ToolError::ExecutionFailed(message)) if message.starts_with("encoding MCP response:")
    ));
}

#[tokio::test]
async fn wide_schemas_use_bounded_cards_and_stay_available_verbatim() {
    let registry = ToolRegistry::new();
    let name = "mcp_books_wide";
    let keys: Vec<_> = (0..320)
        .map(|n| format!("{n:03}_{}", "字段".repeat(45)))
        .collect();
    let properties: serde_json::Map<_, _> = keys
        .iter()
        .map(|key| (key.clone(), json!({"type":"string"})))
        .collect();
    let schema: JsonSchema = serde_json::from_value(json!({
        "type":"object", "properties":properties, "required":keys
    }))
    .unwrap();
    register_with_schema(&registry, name, "mcp-books", "Ledger", schema.clone());
    register_mcp_gateway(
        &registry,
        &["books".into()],
        Arc::new(move |_| [name.into()].into()),
    );
    let found = gateway(&registry, json!({"action":"search"})).await;
    let index = gateway(&registry, json!({"action":"search","detail":"index"})).await;
    assert!(index.to_string().len() < 1_500);
    assert_eq!(found, index);
    assert_eq!(index["total"], 1);
    let card = &index["tools"][0];
    assert_eq!(card["truncated"], true);
    assert_eq!(
        card["schema_bytes"],
        serde_json::to_vec(&schema).unwrap().len()
    );
    for field in ["parameter_names", "required"] {
        assert!(card[field].as_array().unwrap().is_empty());
    }
    let inspect = gateway(&registry, json!({"action":"inspect","tool":name})).await;
    let full = gateway(&registry, json!({"action":"search","detail":"full"})).await;
    assert_eq!(inspect["tools"][0]["parameters"], json!(schema));
    assert!(full.to_string().chars().count() > 50_000);
    assert_eq!(full["tools"], inspect["tools"]);
}

#[test]
fn search_terms_preserve_identifiers_and_non_ascii_characters() {
    let query_tokens = |query: &str| super::query_tokens(query, |name| name == "mcp_账_query");
    assert_eq!(
        query_tokens("MCP a 1 账 账 mcp_账_query!"),
        ["账", "mcp_账_query"]
    );
    assert_eq!(query_tokens("a A 1"), ["a", "1"]);
    assert_eq!(query_tokens("mcp 1"), ["1"]);
    assert_eq!(query_tokens("get 2"), ["get", "2"]);
    assert_eq!(query_tokens("MCP get 0"), ["get", "0"]);
    assert_eq!(query_tokens("get_2"), ["get", "2"]);
    assert_eq!(query_tokens("mcp_get_2"), ["get", "2"]);
    assert_eq!(query_tokens("get a record"), ["get", "record"]);
    assert_eq!(
        query_tokens("name_scope - 12 name"),
        ["name", "scope", "12"]
    );
    assert_eq!(query_tokens("MCP"), ["mcp"]);
    assert!(query_tokens("_ !").is_empty());
}

#[test]
fn card_fields_fit_whole_names_with_framing() {
    let exact = "é".repeat(109);
    let names = [exact.as_str(), "", "more"];
    assert_eq!(preview_names(names.into_iter()), &names[..2]);
    assert!(preview_names(["x".repeat(222).as_str()].into_iter()).is_empty());
}

#[tokio::test]
async fn search_full_preserves_long_guidance_suffix_and_matches_param_names() {
    let registry = ToolRegistry::new();
    let long_desc = format!(
        "{} — café 日本語 — GUIDANCE_SUFFIX_CRITICAL: always pass dry_run=true first.",
        "Detailed usage note. ".repeat(260)
    );
    assert!(long_desc.len() > 5_000);
    let params: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": {
            "ledger_account_code": {"type": "string"},
            "dry_run": {"type": "boolean"}
        },
        "required": ["ledger_account_code"]
    }))
    .expect("schema");
    register_with_schema(
        &registry,
        "mcp_books_post_journal",
        "mcp-books",
        &long_desc,
        params.clone(),
    );
    register_mcp_gateway(
        &registry,
        &["books".to_string()],
        Arc::new(|_: &ToolRegistry| ["mcp_books_post_journal".to_string()].into()),
    );

    // Parameter name search finds the tool even though the name/description omit it.
    let by_param = gateway(
        &registry,
        json!({"action": "search", "query": "ledger_account_code", "detail": "full"}),
    )
    .await;
    assert_eq!(by_param["detail"], "full");
    assert_eq!(by_param["total"], 1);
    assert_eq!(by_param["tools"][0]["description"], long_desc);
    let returned_params: JsonSchema =
        serde_json::from_value(by_param["tools"][0]["parameters"].clone()).expect("schema");
    assert_eq!(returned_params, params);

    // Trailing guidance suffix search also matches and returns full verbatim text.
    let by_suffix = gateway(
        &registry,
        json!({"action": "search", "query": "GUIDANCE_SUFFIX_CRITICAL"}),
    )
    .await;
    assert_eq!(by_suffix["total"], 1);
    assert_eq!(by_suffix["tools"][0]["description"], long_desc);
}

#[tokio::test]
async fn search_index_returns_compact_utf8_cards_and_inspect_loads_lossless_schemas() {
    let registry = ToolRegistry::new();
    let long_desc = format!(
        "{}日本語テスト — GUIDANCE_SUFFIX_END",
        "é".repeat(INDEX_SUMMARY_CHARS - 2)
    );
    let short_desc = "Short lookup.";
    let params: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": {
            "filter_expr": {"type": "string", "description": "Filter syntax"},
            "page_size": {"type": "integer"}
        },
        "required": ["filter_expr"]
    }))
    .expect("schema");
    register_with_schema(
        &registry,
        "mcp_ledger_query",
        "mcp-ledger",
        &long_desc,
        params.clone(),
    );
    register_with_schema(
        &registry,
        "mcp_ledger_ping",
        "mcp-ledger",
        short_desc,
        JsonSchema::new("object"),
    );
    register(&registry, "terminal", "terminal", "Built-in shell");
    register_mcp_gateway(
        &registry,
        &["ledger".to_string()],
        Arc::new(|_: &ToolRegistry| {
            [
                "mcp_ledger_query".to_string(),
                "mcp_ledger_ping".to_string(),
            ]
            .into()
        }),
    );

    let indexed = gateway(&registry, json!({"action": "search", "detail": "index"})).await;
    assert_eq!(indexed["detail"], "index");
    assert_eq!(indexed["total"], 2);
    let cards = indexed["tools"].as_array().expect("cards array");
    let ping = &cards[0];
    assert_eq!(ping["name"], "mcp_ledger_ping");
    assert_eq!(ping["truncated"], false);
    assert!(ping.get("parameters").is_none());

    let query_card = &cards[1];
    assert_eq!(query_card["name"], "mcp_ledger_query");
    assert_eq!(query_card["truncated"], true);
    assert_eq!(
        query_card["summary"]
            .as_str()
            .expect("summary")
            .chars()
            .count(),
        INDEX_SUMMARY_CHARS
    );
    assert_eq!(query_card["description_bytes"], long_desc.len());
    assert!(query_card["schema_bytes"].as_u64().unwrap_or(0) > 0);
    assert_eq!(
        query_card["parameter_names"],
        json!(["filter_expr", "page_size"])
    );
    assert_eq!(query_card["required"], json!(["filter_expr"]));
    assert!(query_card.get("parameters").is_none());

    // Inspect returns verbatim descriptions and schemas for in-scope tools and hides others.
    let inspected = gateway(
        &registry,
        json!({
            "action": "inspect",
            "tool": "mcp_ledger_query",
            "tools": ["mcp_ledger_query", "terminal", "mcp_unknown"]
        }),
    )
    .await;
    let tools = inspected["tools"].as_array().expect("inspected tools");
    assert_eq!(
        tools.len(),
        1,
        "duplicates collapsed and out-of-scope omitted"
    );
    assert_eq!(tools[0]["name"], "mcp_ledger_query");
    assert_eq!(tools[0]["description"], long_desc);
    let returned_params: JsonSchema =
        serde_json::from_value(tools[0]["parameters"].clone()).expect("schema");
    assert_eq!(returned_params, params);
    assert_eq!(inspected["missing"], json!(["terminal", "mcp_unknown"]));
}

#[tokio::test]
async fn search_detail_and_inspect_validate_inputs() {
    let registry = gateway_registry();
    let null_tool_ok = gateway(
        &registry,
        json!({"action": "inspect", "tool": null, "tools": ["mcp_docs_search"]}),
    )
    .await;
    assert_eq!(null_tool_ok["tools"][0]["name"], "mcp_docs_search");
    let null_list_ok = gateway(
        &registry,
        json!({"action": "inspect", "tool": "mcp_docs_search", "tools": null}),
    )
    .await;
    assert_eq!(null_list_ok["tools"][0]["name"], "mcp_docs_search");

    let at_limit: Vec<String> = (0..MAX_INSPECT).map(|i| format!("mcp_t_{i}")).collect();
    let at_limit_ok = gateway(&registry, json!({"action": "inspect", "tools": at_limit})).await;
    assert_eq!(
        at_limit_ok["missing"].as_array().map(Vec::len),
        Some(MAX_INSPECT)
    );

    let too_many: Vec<String> = (0..=MAX_INSPECT).map(|i| format!("mcp_t_{i}")).collect();
    for bad in [
        json!({"action": "search", "detail": "brief"}),
        json!({"action": "search", "detail": 42}),
        json!({"action": "inspect"}),
        json!({"action": "inspect", "tool": null, "tools": null}),
        json!({"action": "inspect", "tool": "   "}),
        json!({"action": "inspect", "tools": "not-an-array"}),
        json!({"action": "inspect", "tools": [""]}),
        json!({"action": "inspect", "tools": too_many}),
    ] {
        let out = gateway(&registry, bad.clone()).await;
        assert!(out["error"].is_string(), "{bad}: {out}");
    }
}
