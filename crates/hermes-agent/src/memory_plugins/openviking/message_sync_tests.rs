//! Message sync helpers. Expected values follow the Python plugin this port replaced
//! (OpenViking `e855796c`, `examples/hermes-plugin/__init__.py`: `_preview`,
//! `_tool_call_input`, `_tool_result_status`, `_extract_current_turn_messages`).

use super::*;

#[test]
fn preview_escapes_newlines_and_cuts_long_text_at_160() {
    assert_eq!(preview_sync_value("a\nb"), "a\\nb");
    let exact = "x".repeat(160);
    assert_eq!(preview_sync_value(&exact), exact);
    assert_eq!(
        preview_sync_value("y".repeat(200)),
        format!("{}...", "y".repeat(160))
    );
    // The escape counts towards the limit: 159 characters plus "\\n" is 161.
    let escaped = format!("{}\n", "z".repeat(159));
    assert_eq!(
        preview_sync_value(escaped),
        format!("{}\\...", "z".repeat(159))
    );
}

#[test]
fn tool_call_input_parses_arguments_into_an_object() {
    let cases = [
        (
            json!({"function": {"arguments": {"a": 1}}}),
            json!({"a": 1}),
        ),
        (
            json!({"function": {"arguments": "{\"cmd\":\"ls\"}"}}),
            json!({"cmd": "ls"}),
        ),
        (
            json!({"function": {"arguments": "[1,2]"}}),
            json!({"value": [1, 2]}),
        ),
        (
            json!({"function": {"arguments": "not json"}}),
            json!({"value": "not json"}),
        ),
        (json!({"function": {"arguments": "   "}}), json!({})),
        (json!({"args": "{\"k\":\"v\"}"}), json!({"k": "v"})),
        (json!({"args": 7}), json!({"value": 7})),
        (json!({"id": "call_1"}), json!({})),
        // A null `function.arguments` falls through; an unparsable string is
        // kept as written.
        (
            json!({"function": {"arguments": null}, "args": {"k": 1}}),
            json!({"k": 1}),
        ),
        (
            json!({"function": {"arguments": " not json "}}),
            json!({"value": " not json "}),
        ),
    ];
    for (tool_call, expected) in cases {
        assert_eq!(tool_call_input(&tool_call), expected, "{tool_call}");
    }
}

#[test]
fn tool_result_status_reads_aliases_then_the_json_result() {
    let cases = [
        (json!({"status": "FAILED", "content": "ok"}), "error"),
        (
            json!({"tool_status": "Success", "content": "{\"exit_code\": 1}"}),
            "completed",
        ),
        (json!({"content": "{\"success\": false}"}), "error"),
        (json!({"content": "{\"exit_code\": 2}"}), "error"),
        (json!({"content": "{\"exit_code\": 0}"}), "completed"),
        (json!({"content": "{\"error\": \"boom\"}"}), "error"),
        (
            json!({"status": "pending", "content": "plain output"}),
            "completed",
        ),
        (json!({"content": ""}), "completed"),
        // A JSON status alias, Python truthiness for error, no is_error, no trim,
        // tool_status when status is blank or null, and a bool exit code.
        (json!({"content": "{\"status\": \"Failed\"}"}), "error"),
        (json!({"content": "{\"error\": \"\"}"}), "completed"),
        (json!({"content": "{\"error\": 0}"}), "completed"),
        (json!({"content": "{\"error\": false}"}), "completed"),
        (json!({"content": "{\"error\": []}"}), "completed"),
        (json!({"content": "{\"error\": {\"m\": 1}}"}), "error"),
        (json!({"content": "{\"is_error\": true}"}), "completed"),
        (json!({"status": " failed ", "content": "ok"}), "completed"),
        (json!({"status": "", "tool_status": "failed"}), "error"),
        (json!({"status": null, "tool_status": "error"}), "error"),
        (json!({"content": "{\"exit_code\": true}"}), "error"),
        (
            json!({"content": "{\"exit_code\": 18446744073709551615}"}),
            "error",
        ),
        (json!({"content": "{\"exit_code\": 1.5}"}), "completed"),
        (json!({"content": "[1]"}), "completed"),
    ];
    for (message, expected) in cases {
        assert_eq!(tool_result_status(&message), expected, "{message}");
    }
}

#[test]
fn current_turn_falls_back_to_the_nearest_user_and_needs_one() {
    let messages = vec![
        json!({"role": "user", "content": "old question"}),
        json!({"role": "assistant", "content": "old answer"}),
        json!({"role": "user", "content": "new question"}),
        json!({"role": "assistant", "content": "new answer"}),
    ];

    assert_eq!(
        extract_current_turn_messages(&messages, "no such text", "new answer"),
        messages[2..].to_vec(),
        "an unmatched user text takes the nearest user before the end"
    );
    assert_eq!(
        extract_current_turn_messages(&messages, "old question", "old answer"),
        messages[..2].to_vec(),
        "a matched assistant ends the turn early"
    );
    assert!(
        extract_current_turn_messages(&[json!({"role": "assistant", "content": "hi"})], "", "")
            .is_empty(),
        "no user message gives no turn"
    );
    assert!(extract_current_turn_messages(&[], "q", "a").is_empty());
}

#[test]
fn current_turn_ends_at_the_assistant_not_trailing_tool_messages() {
    let messages = vec![
        json!({"role": "user", "content": "question"}),
        json!({"role": "assistant", "content": "answer"}),
        json!({"role": "tool", "content": "late tool output"}),
    ];

    assert_eq!(
        extract_current_turn_messages(&messages, "question", "answer"),
        messages[..2].to_vec()
    );
}
