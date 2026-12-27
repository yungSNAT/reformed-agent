// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The rows of a saved session, and how they become messages again.

use hermes_core::{Message, MessageRole, ToolCall};
use serde_json::Value;

/// The messages in a saved session's rows, as providers accept them (see
/// [`paired_tool_rows`]). Rows with nothing in them are skipped.
pub fn messages_from_rows(items: &[Value]) -> Vec<Message> {
    let mut messages = Vec::new();
    for item in items {
        let role = item
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("user")
            .trim()
            .to_ascii_lowercase();
        let content = item
            .get("content")
            .or_else(|| item.get("text"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let message = match role.as_str() {
            "system" => (!content.is_empty()).then(|| Message::system(content)),
            "assistant" => {
                let tool_calls = item
                    .get("tool_calls")
                    .and_then(|value| serde_json::from_value::<Vec<ToolCall>>(value.clone()).ok());
                match tool_calls {
                    Some(calls) => Some(Message::assistant_with_tool_calls(
                        (!content.is_empty()).then_some(content),
                        calls,
                    )),
                    None => (!content.is_empty()).then(|| Message::assistant(content)),
                }
            }
            "tool" => {
                let supplied_id = item.get("tool_call_id").and_then(|v| v.as_str());
                let has_text = item.get("content").is_some_and(Value::is_string);
                (!content.is_empty() || (has_text && supplied_id.is_some_and(|id| !id.is_empty())))
                    .then(|| Message::tool_result(supplied_id.unwrap_or("tool_call"), content))
            }
            _ => (!content.is_empty()).then(|| Message::user(content)),
        };
        if let Some(mut message) = message {
            message.name = item.get("name").and_then(Value::as_str).map(str::to_owned);
            message.reasoning_content = item
                .get("reasoning_content")
                .and_then(Value::as_str)
                .map(str::to_owned);
            messages.push(message);
        }
    }
    paired_tool_rows(messages)
}

/// `messages` with each tool result straight after its call. Results that
/// answer no call and calls that have no result are dropped. Providers refuse
/// all of these.
pub(crate) fn paired_tool_rows(messages: Vec<Message>) -> Vec<Message> {
    let mut kept = Vec::with_capacity(messages.len());
    let mut rows = messages.into_iter().peekable();
    while let Some(mut head) = rows.next() {
        if head.role == MessageRole::Tool {
            continue;
        }
        // Older sessions have notes from the agent before the results.
        let (mut results, mut notes) = (Vec::new(), Vec::new());
        while let Some(row) =
            rows.next_if(|row| matches!(row.role, MessageRole::Tool | MessageRole::System))
        {
            if row.role == MessageRole::Tool {
                results.push(row);
            } else {
                notes.push(row);
            }
        }
        let mut answers = Vec::new();
        let mut calls = head.tool_calls.take().unwrap_or_default();
        calls.retain(|call| {
            let answer = results
                .iter()
                .position(|row| row.tool_call_id.as_ref() == Some(&call.id));
            answers.extend(answer.map(|at| results.remove(at)));
            answer.is_some()
        });
        head.tool_calls = (!calls.is_empty()).then_some(calls);
        if head.tool_calls.is_some() || head.content.is_some() {
            kept.push(head);
        }
        kept.append(&mut answers);
        kept.append(&mut notes);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_call_and_its_result_are_kept_together() {
        let calls = |ids: &[&str]| {
            let call = |id| json!({"id": id, "name": "terminal", "arguments": "{}"});
            json!(ids.iter().map(call).collect::<Vec<_>>())
        };
        let rows = [
            json!({"role": "Tool", "content": "before any call", "tool_call_id": "a"}),
            json!({"role": "User", "content": "Hello"}),
            json!({"role": "Assistant", "content": "", "tool_calls": calls(&["a", "b", "same", "same"])}),
            json!({"role": "System", "content": "a note"}),
            json!({"role": "Tool", "content": "result a", "tool_call_id": "a"}),
            json!({"role": "Tool", "content": "again", "tool_call_id": "a"}),
            json!({"role": "Tool", "content": "without an id"}),
            json!({"role": "Tool", "content": "first", "tool_call_id": "same"}),
            json!({"role": "Tool", "content": "second", "tool_call_id": "same"}),
            json!({"role": "Assistant", "content": "", "tool_calls": calls(&["c"])}),
            json!({"role": "Assistant", "content": "Done", "tool_calls": calls(&["d"])}),
            json!({"role": "Tool", "content": "from an earlier call", "tool_call_id": "c"}),
        ];

        let kept: Vec<_> = messages_from_rows(&rows)
            .into_iter()
            .map(|row| {
                let calls: Vec<_> = row.tool_calls.into_iter().flatten().collect();
                let ids: Vec<_> = calls.into_iter().map(|call| call.id).collect();
                (row.role, row.content.unwrap_or_default(), ids)
            })
            .collect();

        let row = |role, text: &str, ids: &[&str]| {
            let ids: Vec<_> = ids.iter().map(ToString::to_string).collect();
            (role, text.to_string(), ids)
        };
        assert_eq!(
            kept,
            [
                row(MessageRole::User, "Hello", &[]),
                row(MessageRole::Assistant, "", &["a", "same", "same"]),
                row(MessageRole::Tool, "result a", &[]),
                row(MessageRole::Tool, "first", &[]),
                row(MessageRole::Tool, "second", &[]),
                row(MessageRole::System, "a note", &[]),
                row(MessageRole::Assistant, "Done", &[]),
            ]
        );
    }
}
