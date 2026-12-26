// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The size of the first model request an unconfigured command line sends.

#[path = "support/cli_output.rs"]
mod cli_output;
#[path = "support/isolated_hermes.rs"]
mod isolated;

use cli_output::{output_within, utf8_output};
use isolated::isolated_hermes;
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// 4,500 tokens at the 4.7 bytes a token o200k_base averages on this request.
const MAX_REQUEST_BYTES: usize = 21_150;

#[tokio::test]
async fn default_request_stays_within_budget() {
    let provider = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "fixture", "object": "chat.completion", "created": 0, "model": "deepseek-chat",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "ready"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        })))
        .mount(&provider)
        .await;
    let sandbox = tempfile::tempdir().expect("sandbox");
    let home = sandbox.path().join("hermes");
    std::fs::create_dir(&home).expect("home");
    let config = format!(
        "model: openai:deepseek-chat\nllm_providers:\n  openai:\n    base_url: {}/v1\n    \
         api_key: fixture-key\n    api_mode: chat_completions\n    discover_models: false\n    \
         models:\n      deepseek-chat: {{}}\n",
        provider.uri()
    );
    std::fs::write(home.join("config.yaml"), config).expect("config");

    let mut command = isolated_hermes(sandbox.path());
    command.args(["-z", "Reply with ready"]);
    let (ok, stdout, stderr) = utf8_output(output_within(&mut command, 120, "one-shot").await);
    assert!(ok, "{stdout}\n{stderr}");

    let requests = provider.received_requests().await.expect("recorded");
    let first = requests.first().expect("a model request");
    let body: Value = first.body_json().expect("JSON body");
    let tools: Vec<&str> = body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["function"]["name"].as_str())
        .collect();
    assert!(tools.len() <= 16, "{} tools: {tools:?}", tools.len());
    for kept in ["read_file", "terminal", "web_search", "delegate_task"] {
        assert!(tools.contains(&kept), "{kept} missing: {tools:?}");
    }
    let bytes = first.body.len();
    assert!(bytes < MAX_REQUEST_BYTES, "{bytes} bytes");
}
