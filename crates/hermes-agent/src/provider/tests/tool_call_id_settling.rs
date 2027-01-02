// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use serde_json::json;

fn make_tool_call(id: &str, args: &str) -> hermes_core::ToolCall {
    hermes_core::ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: "read_file".into(),
            arguments: args.into(),
        },
        extra_content: None,
    }
}

#[test]
fn has_settled_tool_call_ids_covers_all_lengths_and_invalid_cases() {
    let named = |id: &str| make_tool_call(id, "{}");
    let mut unnamed = make_tool_call("a", "{}");
    unnamed.function.name = "   ".into();
    assert!(has_settled_tool_call_ids(&[]));
    assert!(has_settled_tool_call_ids(&[named("a")]));
    assert!(!has_settled_tool_call_ids(&[named("   ")]));
    assert!(!has_settled_tool_call_ids(&[named(" a ")]));
    assert!(!has_settled_tool_call_ids(&[unnamed]));
    assert!(has_settled_tool_call_ids(&[named("a"), named("b")]));
    assert!(!has_settled_tool_call_ids(&[named("a"), named("a")]));
    assert!(!has_settled_tool_call_ids(&[named("a"), named("")]));
    assert!(!has_settled_tool_call_ids(&[named(""), named("a")]));
    assert!(has_settled_tool_call_ids(&[
        named("a"),
        named("b"),
        named("c"),
    ]));
    assert!(!has_settled_tool_call_ids(&[
        named("a"),
        named("b"),
        named("a"),
    ]));
    assert!(!has_settled_tool_call_ids(&[
        named("a"),
        named("b"),
        named(" "),
    ]));
}

#[test]
fn blank_named_calls_return_none_and_keep_fallback_index_parity() {
    let blank_only = json!({
        "tool_calls": [
            {"id": "call_0", "function": {"name": "   ", "arguments": "{}"}}
        ]
    });
    assert!(parse_openai_tool_calls(&blank_only, false).is_none());

    let prefixed = json!({
        "tool_calls": [
            {"id": "call_0", "function": {"name": " ", "arguments": "{}"}},
            {"function": {"name": "read_file", "arguments": "{}"}}
        ]
    });
    let parsed = parse_openai_tool_calls(&prefixed, false).expect("named call parsed");
    assert_eq!(parsed.len(), 1);
    assert_eq!(
        parsed[0].id,
        deterministic_fallback_tool_call_id(0, "read_file", "{}")
    );

    let mut streamed = vec![
        hermes_core::ToolCall {
            id: "call_0".into(),
            function: hermes_core::FunctionCall {
                name: " ".into(),
                arguments: "{}".into(),
            },
            extra_content: None,
        },
        make_tool_call("", "{}"),
    ];
    settle_tool_call_ids(&mut streamed);
    assert_eq!(streamed, parsed);
}

#[test]
fn anthropic_parse_response_settles_ids_and_drops_orphaned_blank_blocks() {
    let blank_only = json!({
        "content": [
            {"type": "thinking", "thinking": "plan", "signature": "sig-0"},
            {"type": "text", "text": "done"},
            {"type": "tool_use", "id": "t0", "name": "   ", "input": {}}
        ],
        "model": "claude-3-5-sonnet-20241022",
        "stop_reason": "tool_use"
    });
    let empty = super::AnthropicProvider::parse_response(&blank_only).expect("blank anthropic");
    assert!(empty.message.tool_calls.is_none());
    assert!(empty.message.anthropic_content_blocks.is_none());

    let mixed = json!({
        "content": [
            {"type": "thinking", "thinking": "step", "signature": "sig-1"},
            {"type": "tool_use", "id": "  toolu_1  ", "name": "read_file", "input": {"path": "a"}},
            {"type": "redacted_thinking", "data": "cipher"},
            {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "a"}},
            {"type": "tool_use", "id": "t_blank", "name": " ", "input": {}},
            {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "b"}},
            {"type": "tool_use", "id": "   ", "name": "read_file"}
        ],
        "model": "claude-3-5-sonnet-20241022",
        "stop_reason": "tool_use"
    });
    let resp = super::AnthropicProvider::parse_response(&mixed).expect("mixed anthropic");
    let calls = resp.message.tool_calls.expect("settled anthropic calls");
    let fallback = deterministic_fallback_tool_call_id(3, "read_file", "{}");
    let ids: Vec<&str> = calls.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["toolu_1", "toolu_1_d2", fallback.as_str()]);
    let blocks = resp
        .message
        .anthropic_content_blocks
        .expect("interleaved blocks");
    assert_eq!(blocks.len(), 5);
    assert_eq!(blocks[0]["signature"], "sig-1");
    assert_eq!(blocks[1]["id"], "toolu_1");
    assert_eq!(blocks[2]["type"], "redacted_thinking");
    assert_eq!(blocks[3]["id"], "toolu_1_d2");
    assert_eq!(blocks[4]["id"], fallback);
}

#[test]
fn anthropic_unsigned_thinking_with_tool_use_omits_interleaved_blocks() {
    let unsigned = json!({
        "content": [
            {"type": "thinking", "thinking": "unsigned"},
            {"type": "tool_use", "id": "t_missing_name", "input": {}},
            {"type": "tool_use", "id": "t1", "name": "read_file", "input": {"path": "a"}}
        ],
        "model": "claude-3-5-sonnet-20241022",
        "stop_reason": "tool_use"
    });
    let resp = super::AnthropicProvider::parse_response(&unsigned).expect("unsigned anthropic");
    let calls = resp.message.tool_calls.expect("named tool_use");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "t1");
    assert!(resp.message.anthropic_content_blocks.is_none());
}

#[test]
fn streamed_calls_trim_whitespace_and_reject_blank_ids() {
    let a = r#"{"path":"a"}"#;
    let mut single = vec![make_tool_call("  keep  ", a)];
    settle_tool_call_ids(&mut single);
    assert_eq!(single[0].id, "keep");

    let mut mixed = vec![
        make_tool_call("  x ", a),
        make_tool_call("x", a),
        make_tool_call("   ", a),
    ];
    settle_tool_call_ids(&mut mixed);
    assert_eq!(mixed.len(), 2);
    assert_eq!(mixed[0].id, "x");
    assert_eq!(
        mixed[1].id,
        deterministic_fallback_tool_call_id(2, "read_file", a)
    );
}

#[test]
fn streamed_calls_distinguish_retransmission_from_a_reused_id() {
    let a = r#"{"path":"a"}"#;
    let b = r#"{"path":"b"}"#;
    let mut calls = vec![make_tool_call("", a)];
    settle_tool_call_ids(&mut calls);
    assert_eq!(
        calls[0].id,
        deterministic_fallback_tool_call_id(0, "read_file", a)
    );
    let mut mixed = vec![
        make_tool_call("a", a),
        make_tool_call("b", a),
        make_tool_call("", b),
    ];
    settle_tool_call_ids(&mut mixed);
    assert_eq!(
        mixed[2].id,
        deterministic_fallback_tool_call_id(2, "read_file", b)
    );
    let mut calls = vec![make_tool_call("a", a), make_tool_call("b", a)];
    settle_tool_call_ids(&mut calls);
    assert_eq!(calls.len(), 2);
    calls.extend([
        make_tool_call("a", b),
        make_tool_call("a", a),
        make_tool_call("a_d2", a),
        make_tool_call("", b),
        make_tool_call("", b),
    ]);
    calls[2].extra_content = Some(json!({"trace": 2}));
    settle_tool_call_ids(&mut calls);
    let ids: Vec<_> = calls.iter().map(|c| c.id.as_str()).collect();
    let fifth = deterministic_fallback_tool_call_id(5, "read_file", b);
    let sixth = deterministic_fallback_tool_call_id(6, "read_file", b);
    assert_eq!(ids, ["a", "b", "a_d2", "a_d2_d2", &fifth, &sixth]);
    assert_eq!(calls[2].function.arguments, b);
    assert_eq!(calls[2].extra_content, Some(json!({"trace": 2})));
}

#[test]
fn a_cut_reply_keeps_only_its_last_call_blank() {
    let first = json!({"id": "a", "function": {"name": "first", "arguments": ""}});
    let last = json!({"id": "b", "function": {"name": "last", "arguments": ""}});
    let calls = parse_openai_tool_calls(&json!({"tool_calls": [first, last]}), true).unwrap();
    let arguments: Vec<_> = (calls.iter())
        .map(|call| call.function.arguments.as_str())
        .collect();
    assert_eq!(arguments, ["{}", ""]);
}

#[test]
fn tool_call_retry_in_a_pair_keeps_one_result_on_both_transports() {
    let call = json!({"id": "x", "function": {"name": "get", "arguments": "{}"}});
    let mut calls = parse_openai_tool_calls(&json!({"tool_calls": [call, call]}), false).unwrap();
    assert_eq!(calls.len(), 1);
    calls.push(calls[0].clone());
    settle_tool_call_ids(&mut calls);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "x");
}

#[test]
fn tool_call_retries_match_repaired_arguments_and_keep_the_first_metadata() {
    let msg = json!({
        "tool_calls": [
            {"id": "x", "function": {"name": "get", "arguments": {"a": 1}},
             "extra_content": {"trace": 1}},
            {"id": " ", "call_id": " x ",
             "function": {"name": "get", "arguments": "{\"a\":1}"}},
            {"id": "x", "function": {"name": "list", "arguments": {"a": 1}}},
            {"id": "x", "function": {"name": "get", "arguments": null}},
            {"id": "x", "function": {"name": "get", "arguments": "{}"}}
        ]
    });
    let calls = parse_openai_tool_calls(&msg, false).unwrap();
    let ids: Vec<_> = calls.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["x", "x_d2", "x_d3"]);
    assert_eq!(calls[0].extra_content, Some(json!({"trace": 1})));
    assert_eq!(calls[1].function.name, "list");
    assert_eq!(calls[2].function.arguments, "{}");

    let mut stream = calls.clone();
    for call in &mut stream {
        call.id = "x".into();
    }
    settle_tool_call_ids(&mut stream);
    assert_eq!(stream, calls);
}

#[test]
fn tool_call_suffixes_skip_occupied_slots_on_both_transports() {
    let ids = ["a_d2", "a", "a", "a_d4", "a", "a_d2", "a"];
    let input: Vec<_> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| json!({"id": id, "function": {"name": "get", "arguments": {"n": i}}}))
        .collect();
    let parsed = parse_openai_tool_calls(&json!({"tool_calls": input}), false).unwrap();
    let assigned: Vec<_> = parsed.iter().map(|call| call.id.as_str()).collect();
    assert_eq!(
        assigned,
        ["a_d2", "a", "a_d3", "a_d4", "a_d5", "a_d2_d2", "a_d6"]
    );

    let mut stream = parsed.clone();
    for (call, id) in stream.iter_mut().zip(ids) {
        call.id = id.into();
    }
    settle_tool_call_ids(&mut stream);
    assert_eq!(stream, parsed);
}

#[test]
fn tool_call_fallback_collisions_preserve_both_requests_in_either_order() {
    for (index, copies) in [(0, 1), (1, 1), (0, 2), (1, 2)] {
        let id = deterministic_fallback_tool_call_id(index, "get", "{}");
        let explicit = json!({"id": id, "function": {"name": "get"}});
        let mut calls = vec![explicit; copies];
        calls.insert(index, json!({"function": {"name": "get"}}));
        let parsed = parse_openai_tool_calls(&json!({"tool_calls": calls}), false).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, id);
        assert_eq!(parsed[1].id, format!("{id}_d2"));

        let mut stream = vec![parsed[0].clone(); copies + 1];
        stream[index].id.clear();
        settle_tool_call_ids(&mut stream);
        assert_eq!(stream, parsed);
    }
}

#[test]
fn parse_openai_tool_calls_deduplicates_provider_calls_before_id_repair() {
    let msg = json!({
        "tool_calls": [
            {
                "id": "call_blank_name",
                "function": {"name": "   ", "arguments": "{}"}
            },
            {
                "id": "call_same",
                "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}
            },
            {
                "id": "call_same",
                "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}
            },
            {
                "id": "call_other",
                "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}
            }
        ]
    });

    let calls = parse_openai_tool_calls(&msg, false).expect("tool_calls parsed");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].id, "call_same");
    assert_eq!(calls[1].id, "call_other");
}

#[test]
fn parse_openai_tool_calls_settles_missing_blank_call_id_and_duplicates() {
    let msg = json!({
        "tool_calls": [
            {
                "function": {"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}
            },
            {
                "id": "   ",
                "call_id": "  resp_call_1  ",
                "function": {"name": "read_file", "arguments": "{\"path\":\"b.rs\"}"}
            },
            {
                "id": "call_0",
                "function": {"name": "terminal", "arguments": "{\"command\":\"ls\"}"}
            },
            {
                "id": "call_0",
                "function": {"name": "terminal", "arguments": "{\"command\":\"pwd\"}"}
            },
            {
                "id": "call_0_d2",
                "function": {"name": "terminal", "arguments": "{\"command\":\"id\"}"}
            },
            {
                "id": "call_0",
                "function": {"name": "terminal", "arguments": "{\"command\":\"whoami\"}"}
            }
        ]
    });

    let first = parse_openai_tool_calls(&msg, false).expect("tool_calls parsed");
    let second = parse_openai_tool_calls(&msg, false).expect("deterministic replay");
    assert_eq!(first.len(), 6);
    assert!(first[0].id.starts_with("call_") && first[0].id.len() == 21);
    assert_eq!(
        first[0].id, second[0].id,
        "fallback ID must be deterministic"
    );
    assert_eq!(first[1].id, "resp_call_1");
    assert_eq!(first[2].id, "call_0");
    assert_eq!(first[3].id, "call_0_d2");
    assert_eq!(first[4].id, "call_0_d2_d2");
    assert_eq!(first[5].id, "call_0_d3");
}

#[test]
fn parse_sse_tool_calls_falls_back_to_call_id_and_ignores_blank_ids() {
    let delta = json!({
        "tool_calls": [
            {
                "index": 0,
                "id": "  ",
                "call_id": " call_sse_1 ",
                "function": {"name": "read_file"}
            },
            {"index": 1, "id": "   ", "function": {"arguments": "{}"}}
        ]
    });
    let calls = parse_sse_tool_calls(Some(&delta)).expect("sse deltas");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].id.as_deref(), Some("call_sse_1"));
    assert_eq!(calls[1].id, None);
}
