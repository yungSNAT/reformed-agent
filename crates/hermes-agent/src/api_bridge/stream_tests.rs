use super::*;
use serde_json::json;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn fixture(events: &[Value]) -> (MockServer, CodexProvider) {
    let server = MockServer::start().await;
    let body = events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect::<String>();
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;
    let provider =
        CodexProvider::openai_pro("fixture", "fixture-model").with_base_url(server.uri());
    (server, provider)
}

fn added(index: u32, id: &str, call: &str) -> Value {
    json!({"type":"response.output_item.added","output_index":index,
        "item":{"type":"function_call","id":id,"call_id":call,"name":"lookup","arguments":""}})
}

fn completed() -> Value {
    json!({"type":"response.completed","response":{"status":"completed","output":[],
        "usage":{"input_tokens":5,"output_tokens":7}}})
}

async fn streamed(provider: &CodexProvider) -> Vec<Result<StreamChunk, AgentError>> {
    provider
        .chat_completion_stream(&[Message::user("hi")], &[], None, None, None, None)
        .collect()
        .await
}

async fn collected(provider: &CodexProvider) -> Result<LlmResponse, AgentError> {
    provider
        .chat_completion(&[Message::user("hi")], &[], None, None, None, None)
        .await
}

#[tokio::test]
async fn parallel_calls_settle_once_in_output_order_for_both_consumers() {
    let (_server, provider) = fixture(&[
        added(3, "b", "second"),
        added(0, "a", "first"),
        json!({"type":"response.function_call_arguments.delta","item_id":"b","delta":"{\"id\":"}),
        json!({"type":"response.function_call_arguments.delta","item_id":"rotated","output_index":0,"delta":"{\"id\":1}"}),
        json!({"type":"response.function_call_arguments.delta","item_id":"b","delta":"2}"}),
        json!({"type":"response.output_item.done","output_index":3,"item":{
            "type":"function_call","call_id":"second","id":"changed","name":"find","arguments":"{\"id\":3}"}}),
        completed(),
    ]).await;
    let response = collected(&provider).await.unwrap();
    let calls = response.message.tool_calls.unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        (
            &*calls[0].id,
            &*calls[0].function.name,
            &*calls[0].function.arguments
        ),
        ("first", "lookup", "{\"id\":1}")
    );
    assert_eq!(
        (
            &*calls[1].id,
            &*calls[1].function.name,
            &*calls[1].function.arguments
        ),
        ("second", "find", "{\"id\":3}")
    );
    assert_eq!(response.usage.unwrap().total_tokens, 12);
    let chunks = streamed(&provider)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        chunks.last().unwrap().usage.as_ref().unwrap().total_tokens,
        12
    );
    let deltas: Vec<_> = chunks
        .iter()
        .filter_map(|c| c.delta.as_ref()?.tool_calls.as_ref())
        .flatten()
        .collect();
    assert_eq!(deltas.len(), 2);
    for (i, (delta, call)) in deltas.iter().zip(&calls).enumerate() {
        assert_eq!(delta.index as usize, i);
        assert_eq!(delta.id.as_deref(), Some(call.id.as_str()));
        let function = delta.function.as_ref().unwrap();
        assert_eq!(function.name.as_deref(), Some(call.function.name.as_str()));
        assert_eq!(
            function.arguments.as_deref(),
            Some(call.function.arguments.as_str())
        );
    }
}

#[tokio::test]
async fn final_call_id_can_arrive_on_done_and_blank_arguments_are_an_empty_object() {
    let (_server, provider) = fixture(&[
        added(0, "a", ""),
        added(1, "b", "two"),
        json!({"type":"response.function_call_arguments.delta","item_id":"b","delta":"partial"}),
        json!({"type":"response.function_call_arguments.done","item_id":"b","arguments":"  "}),
        json!({"type":"response.output_item.done","output_index":0,"item":{
            "type":"function_call","id":"new","call_id":"one","name":"lookup","arguments":"{}"}}),
        completed(),
    ])
    .await;
    let calls = collected(&provider)
        .await
        .unwrap()
        .message
        .tool_calls
        .unwrap();
    assert_eq!(
        calls.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["one", "two"]
    );
    assert_eq!(calls[1].function.arguments, "{}");
}

#[tokio::test]
async fn failed_or_cut_streams_never_dispatch_a_pending_call() {
    for terminal in [
        None,
        Some(json!({"type":"response.failed","response":{"status":"failed"}})),
        Some(json!({"type":"response.completed"})),
        Some(json!({"type":"response.completed","response":null})),
        Some(json!({"type":"response.completed","response":{"status":"in_progress"}})),
        Some(json!({"type":"response.completed","response":{"output":false}})),
        Some(json!({"type":"error","message":"closed"})),
    ] {
        let mut events = vec![
            added(0, "a", "one"),
            json!({"type":"response.function_call_arguments.delta","item_id":"a","delta":"{}"}),
        ];
        events.extend(terminal);
        let (_server, provider) = fixture(&events).await;
        assert!(collected(&provider).await.is_err());
        let chunks = streamed(&provider).await;
        assert!(chunks.iter().any(Result::is_err));
        assert!(chunks.iter().flatten().all(|chunk| chunk
            .delta
            .as_ref()
            .is_none_or(|delta| delta.tool_calls.is_none())));
    }
}

#[tokio::test]
async fn malformed_completions_fail_before_dispatching_any_calls() {
    let call = json!({"type":"function_call","call_id":"one","name":"lookup","arguments":"{}"});
    let done = json!({"type":"response.output_item.done","item":call});
    let broken = json!({"type":"function_call","call_id":"two","name":"lookup","arguments":"{"});
    for events in [
        vec![json!({"type":"response.completed","response":{}})],
        vec![done.clone(), done.clone(), completed()],
        vec![
            done.clone(),
            json!({"type":"response.output_item.done","item":broken}),
            completed(),
        ],
        vec![json!({"type":"response.completed","response":{"output":[call, call]}})],
        vec![json!({"type":"response.completed","response":{"output":[call, broken]}})],
        vec![
            added(0, "a", "one"),
            json!({"type":"response.function_call_arguments.delta","item_id":"a","delta":"{\"x\":"}),
            completed(),
        ],
    ] {
        let (_server, provider) = fixture(&events).await;
        assert!(collected(&provider).await.is_err(), "{events:?}");
        let chunks = streamed(&provider).await;
        assert!(matches!(chunks.as_slice(), [Err(_)]), "{events:?}");
    }
}

#[test]
fn plain_responses_validate_the_whole_batch_and_preserve_argument_bytes() {
    let raw = r#" {"z":18446744073709551617,"a":2} "#;
    let mut call = json!({"type":"function_call","call_id":"one","name":"lookup","arguments":raw});
    let parse = |items: Value| CodexProvider::parse_response(&json!({"output":items}));
    let valid = parse(json!([call])).unwrap();
    assert_eq!(valid.message.tool_calls.unwrap()[0].function.arguments, raw);
    assert!(parse(json!([call, call])).is_err());
    for invalid in [
        json!("truncated"),
        json!("{"),
        json!("[]"),
        json!("null"),
        json!(null),
    ] {
        call["arguments"] = invalid;
        assert!(parse(json!([call])).is_err());
    }
    call["arguments"] = json!("{}");
    for key in ["name", "call_id"] {
        let mut missing = call.clone();
        missing[key] = json!(" ");
        assert!(parse(json!([missing])).is_err());
    }
    let incomplete = CodexProvider::parse_response(&json!({
        "status":"incomplete", "output":[call, {"type":"message","content":[{"text":"partial"}]}]
    }))
    .unwrap();
    assert_eq!(incomplete.message.content.as_deref(), Some("partial"));
    assert!(incomplete.message.tool_calls.is_none());
    for status in ["in_progress", "failed", "cancelled"] {
        assert!(CodexProvider::parse_response(&json!({
            "status":status, "output":[call]
        }))
        .is_err());
    }
}

#[tokio::test]
async fn final_summary_must_agree_with_the_completed_call() {
    let call =
        json!({"type":"function_call","id":"a","call_id":"one","name":"lookup","arguments":"{}"});
    let done = json!({"type":"response.output_item.done","item":call});
    for (key, replacement) in [
        ("call_id", json!(42)),
        ("name", json!("different")),
        ("arguments", json!("{\"key\":1}")),
    ] {
        let mut item = call.clone();
        item[key] = replacement;
        let (_server, provider) = fixture(&[
            done.clone(),
            json!({"type":"response.completed","response":{"output":[item]}}),
        ])
        .await;
        assert!(collected(&provider).await.is_err(), "{key}");
        assert!(matches!(streamed(&provider).await.as_slice(), [Err(_)]));
    }
    let (_server, provider) = fixture(&[
        json!({"type":"response.output_item.done","item":{
            "type":"function_call","id":"a","call_id":"one","name":"lookup","arguments":"{\"key\":1}"}}),
        json!({"type":"response.completed","response":{"output":[{
            "type":"function_call","id":"a","call_id":null,"arguments":" "}]}}),
    ]).await;
    let calls = collected(&provider)
        .await
        .unwrap()
        .message
        .tool_calls
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "one");
    assert_eq!(calls[0].function.arguments, r#"{"key":1}"#);
}

#[tokio::test]
async fn incomplete_streams_keep_partial_text_even_with_duplicate_calls() {
    let call = json!({"type":"function_call","call_id":"one","name":"lookup","arguments":"{}"});
    let done = json!({"type":"response.output_item.done","item":call});
    let (_server, provider) = fixture(&[
        done.clone(),
        done,
        json!({"type":"response.incomplete","response":{"output":[call,call,
            {"type":"message","content":[{"text":"partial"}]}]}}),
    ])
    .await;
    let reply = collected(&provider).await.unwrap();
    assert_eq!(reply.message.content.as_deref(), Some("partial"));
    assert!(reply.message.tool_calls.is_none());
    assert_eq!(reply.finish_reason.as_deref(), Some("length"));
}

#[tokio::test]
async fn rotated_item_ids_and_repeated_declarations_settle_only_once() {
    let (_server, provider) = fixture(&[
        added(0, "a", "one"),
        added(0, "alias", "one"),
        json!({"type":"response.function_call_arguments.delta","item_id":"rotated","output_index":0,"delta":"{\"x\":"}),
        json!({"type":"response.function_call_arguments.delta","item_id":"rotated","delta":"1"}),
        json!({"type":"response.function_call_arguments.delta","item_id":"a","delta":"}"}),
        completed(),
    ]).await;
    let calls = collected(&provider)
        .await
        .unwrap()
        .message
        .tool_calls
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.arguments, "{\"x\":1}");
}

#[tokio::test]
async fn distinct_call_ids_are_not_overwritten_by_a_reused_item_id() {
    let (_server, provider) = fixture(&[
        added(0, "a", "one"),
        json!({"type":"response.output_item.done","output_index":0,"item":{
            "type":"function_call","id":"a","call_id":"two","name":"find","arguments":"{}"}}),
        json!({"type":"response.completed","response":{"output":[
            {"type":"function_call","call_id":"one","name":"lookup","arguments":"{\"id\":1}"}
        ]}}),
    ])
    .await;
    let calls = collected(&provider)
        .await
        .unwrap()
        .message
        .tool_calls
        .unwrap();
    assert_eq!(
        calls.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["one", "two"]
    );
    assert_eq!(calls[0].function.arguments, "{\"id\":1}");
}

#[tokio::test]
async fn sparse_completion_keeps_settled_arguments() {
    let (_server, provider) = fixture(&[
        added(1, "a", "one"),
        json!({"type":"response.function_call_arguments.done","item_id":"a","arguments":"{\"id\":17}"}),
        json!({"type":"response.output_item.done","output_index":1,
            "item":{"type":"function_call","id":"a","call_id":"one","name":"lookup"}}),
        json!({"type":"response.completed","response":{"output":[
            {"type":"function_call","id":"a","call_id":"one","name":"lookup"}
        ]}}),
    ])
    .await;
    let calls = collected(&provider)
        .await
        .unwrap()
        .message
        .tool_calls
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].function.arguments, r#"{"id":17}"#);
}

#[tokio::test]
async fn a_terminal_subset_keeps_a_messages_original_position() {
    let (_server, provider) = fixture(&[
        json!({"type":"response.output_text.delta","item_id":"m2","output_index":2,
            "content_index":0,"delta":"AB"}),
        json!({"type":"response.completed","response":{"output":[
            {"type":"message","id":"m2","content":[{"type":"output_text","text":"ABC"}]}
        ]}}),
    ])
    .await;
    let reply = collected(&provider).await.unwrap();
    assert_eq!(reply.message.content.as_deref(), Some("ABC"));
    let chunks = streamed(&provider)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let answer: String = chunks
        .iter()
        .filter_map(|c| c.delta.as_ref()?.content.as_deref())
        .collect();
    assert_eq!(answer, "ABC");
}

#[tokio::test]
async fn null_output_settles_pending_calls_on_either_terminal_event() {
    for terminal in ["response.completed", "response.done"] {
        let (_server, provider) = fixture(&[
            added(0, "a", "one"),
            json!({"type":"response.function_call_arguments.delta","item_id":"a","delta":"{\"id\":"}),
            json!({"type":"response.function_call_arguments.delta","item_id":"a","delta":"7}"}),
            json!({"type":terminal,"response":{"status":"completed","output":null}}),
        ])
        .await;
        let calls = collected(&provider)
            .await
            .unwrap()
            .message
            .tool_calls
            .unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].function.arguments, r#"{"id":7}"#);
        let chunks = streamed(&provider)
            .await
            .into_iter()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let deltas: Vec<_> = chunks
            .iter()
            .filter_map(|c| c.delta.as_ref()?.tool_calls.as_ref())
            .flatten()
            .collect();
        assert_eq!(deltas.len(), 1);
        assert_eq!(
            deltas[0].function.as_ref().unwrap().arguments.as_deref(),
            Some(r#"{"id":7}"#)
        );
    }
}

#[tokio::test]
async fn unnumbered_messages_have_independent_text_positions() {
    let (_server, provider) = fixture(&[
        json!({"type":"response.output_item.done","item":{"type":"message",
            "content":[{"type":"output_text","text":"First. "}]}}),
        json!({"type":"response.output_text.delta","delta":"Sec"}),
        json!({"type":"response.output_item.done","item":{"type":"message",
            "content":[{"type":"output_text","text":"Second."}]}}),
        completed(),
    ])
    .await;
    assert_eq!(
        collected(&provider)
            .await
            .unwrap()
            .message
            .content
            .as_deref(),
        Some("First. Second.")
    );
}

#[tokio::test]
async fn unnumbered_text_follows_out_of_order_items_without_reusing_a_position() {
    let (_server, provider) = fixture(&[
        json!({"type":"response.output_item.done","output_index":1,"item":{"type":"message",
            "content":[{"type":"output_text","text":"B"}]}}),
        json!({"type":"response.output_item.done","output_index":0,"item":{"type":"message",
            "content":[{"type":"output_text","text":"A"}]}}),
        json!({"type":"response.output_text.delta","delta":"C"}),
        json!({"type":"response.output_item.done","item":{"type":"message",
            "content":[{"type":"output_text","text":"CD"}]}}),
        completed(),
    ])
    .await;
    assert_eq!(
        collected(&provider)
            .await
            .unwrap()
            .message
            .content
            .as_deref(),
        Some("BACD")
    );
    let chunks = streamed(&provider)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let text: String = chunks
        .iter()
        .filter_map(|c| c.delta.as_ref()?.content.as_deref())
        .collect();
    assert_eq!(text, "BACD");
}

#[tokio::test]
async fn an_error_after_text_does_not_look_like_success() {
    let (_server, provider) = fixture(&[
        json!({"type":"response.output_text.delta","delta":"Partial"}),
        json!({"type":"response.error","error":{"message":"closed"}}),
        completed(),
    ])
    .await;
    assert!(collected(&provider).await.is_err());
    assert!(streamed(&provider).await.iter().any(Result::is_err));
}

#[test]
fn sse_fields_accept_the_optional_space_and_a_data_only_body() {
    for input in [
        "event:response.done\ndata:{\"response\":{}}",
        "data:{\"type\":\"response.done\",\"response\":{}}",
    ] {
        let (kind, event) = CodexProvider::parse_sse_event_block(input).unwrap();
        assert_eq!(kind, "response.done");
        assert!(event["response"].is_object());
    }
}

#[tokio::test]
async fn incomplete_response_retains_text_without_authorising_a_tool() {
    let (_server, provider) = fixture(&[
        added(0, "a", "one"),
        json!({"type":"response.output_text.delta","delta":"Partial"}),
        json!({"type":"response.incomplete","response":{"status":"incomplete"}}),
    ])
    .await;
    let reply = collected(&provider).await.unwrap();
    assert_eq!(reply.message.content.as_deref(), Some("Partial"));
    assert!(reply.message.tool_calls.is_none());
    assert_eq!(reply.finish_reason.as_deref(), Some("length"));
}

#[tokio::test]
async fn a_terminal_only_refusal_follows_text_without_repeating_deltas() {
    let (_server, provider) = fixture(&[
        json!({"type":"response.output_text.delta","output_index":0,"content_index":0,"delta":"A"}),
        json!({"type":"response.output_item.done","output_index":0,"item":{
            "type":"message","content":[{"type":"output_text","text":"AB"}]}}),
        json!({"type":"response.completed","response":{"output":[
            {"type":"message","content":[{"type":"output_text","text":"AB"},{"type":"refusal","refusal":"C"}]}
        ]}}),
    ]).await;
    assert_eq!(
        collected(&provider)
            .await
            .unwrap()
            .message
            .content
            .as_deref(),
        Some("ABC")
    );
    let chunks = streamed(&provider)
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let answer: String = chunks
        .iter()
        .filter_map(|c| c.delta.as_ref()?.content.as_deref())
        .collect();
    assert_eq!(answer, "ABC");
}

#[tokio::test]
async fn completed_output_alone_delivers_a_call_exactly_once() {
    let (_server, provider) = fixture(&[
        json!({"type":"response.completed","response":{"status":"completed","output":[
            {"type":"function_call","call_id":"only","name":"lookup","arguments":"{}"}
        ]}}),
    ])
    .await;
    let chunks = streamed(&provider).await;
    let calls: Vec<_> = chunks
        .iter()
        .flatten()
        .filter_map(|chunk| chunk.delta.as_ref()?.tool_calls.as_ref())
        .flatten()
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id.as_deref(), Some("only"));
}

#[tokio::test]
async fn refusal_deltas_survive_an_empty_completion_and_keep_usage() {
    let (_server, provider) = fixture(&[
        json!({"type":"response.refusal.delta","delta":"Unavailable"}),
        completed(),
    ])
    .await;
    let response = collected(&provider).await.unwrap();
    assert_eq!(response.message.content.as_deref(), Some("Unavailable"));
    assert_eq!(response.usage.unwrap().total_tokens, 12);
    let chunks = streamed(&provider).await;
    assert_eq!(
        chunks[0]
            .as_ref()
            .unwrap()
            .delta
            .as_ref()
            .unwrap()
            .content
            .as_deref(),
        Some("Unavailable")
    );
}
