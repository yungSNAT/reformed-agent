// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[test]
fn test_parse_hermes_xml_format() {
    let content = r#"
I'll look that up for you.

<function_calls>
<invoke name="search">
<parameter name="query">rust async traits</parameter>
</invoke>
</function_calls>
"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "search");
    let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(args["query"], "rust async traits");
}

#[test]
fn test_parse_tool_call_json_format() {
    let content = r#"
Let me run that.
```tool_call
{"name": "calculator", "arguments": {"expr": "2+2"}}
```
"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "calculator");
    let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(args["expr"], "2+2");
}

#[test]
fn test_invalid_json_in_tool_call_tags() {
    let content = r#"
```tool_call
{bad json!!!}
```
"#;
    let error = parse_tool_calls(content).unwrap_err();
    assert!(
        matches!(&error, AgentError::InvalidToolCall(message) if message.contains("Invalid JSON")),
        "{error:?}"
    );
}

#[test]
fn loose_json_tool_call_recovers_nested_arguments_with_escaped_delimiters() {
    let content = r#"<tool_call>
preface {"name": "catalog", "arguments": {"query":{"text":"a \"quoted} {name\""}}} trailing text
</tool_call>"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "catalog");
    let arguments: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(
        arguments,
        serde_json::json!({"query":{"text":"a \"quoted} {name\""}})
    );
}

#[test]
fn loose_json_tool_call_skips_incomplete_payloads() {
    for content in [
        r#"<tool_call>42</tool_call>"#,
        r#"<tool_call>{"name":0, "arguments":{}}</tool_call>"#,
        r#"<tool_call>{"name": "unfinished</tool_call>"#,
        r#"<tool_call>{"name":"catalog","args":</tool_call>"#,
        r#"<tool_call>{"name":"catalog","arguments":[</tool_call>"#,
        r#"<tool_call>{"name":"catalog","arguments":{"items": [</tool_call>"#,
    ] {
        assert!(parse_tool_calls(content).unwrap().is_empty(), "{content}");
    }
}

#[test]
fn tool_use_skips_nameless_calls_and_normalizes_scalar_arguments() {
    let content = r#"
<tool_use><description>ignored</description></tool_use>
<tool_use><name> </name></tool_use>
<tool_use><name>count</name><arguments>7</arguments></tool_use>
<tool_use><name>status</name></tool_use>
"#;
    let calls = parse_tool_calls(content).unwrap();
    let calls: Vec<_> = calls
        .iter()
        .map(|call| {
            (
                call.function.name.as_str(),
                call.function.arguments.as_str(),
            )
        })
        .collect();
    assert_eq!(calls, [("count", r#"{"value":7}"#), ("status", "{}")]);
}

#[test]
fn fenced_tool_call_reports_a_missing_name() {
    let fence = "```";
    for payload in [
        r#"{"arguments":{"n":1}}"#,
        r#"{"name":"  ","arguments":{}}"#,
    ] {
        let content = format!("{fence}tool_call\n{payload}\n{fence}");
        assert!(matches!(
            parse_tool_calls(&content),
            Err(AgentError::InvalidToolCall(message)) if message.contains("Missing 'name' field")
        ));
    }
}

#[test]
fn tool_call_attribute_preserves_scalar_arguments_through_a_round_trip() {
    let content = r#"<tool_call name="measure"><arguments>7</arguments></tool_call>"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.arguments, r#"{"value":7}"#);
    let rendered = format_tool_calls(&calls);
    let reparsed = parse_tool_calls(&rendered).unwrap();
    assert_eq!(reparsed[0].function.name, "measure");
    assert_eq!(reparsed[0].function.arguments, r#"{"value":7}"#);
}

#[test]
fn xml_formatter_keeps_the_call_when_arguments_are_not_an_object() {
    let input = r#"<tool_call>{"name":"status","arguments":[1,2]}</tool_call>"#;
    let calls = parse_tool_calls(input).unwrap();
    assert_eq!(calls[0].function.arguments, "[1,2]");
    let formatted = format_tool_calls(&calls);
    assert!(!formatted.contains("<parameter"));
    let reparsed = parse_tool_calls(&formatted).unwrap();
    assert_eq!(reparsed.len(), 1);
    assert_eq!(reparsed[0].function.name, "status");
    assert_eq!(reparsed[0].function.arguments, "{}");
}

#[test]
fn loose_json_scanner_skips_escape_pairs_and_rejects_non_object_openings() {
    let raw = r#""name": "sample\"name""#;
    assert_eq!(
        extract_json_string_value_from_key(raw, 0).as_deref(),
        Some(r#"sample\"name"#)
    );
    assert_eq!(find_balanced_json_object_bounds("prefix{}", 0), None);
    assert_eq!(
        find_balanced_json_object_bounds("prefix{}", 6),
        Some((6, 8))
    );
}

#[test]
fn registered_parser_is_retrievable_by_its_distinct_name() {
    let name = "hermes-test-registry-contract";
    assert!(get_parser(name).is_none());
    register_parser(name, Box::new(HermesToolCallParser));
    let parser = get_parser(name).unwrap();
    let calls = parser
        .parse(r#"<tool_call>{"name":"catalog"}</tool_call>"#)
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "catalog");
}

#[test]
fn test_separate_text_and_calls() {
    let content = r#"
Hello! Let me search for that.

<function_calls>
<invoke name="search">
<parameter name="query">test</parameter>
</invoke>
</function_calls>
"#;
    let (text, calls) = separate_text_and_calls(content);
    assert!(!calls.is_empty());
    assert!(!text.contains("function_calls"));
    assert!(text.contains("Hello"));
}

/// The arguments of the one call in `content`.
fn only_arguments(content: &str) -> serde_json::Value {
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 1, "{content}");
    serde_json::from_str(&calls[0].function.arguments).unwrap()
}

#[test]
fn an_argument_on_several_lines_is_kept_whole() {
    for (raw, text) in [
        (
            "def total(rows):\n    return sum(rows)\n",
            "def total(rows):\n    return sum(rows)\n",
        ),
        ("\n    a: 1\n    b: 2\n", "    a: 1\n    b: 2"),
        (
            "close </parameter>\nor </argument>\nlast",
            "close </parameter>\nor </argument>\nlast",
        ),
    ] {
        let expected = serde_json::json!({"path": "report.py", "content": text});
        let invoke = format!(
            "<function_calls>\n<invoke name=\"write_file\">\n\
             <parameter name=\"path\"> report.py </parameter>\n\
             <parameter name=\"content\">{raw}</parameter>\n\
             </invoke>\n</function_calls>"
        );
        assert_eq!(only_arguments(&invoke), expected);
        let tool_call = format!(
            "<tool_call name=\"write_file\">\n\
             <argument name=\"path\">\nreport.py\n</argument>\n\
             <argument name=\"content\">{raw}</argument>\n\
             </tool_call>"
        );
        assert_eq!(only_arguments(&tool_call), expected);

        // A formatted call reads back the same.
        let formatted = format_tool_calls(&parse_tool_calls(&invoke).unwrap());
        assert_eq!(only_arguments(&formatted), expected);
    }
}

#[test]
fn an_unclosed_argument_does_not_swallow_the_next() {
    let content = "<function_calls><invoke name=\"search\">\
         <parameter name=\"path\">src\n\
         <parameter name=\"query\">rust</parameter>\
         </invoke></function_calls>";
    assert_eq!(
        only_arguments(content),
        serde_json::json!({"query": "rust"})
    );
}

#[test]
fn test_no_tool_calls() {
    let content = "Just a plain message.";
    let calls = parse_tool_calls(content).unwrap();
    assert!(calls.is_empty());
}

#[test]
fn test_parse_tool_call_xml_variant() {
    let content = r#"
<tool_call name="skill_view">
<argument name="skill">contextlattice-master-router</argument>
</tool_call>
<tool_call name="terminal">
<argument name="command">"pwd"</argument>
</tool_call>
"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].function.name, "skill_view");
    let args0: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(args0["skill"], "contextlattice-master-router");
    assert_eq!(calls[1].function.name, "terminal");
    let args1: serde_json::Value = serde_json::from_str(&calls[1].function.arguments).unwrap();
    assert_eq!(args1["command"], "pwd");
}

#[test]
fn test_parse_tool_call_xml_arguments_payload_variant() {
    let content = r#"
<tool_call name="contextlattice_context_pack">
<arguments>{"query":"repo state","max_items":20}</arguments>
</tool_call>
"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "contextlattice_context_pack");
    let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(args["query"], "repo state");
    assert_eq!(args["max_items"], 20);
}

#[test]
fn test_parse_tool_use_name_arguments_variant() {
    let content = r#"
<tool_use>
<name>shell_exec</name>
<arguments>{"cmd":"pwd","timeout_ms":10000}</arguments>
</tool_use>
"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "shell_exec");
    let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(args["cmd"], "pwd");
    assert_eq!(args["timeout_ms"], 10000);
}

#[test]
fn test_parse_bare_tool_call_json_payload() {
    let content = r#"
Proceeding.
<tool_call>
{"name":"terminal","arguments":{"command":"pwd"}}
</tool_call>
"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "terminal");
    let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(args["command"], "pwd");
}

#[test]
fn test_parse_tool_call_code_fence_json_array_payload() {
    let content = r#"
```tool_call
[{"name":"terminal","arguments":{"command":"pwd"}},{"name":"skill_view","arguments":{"skill":"solana"}}]
```
"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].function.name, "terminal");
    assert_eq!(calls[1].function.name, "skill_view");
}

#[test]
fn test_separate_text_and_calls_removes_tool_call_xml_variant() {
    let content = r#"
Proceeding with discovery now.
<tool_call name="skill_view">
<argument name="skill">contextlattice-local-runtime-check</argument>
</tool_call>
"#;
    let (text, calls) = separate_text_and_calls(content);
    assert_eq!(calls.len(), 1);
    assert!(!text.contains("<tool_call"));
    assert!(text.contains("Proceeding with discovery now."));
}

#[test]
fn test_separate_text_and_calls_removes_bare_tool_call_block() {
    let content = r#"
Ready.
<tool_call>
{"name":"terminal","arguments":{"command":"pwd"}}
</tool_call>
"#;
    let (text, calls) = separate_text_and_calls(content);
    assert_eq!(calls.len(), 1);
    assert_eq!(text.trim(), "Ready.");
}

#[test]
fn test_separate_text_and_calls_removes_tool_use_block() {
    let content = r#"
Proceeding now.
<tool_use>
<name>contextlattice_search</name>
<arguments>{"query":"connectivity probe","limit":5}</arguments>
</tool_use>
"#;
    let (text, calls) = separate_text_and_calls(content);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.name, "contextlattice_search");
    assert_eq!(text.trim(), "Proceeding now.");
    assert!(!text.contains("<tool_use>"));
}

#[test]
fn test_round_trip_format() {
    let calls = vec![ToolCall {
        id: "call_1".to_string(),
        function: FunctionCall {
            name: "read_file".to_string(),
            arguments: r#"{"path":"/tmp/test.txt"}"#.to_string(),
        },
        extra_content: None,
    }];
    let formatted = format_tool_calls(&calls);
    assert!(formatted.contains("<function_calls>"));
    assert!(formatted.contains("<invoke name=\"read_file\">"));
    assert!(formatted.contains("<parameter name=\"path\">"));
}

#[test]
fn test_multiple_tool_calls_xml() {
    let content = r#"
<function_calls>
<invoke name="search">
<parameter name="query">rust</parameter>
</invoke>
<invoke name="read_file">
<parameter name="path">/tmp/a.txt</parameter>
</invoke>
</function_calls>
"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].function.name, "search");
    assert_eq!(calls[1].function.name, "read_file");
}

#[test]
fn test_get_parser_registry() {
    let parser = get_parser("hermes");
    assert!(parser.is_some());

    let parser = get_parser("nonexistent");
    assert!(parser.is_none());
}

#[test]
fn test_parameter_json_value_parsing() {
    let content = r#"
<function_calls>
<invoke name="configure">
<parameter name="count">42</parameter>
<parameter name="enabled">true</parameter>
<parameter name="label">hello world</parameter>
</invoke>
</function_calls>
"#;
    let calls = parse_tool_calls(content).unwrap();
    assert_eq!(calls.len(), 1);
    let args: serde_json::Value = serde_json::from_str(&calls[0].function.arguments).unwrap();
    assert_eq!(args["count"], 42);
    assert_eq!(args["enabled"], true);
    assert_eq!(args["label"], "hello world");
}

#[test]
fn test_next_call_id_returns_unique_prefixed_ids() {
    let first = next_call_id();
    let second = next_call_id();
    assert!(first.starts_with("call_"));
    assert!(second.starts_with("call_"));
    assert_ne!(first, second);
}
