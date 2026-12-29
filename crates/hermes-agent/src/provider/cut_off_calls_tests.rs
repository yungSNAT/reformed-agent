// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A streamed reply whose body ends inside a tool call, with no HTTP error, for each provider.

use super::*;
use crate::agent_loop::is_transient_stream_error;
use crate::api_bridge::CodexProvider;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Streams a reply with this whole body: its finish reason, or the error that it ends with.
async fn stream(
    provider: impl FnOnce(String) -> Box<dyn LlmProvider>,
    body: String,
) -> Result<Option<String>, AgentError> {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;
    let provider = provider(server.uri());
    let mut reply = provider.chat_completion_stream(&[], &[], None, None, None, None);
    let mut finish_reason = None;
    while let Some(chunk) = reply.next().await {
        finish_reason = chunk?.finish_reason.or(finish_reason);
    }
    Ok(finish_reason)
}

fn event(kind: &str, data: Value) -> String {
    format!("event: {kind}\ndata: {data}\n\n")
}

/// Checks that only a call cut off without any end marker is an error, which counts as a drop.
async fn check(
    provider: impl Fn(String) -> Box<dyn LlmProvider>,
    call: impl Fn(&str) -> String,
    text: String,
    ends: &[(String, Option<&str>)],
) {
    for cut in ["", "{\"a\": \"tru", "{\"a\": 1"] {
        let error = stream(&provider, call(cut)).await.expect_err(cut);
        assert!(is_transient_stream_error(&error), "{error}");
        for (end, reason) in ends {
            let ended = stream(&provider, call(cut) + end).await.expect(end);
            assert_eq!(ended.as_deref(), *reason, "{end}");
        }
    }
    for whole in [call("{\"a\": 1}"), text] {
        assert_eq!(stream(&provider, whole).await.unwrap(), None);
    }
}

#[tokio::test]
async fn an_openai_compatible_call_that_is_cut_off_is_an_error() {
    let chunk = |delta: Value| {
        let chunk = serde_json::json!({"choices": [{"delta": delta}]});
        format!("data: {chunk}\n\n")
    };
    let finish = |reason: &str| {
        let chunk = serde_json::json!({"choices": [{"delta": {}, "finish_reason": reason}]});
        format!("data: {chunk}\n\n")
    };
    check(
        |url| Box::new(GenericProvider::new(url, "fixture-key", "m")),
        |arguments| {
            // The arguments arrive in 2 pieces.
            let (first, rest) = arguments.split_at(arguments.len() / 2);
            let call = |function: Value| {
                chunk(serde_json::json!({"tool_calls": [{"index": 0, "function": function}]}))
            };
            call(serde_json::json!({"name": "count", "arguments": first}))
                + &call(serde_json::json!({"arguments": rest}))
        },
        chunk(serde_json::json!({"content": "Half"})),
        &[
            ("data: [DONE]\n\n".into(), None),
            // The last event of a body may lack its blank line.
            ("data: [DONE]\n".into(), None),
            (finish("tool_calls"), Some("tool_calls")),
        ],
    )
    .await;

    // Some servers send an empty finish reason with every chunk.
    let body = chunk(serde_json::json!({"tool_calls": [{"index": 0,
        "function": {"name": "count", "arguments": "{"}}]}))
        + &finish("");
    let provider =
        |url| -> Box<dyn LlmProvider> { Box::new(GenericProvider::new(url, "fixture-key", "m")) };
    assert!(stream(provider, body).await.is_err());
}

#[tokio::test]
async fn an_anthropic_call_that_is_cut_off_is_an_error() {
    let delta = |delta: Value| {
        let data = serde_json::json!({"index": 0, "delta": delta});
        event("content_block_delta", data)
    };
    let stop = serde_json::json!({"delta": {"stop_reason": "tool_use"}});
    check(
        |url| Box::new(AnthropicProvider::new("fixture-key").with_base_url(url)),
        |arguments| {
            let block = serde_json::json!({"type": "tool_use", "id": "t1", "name": "count"});
            event(
                "content_block_start",
                serde_json::json!({"index": 0, "content_block": block}),
            ) + &delta(serde_json::json!({"type": "input_json_delta", "partial_json": arguments}))
        },
        delta(serde_json::json!({"type": "text_delta", "text": "Half"})),
        &[
            (event("message_stop", serde_json::json!({})), None),
            (event("message_delta", stop), Some("tool_calls")),
        ],
    )
    .await;
}

#[tokio::test]
async fn a_responses_api_call_that_is_cut_off_is_an_error() {
    let incomplete = serde_json::json!({"response": {"status": "incomplete",
        "incomplete_details": {"reason": "content_filter"}}});
    check(
        |url| Box::new(CodexProvider::new("fixture-key").with_base_url(url)),
        |arguments| {
            let data = serde_json::json!({"call_id": "c1", "name": "count", "delta": arguments});
            event("response.function_call_arguments.delta", data)
        },
        event(
            "response.output_text.delta",
            serde_json::json!({"delta": "Half"}),
        ),
        &[
            (
                event("response.completed", serde_json::json!({})),
                Some("stop"),
            ),
            (
                event("response.incomplete", serde_json::json!({})),
                Some("length"),
            ),
            (
                event("response.incomplete", incomplete),
                Some("content_filter"),
            ),
        ],
    )
    .await;
}
