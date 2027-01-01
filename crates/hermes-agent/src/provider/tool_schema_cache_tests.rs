// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::tool_schema_cache::{
    cached_anthropic_tools, cached_openai_tools, cached_openai_tools_for_model,
    serialize_body_with_optional_tools, ToolFormatMode,
};
use super::*;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn sample_tool(name: &str, desc: &str, prop_desc: &str) -> ToolSchema {
    let mut params = hermes_core::JsonSchema::new("object");
    params.required = Some(vec!["query".to_string()]);
    params.additional_properties = Some(false);
    params.properties = Some(
        [(
            "query".to_string(),
            serde_json::json!({
                "type": ["string", "null"],
                "description": prop_desc,
                "enum": ["a", "b", ""],
                "nullable": true,
                "default": null,
                "minLength": -1,
                "maxLength": u64::MAX,
                "scale": 1.5,
            }),
        )]
        .into_iter()
        .collect(),
    );
    ToolSchema::new(name, desc, params)
}

fn parse_content_length(head: &str) -> usize {
    head.lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0)
}

async fn spawn_capture_server(
    response_body: &'static str,
    content_type: &'static str,
) -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let captured = Arc::new(Mutex::new(Vec::new()));
    let captured_bg = Arc::clone(&captured);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut raw = Vec::new();
            let mut buf = [0u8; 8192];
            loop {
                let n = socket.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let len = parse_content_length(&String::from_utf8_lossy(&raw[..pos]));
                    if raw.len() >= pos + 4 + len {
                        if let Ok(val) =
                            serde_json::from_slice::<Value>(&raw[pos + 4..pos + 4 + len])
                        {
                            captured_bg.lock().unwrap().push(val);
                        }
                        break;
                    }
                }
            }
            let reply = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{response_body}",
                response_body.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    (format!("http://{addr}"), captured)
}

#[test]
fn openai_cache_reuses_arc_and_invalidates_on_schema_mutations() {
    let base = vec![sample_tool("search_cache_a", "Search docs", "query text")];
    let first = cached_openai_tools(&base, false, false);
    let second = cached_openai_tools(&base, false, false);
    assert!(Arc::ptr_eq(&first, &second));

    // Same-length description mutation must invalidate immediately.
    let mut desc_mut = base.clone();
    desc_mut[0].description = "Search code".to_string();
    let after_desc = cached_openai_tools(&desc_mut, false, false);
    assert!(!Arc::ptr_eq(&first, &after_desc));
    assert_eq!(
        after_desc.value[0]["function"]["description"],
        "Search code"
    );

    // Nested property change must invalidate immediately.
    let mut prop_mut = base.clone();
    prop_mut[0]
        .parameters
        .properties
        .as_mut()
        .unwrap()
        .insert("query".to_string(), serde_json::json!({"type": "integer"}));
    let after_prop = cached_openai_tools(&prop_mut, false, false);
    assert!(!Arc::ptr_eq(&first, &after_prop));
    assert_eq!(
        after_prop.value[0]["function"]["parameters"]["properties"]["query"]["type"],
        "integer"
    );

    let mut defs_mut = base.clone();
    defs_mut[0].parameters.defs = Some(
        [("Item".to_string(), serde_json::json!({"type": "string"}))]
            .into_iter()
            .collect(),
    );
    assert!(!Arc::ptr_eq(
        &first,
        &cached_openai_tools(&defs_mut, false, false)
    ));
}

#[test]
fn openai_cache_invalidates_on_reorder_and_model_or_endpoint_switch() {
    let base = vec![sample_tool("switch_cache_a", "Search docs", "query text")];
    let first = cached_openai_tools(&base, false, false);
    let bare = vec![ToolSchema::new(
        "bare_tool",
        "Bare schema",
        hermes_core::JsonSchema {
            schema_type: None,
            properties: None,
            required: None,
            additional_properties: None,
            defs: None,
        },
    )];
    assert!(cached_openai_tools(&bare, false, false).value.is_array());

    // Tool addition and reordering must invalidate.
    let mut two = base.clone();
    two.push(sample_tool("switch_cache_b", "Second", "extra"));
    let added = cached_openai_tools(&two, false, false);
    assert_eq!(added.value.as_array().unwrap().len(), 2);
    two.reverse();
    let reordered = cached_openai_tools(&two, false, false);
    assert!(!Arc::ptr_eq(&added, &reordered));
    assert_eq!(reordered.value[0]["function"]["name"], "switch_cache_b");

    // Model/base_url switches must select distinct sanitized entries.
    let moonshot = cached_openai_tools_for_model(
        &base,
        "moonshotai/kimi-k2.6",
        "https://openrouter.ai/api/v1",
    );
    assert!(!Arc::ptr_eq(&first, &moonshot));
    assert!(
        moonshot.value[0]["function"]["parameters"]["properties"]["query"]
            .get("nullable")
            .is_none()
    );

    let gemini = cached_openai_tools_for_model(
        &base,
        "gemini-2.5-pro",
        provider_profiles::GEMINI_NATIVE_BASE_URL,
    );
    assert!(!Arc::ptr_eq(&first, &gemini));
    assert!(gemini.value[0]["function"]["parameters"]
        .get("additionalProperties")
        .is_none());
}

#[test]
fn anthropic_cache_and_lru_promotion_and_eviction_work_accurately() {
    let tools_a = vec![sample_tool("anth_lru_a", "Tool A", "a")];
    let tools_b = vec![sample_tool("anth_lru_b", "Tool B", "b")];
    let a1 = cached_anthropic_tools(&tools_a);
    let b1 = cached_anthropic_tools(&tools_b);
    // Hitting non-front entry promotes it cleanly and returns same Arc.
    let a2 = cached_anthropic_tools(&tools_a);
    assert!(Arc::ptr_eq(&a1, &a2));
    assert!(!Arc::ptr_eq(&a1, &b1));
    assert_eq!(a1.value[0]["name"], "anth_lru_a");

    // Fill past 16-entry LRU capacity so oldest entries evict without panic.
    let oldest = vec![sample_tool("lru_evict_0", "Evict 0", "p")];
    let oldest_arc = cached_openai_tools(&oldest, false, false);
    for idx in 1..=18 {
        let catalog = vec![sample_tool(&format!("lru_evict_{idx}"), "Evict", "p")];
        let _ = cached_openai_tools(&catalog, false, false);
    }
    let rebuilt = cached_openai_tools(&oldest, false, false);
    assert!(!Arc::ptr_eq(&oldest_arc, &rebuilt));
    assert_eq!(*oldest_arc.value, *rebuilt.value);
    assert_ne!(
        ToolFormatMode::Anthropic,
        ToolFormatMode::OpenAi {
            moonshot: false,
            native_gemini: false,
        }
    );
}

#[test]
fn serialize_body_with_optional_tools_handles_empty_and_populated_objects() {
    let empty = serde_json::json!({});
    let spliced_empty = serialize_body_with_optional_tools(&empty, Some(br#"[{"name":"t"}]"#));
    let parsed_empty: Value = serde_json::from_slice(&spliced_empty).expect("valid json");
    assert_eq!(parsed_empty, serde_json::json!({"tools": [{"name": "t"}]}));

    let body = serde_json::json!({"model": "gpt-5", "messages": []});
    let spliced = serialize_body_with_optional_tools(&body, Some(br#"[{"name":"t"}]"#));
    let parsed: Value = serde_json::from_slice(&spliced).expect("valid json");
    assert_eq!(
        parsed,
        serde_json::json!({"model": "gpt-5", "messages": [], "tools": [{"name": "t"}]})
    );

    let plain = serialize_body_with_optional_tools(&body, None);
    assert_eq!(serde_json::from_slice::<Value>(&plain).unwrap(), body);

    // Non-object body leaves bytes unchanged when tools_json is supplied.
    let non_obj = serialize_body_with_optional_tools(&Value::Null, Some(br#"[]"#));
    assert_eq!(non_obj, b"null");
}

#[tokio::test]
async fn generic_chat_completion_splices_cached_tools_and_preserves_luna_and_overrides() {
    let ok_reply = r#"{"id":"1","model":"gpt-6-luna","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;
    let (base_url, captured) = spawn_capture_server(ok_reply, "application/json").await;
    let provider = GenericProvider::new(format!("{base_url}/v1"), "fixture-key", "gpt-6-luna");
    let tools = vec![sample_tool("wire_tool", "Wire tool", "desc")];
    let msgs = vec![Message::user("hi")];

    let _ = provider
        .chat_completion(&msgs, &tools, None, None, None, None)
        .await
        .expect("turn 1");
    let _ = provider
        .chat_completion(&msgs, &tools, None, None, None, None)
        .await
        .expect("turn 2");
    let custom_extra =
        serde_json::json!({"tools": [{"type": "function", "function": {"name": "override"}}]});
    let _ = provider
        .chat_completion(&msgs, &tools, None, None, None, Some(&custom_extra))
        .await
        .expect("turn 3");

    let bodies = captured.lock().unwrap();
    assert_eq!(bodies.len(), 3);
    assert_eq!(bodies[0]["tools"], bodies[1]["tools"]);
    assert_eq!(bodies[0]["tools"][0]["function"]["name"], "wire_tool");
    assert_eq!(bodies[0]["reasoning_effort"], "none");
    assert_eq!(bodies[2]["tools"][0]["function"]["name"], "override");
}

#[tokio::test]
async fn anthropic_completion_and_stream_splice_cached_tools_and_preserve_overrides() {
    let msg_reply = r#"{"id":"m1","type":"message","role":"assistant","model":"claude-sonnet-4-6","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":2}}"#;
    let (base_url, captured) = spawn_capture_server(msg_reply, "application/json").await;
    let provider = AnthropicProvider::new("fixture-key")
        .with_base_url(&base_url)
        .with_model("claude-sonnet-4-6");
    let tools = vec![sample_tool("anth_wire_tool", "Wire tool", "desc")];
    let msgs = vec![Message::system("Be concise."), Message::user("hi")];

    let _ = provider
        .chat_completion(&msgs, &tools, Some(128), Some(0.2), None, None)
        .await
        .expect("anthropic sync");
    let custom_extra = serde_json::json!({"tools": [{"name": "caller_tool"}]});
    let _ = provider
        .chat_completion(&msgs, &tools, Some(128), None, None, Some(&custom_extra))
        .await
        .expect("anthropic override");
    let minimax_body = AnthropicProvider::new("fixture-key")
        .for_minimax()
        .build_messages_request_body(&msgs, Some(64), None, "MiniMax-M3", None, false);
    assert!(minimax_body.get("thinking").is_some());

    let sse_reply = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5,\"output_tokens\":0}}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let (sse_url, sse_captured) = spawn_capture_server(sse_reply, "text/event-stream").await;
    let sse_provider = AnthropicProvider::new("fixture-key")
        .with_base_url(&sse_url)
        .with_model("claude-sonnet-4-6");
    let mut stream =
        sse_provider.chat_completion_stream(&msgs, &tools, Some(128), Some(0.1), None, None);
    let mut text = String::new();
    while let Some(chunk) = stream.next().await {
        if let Some(delta) = chunk.unwrap().delta.and_then(|d| d.content) {
            text.push_str(&delta);
        }
    }
    assert_eq!(text, "hi");

    let bodies = captured.lock().unwrap();
    assert_eq!(bodies[0]["tools"][0]["name"], "anth_wire_tool");
    assert_eq!(bodies[1]["tools"][0]["name"], "caller_tool");
    let sse_bodies = sse_captured.lock().unwrap();
    assert_eq!(sse_bodies[0]["tools"][0]["name"], "anth_wire_tool");
    assert_eq!(sse_bodies[0]["stream"], true);
}
