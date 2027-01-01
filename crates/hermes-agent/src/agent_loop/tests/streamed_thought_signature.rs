// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Gemini refuses a tool turn without the signature it sent with the call, so a
//! streamed call must keep it for the next request.

use super::*;
use hermes_core::JsonSchema;
use wiremock::matchers::{body_string_contains, method};
use wiremock::{Mock, MockServer, ResponseTemplate};

const MODEL: &str = "gemini-3-pro-preview";
const TOOL: &str = "fixture_lookup";

fn stream_of(events: &[Value]) -> ResponseTemplate {
    let body: String = events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect();
    ResponseTemplate::new(200).set_body_raw(format!("{body}data: [DONE]\n\n"), "text/event-stream")
}

#[tokio::test]
async fn a_streamed_gemini_call_goes_back_with_its_thought_signature() {
    let signature = serde_json::json!({"google": {"thought_signature": "SIG123"}});
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(body_string_contains("\"tool_call_id\""))
        .respond_with(stream_of(&[serde_json::json!({
            "choices": [{"index": 0, "delta": {"content": "Found it."}, "finish_reason": "stop"}]
        })]))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(stream_of(&[
            serde_json::json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0, "id": "fc1", "type": "function", "extra_content": signature,
                "function": {"name": TOOL, "arguments": "{"}
            }]}}]}),
            // The rest of the call has no signature of its own.
            serde_json::json!({"choices": [{"index": 0, "delta": {"tool_calls": [{
                "index": 0, "function": {"arguments": "}"}
            }]}, "finish_reason": "tool_calls"}]}),
        ]))
        .with_priority(2)
        .mount(&server)
        .await;

    let home = tempfile::tempdir().unwrap();
    let schema = ToolSchema::new(TOOL, "Look something up", JsonSchema::new("object"));
    let mut tools = ToolRegistry::new();
    tools.register(TOOL, schema.clone(), Arc::new(|_| Ok("found".into())));
    let agent = AgentLoop::new(
        AgentConfig {
            model: MODEL.into(),
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            isolated: true,
            skip_memory: true,
            skip_context_files: true,
            code_index_enabled: false,
            ..AgentConfig::default()
        },
        Arc::new(tools),
        Arc::new(GenericProvider::new(server.uri(), "fixture-key", MODEL)),
    );
    let result = agent
        .run_stream(
            vec![Message::user("Look it up.")],
            Some(vec![schema]),
            Some(Box::new(|_| {})),
        )
        .await
        .unwrap();

    assert_eq!(
        result.messages.last().unwrap().content.as_deref(),
        Some("Found it.")
    );
    let requests = server.received_requests().await.unwrap();
    let body: Value = requests.last().unwrap().body_json().unwrap();
    let calls: Vec<&Value> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message.get("tool_calls")?.as_array())
        .flatten()
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["id"], "fc1");
    assert_eq!(calls[0]["function"]["arguments"], "{}");
    assert_eq!(calls[0]["extra_content"], signature);
}
