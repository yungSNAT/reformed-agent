use std::sync::Arc;

use futures::StreamExt;
use hermes_agent::provider::{GenericProvider, HttpTransportPolicy, OpenRouterProvider};
use hermes_core::{LlmProvider, Message};
use serde_json::json;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{ZdrAdapter, ZdrEnforcingProvider, COMMAND_CODE_ZDR_HEADER};

#[tokio::test]
async fn zdr_wire_level_openrouter_body_stream_and_command_code_header() {
    let server = MockServer::start().await;
    let ok_reply = json!({
        "id": "chatcmpl-zdr",
        "choices": [{ "index": 0, "message": { "role": "assistant", "content": "ok" }, "finish_reason": "stop" }],
        "usage": { "prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2 }
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(json!({
            "provider": {
                "data_collection": "deny",
                "zdr": true,
                "allow_fallbacks": false
            }
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_reply.clone()))
        .expect(1)
        .mount(&server)
        .await;

    let or_inner = OpenRouterProvider::new("synthetic-key")
        .with_base_url(server.uri())
        .with_transport_policy(HttpTransportPolicy::NoRedirectNoProxy)
        .expect("strict transport");
    let or_zdr = ZdrEnforcingProvider::new(Arc::new(or_inner), ZdrAdapter::OpenRouter);
    let resp = or_zdr
        .chat_completion(&[Message::user("hello")], &[], None, None, None, None)
        .await
        .expect("wire openrouter zdr succeeds");
    assert_eq!(resp.message.content.as_deref(), Some("ok"));
    let reqs = server.received_requests().await.expect("requests");
    assert!(!reqs[0].headers.contains_key("x-openrouter-cache"));

    let sse_server = MockServer::start().await;
    let sse_body = "data: {\"id\":\"s1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(json!({
            "stream": true,
            "provider": {
                "data_collection": "deny",
                "zdr": true,
                "allow_fallbacks": false
            }
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .expect(1)
        .mount(&sse_server)
        .await;
    let or_stream_inner = OpenRouterProvider::new("synthetic-key")
        .with_base_url(sse_server.uri())
        .with_transport_policy(HttpTransportPolicy::NoRedirectNoProxy)
        .expect("strict transport");
    let or_stream_zdr =
        ZdrEnforcingProvider::new(Arc::new(or_stream_inner), ZdrAdapter::OpenRouter);
    let chunks: Vec<_> = or_stream_zdr
        .chat_completion_stream(&[Message::user("hello")], &[], None, None, None, None)
        .collect()
        .await;
    assert!(chunks.iter().any(Result::is_ok));

    let cc_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header(COMMAND_CODE_ZDR_HEADER, "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_reply))
        .expect(1)
        .mount(&cc_server)
        .await;

    let cc_inner = GenericProvider::new(cc_server.uri(), "synthetic-key", "default")
        .with_header(COMMAND_CODE_ZDR_HEADER, "1");
    let cc_zdr = ZdrEnforcingProvider::new(Arc::new(cc_inner), ZdrAdapter::CommandCode);
    let cc_resp = cc_zdr
        .chat_completion(&[Message::user("hello")], &[], None, None, None, None)
        .await
        .expect("wire command-code zdr succeeds");
    assert_eq!(cc_resp.message.content.as_deref(), Some("ok"));
}
