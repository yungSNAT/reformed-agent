// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! The profile's cloud rule in chats: with `safety.cloud_escalation: never`, no prompt goes to a
//! provider that is not known to be local. `mock` stands in for the cloud. The rule refuses it as
//! an unknown name, and with the rule off its calls reach the scripted model and nothing else.
//! `openrouter` cannot stand in: it ignores `base_url` and would call the real service.

mod model_support;

use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use model_support::*;
use serde_json::{json, Value};

const CLOUD_MODEL: &str = "model: 'mock:m'
llm_providers:
  mock:
    base_url: BASE_URL
    api_key: made-up
";

/// Runs a chat turn, a one-shot call and the set-up check, and answers the reason word, the
/// models that were called and the one-shot reply.
async fn asked(client: &mut Client, seen: &Seen) -> (String, Vec<String>, String) {
    let session = client.create().await;
    client.turn(&session).await;
    let params = json!({"instructions": "a", "input": "b"});
    let oneshot = client.call(3, "llm.oneshot", params).await;
    let state = client.call(4, "setup.status", json!({})).await;
    let reason = state["result"]["reason"].as_str().unwrap().to_owned();
    // A one-shot call sends the name with its provider in front, and any call may be tried again.
    let mut models: Vec<String> = seen
        .lock()
        .unwrap()
        .drain(..)
        .map(|(model, _)| model.rsplit(':').next().unwrap_or_default().to_owned())
        .collect();
    models.dedup();
    (reason, models, oneshot.to_string())
}

/// Start-up takes no model from a file that it cannot read. The person has to correct the file.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_was_broken_at_start_is_named_before_the_missing_model() {
    for (config, expected) in [
        ("safety: [unclosed\n", "policy_unreadable"),
        ("display: {}\n", "no_model"),
    ] {
        let (_home, mut client, _) = start_home(config, "").await;
        let state = client.call(4, "setup.status", json!({})).await;
        assert_eq!(state["result"]["reason"], expected, "{config}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_profile_without_the_cloud_sends_nothing_to_a_cloud_provider() {
    let (home, mut client, seen) = start_home(CLOUD_MODEL, "").await;
    let (reason, models, reply) = asked(&mut client, &seen).await;
    assert_eq!(reason, "ready");
    assert_eq!(models, ["m"], "{reply}");

    // The rule counts at once, without a restart, and so does a file that cannot be read.
    let path = home.path().join("config.yaml");
    let config = std::fs::read_to_string(&path).unwrap();
    for (rule, expected) in [
        ("safety:\n  cloud_escalation: never\n", "cloud_blocked"),
        ("safety:\n  cloud_escalation: ask\n", "cloud_blocked"),
        ("safety:\n  cloud_escalation: 7\n", "policy_unreadable"),
        ("safety: [unclosed\n", "policy_unreadable"),
    ] {
        std::fs::write(&path, format!("{config}{rule}")).unwrap();
        let (reason, models, reply) = asked(&mut client, &seen).await;
        assert!(models.is_empty(), "{rule}: {models:?}");
        assert!(reply.contains("so nothing was sent"), "{rule}: {reply}");
        assert_eq!(reason, expected, "{rule}");
    }

    std::fs::write(
        &path,
        format!("{config}safety:\n  cloud_escalation: allow\n"),
    )
    .unwrap();
    assert_eq!(asked(&mut client, &seen).await.1, ["m"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_local_model_answers_and_no_other_route_is_taken() {
    // A short prompt goes to the cheap model when there is one.
    let yaml = "model: 'ollama:local'
llm_providers:
  ollama:
    base_url: BASE_URL
  mock:
    base_url: BASE_URL
    api_key: made-up
smart_model_routing:
  enabled: true
  cheap_model:
    provider: mock
    model: cheap
";
    let (home, mut client, seen) = start_home(yaml, "").await;
    let (_, models, reply) = asked(&mut client, &seen).await;
    assert_eq!(models, ["cheap", "local"], "{reply}");

    let rule = format!("{yaml}safety:\n  cloud_escalation: never\n");
    std::fs::write(home.path().join("config.yaml"), rule).unwrap();
    let (reason, models, reply) = asked(&mut client, &seen).await;
    assert_eq!(reason, "ready");
    assert_eq!(models, ["local"], "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_corrected_file_counts_without_a_restart() {
    for rule in ["never", "7"] {
        let config = format!("{CLOUD_MODEL}safety:\n  cloud_escalation: {rule}\n");
        let (home, mut client, seen) = start_home(&config, "").await;
        let (_, models, reply) = asked(&mut client, &seen).await;
        assert!(models.is_empty(), "{rule}: {models:?} {reply}");

        let path = home.path().join("config.yaml");
        let corrected = std::fs::read_to_string(&path).unwrap();
        let corrected = corrected.replace(&format!("escalation: {rule}"), "escalation: allow");
        std::fs::write(&path, corrected).unwrap();
        let (reason, models, reply) = asked(&mut client, &seen).await;
        assert_eq!(reason, "ready", "{rule}");
        assert_eq!(models, ["m"], "{rule}: {reply}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rule_added_to_any_settings_file_counts_at_once() {
    let (home, mut client, seen) = start_home(CLOUD_MODEL, "").await;
    for (name, text) in [
        ("cli-config.yaml", "safety: {cloud_escalation: never}\n"),
        (
            "gateway.json",
            r#"{"safety": {"cloud_escalation": "never"}}"#,
        ),
    ] {
        let path = home.path().join(name);
        std::fs::write(&path, text).unwrap();
        let (reason, models, reply) = asked(&mut client, &seen).await;
        assert!(models.is_empty(), "{name}: {models:?} {reply}");
        assert_eq!(reason, "cloud_blocked", "{name}");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(asked(&mut client, &seen).await.1, ["m"], "{name}");
    }
}

/// `ollama:big` as the main model, with the route `cheap` for short prompts.
fn routed(cheap: &str) -> String {
    format!(
        "model: 'ollama:big'
llm_providers:
  ollama:
    base_url: BASE_URL
  mock:
    base_url: BASE_URL
    api_key: made-up
smart_model_routing:
  enabled: true
  cheap_model: {cheap}
"
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rule_added_later_keeps_local_routes_and_refuses_cloud_ones() {
    for (cheap, chat_model) in [
        ("{provider: ollama, model: small}", "small"),
        ("{provider: mock, model: small}", "big"),
    ] {
        let (home, mut client, seen) = start_home(&routed(cheap), "").await;
        assert_eq!(asked(&mut client, &seen).await.1, ["small", "big"]);
        let path = home.path().join("config.yaml");
        let config = std::fs::read_to_string(&path).unwrap();
        let rule = "safety: {cloud_escalation: never}\n";
        std::fs::write(&path, format!("{config}{rule}")).unwrap();
        let session = client.create().await;
        client.turn(&session).await;
        let models: Vec<String> = seen.lock().unwrap().drain(..).map(|(m, _)| m).collect();
        assert_eq!(models, [chat_model], "{cheap}");
    }
}

/// Answers `big` with a read of a file that does not exist, 6 times, and all else with text.
async fn failing_tools(State(seen): State<Seen>, Json(body): Json<Value>) -> impl IntoResponse {
    let model = body["model"].as_str().unwrap_or_default().to_owned();
    let calls = {
        let mut seen = seen.lock().unwrap();
        seen.push((model.clone(), String::new()));
        seen.len()
    };
    let (delta, end) = if model == "big" && calls <= 6 {
        let function = json!({"name": "read_file", "arguments": format!("{{\"path\": \"no-such-file-{calls}\"}}")});
        let call = json!({"index": 0, "id": format!("c{calls}"), "type": "function", "function": function});
        (json!({"tool_calls": [call]}), "tool_calls")
    } else {
        (json!({"content": "ok"}), "stop")
    };
    let chunk = |delta: Value, end: Value| {
        json!({"id": "c", "object": "chat.completion.chunk", "model": "m",
            "choices": [{"index": 0, "delta": delta, "finish_reason": end}]})
    };
    let (first, last) = (chunk(delta, Value::Null), chunk(json!({}), json!(end)));
    let sse = format!("data: {first}\n\ndata: {last}\n\ndata: [DONE]\n\n");
    ([("content-type", "text/event-stream")], sse)
}

/// The agent loop turns to the first fallback when a turn's tools keep failing.
#[tokio::test(flavor = "multi_thread")]
async fn a_rule_added_later_keeps_a_local_fallback_and_refuses_a_cloud_one() {
    let seen = Seen::default();
    let app = Router::new()
        .route("/v1/chat/completions", post(failing_tools))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    for (fallback, name, taken) in [
        ("ollama:small", "small", true),
        ("mock:cloudy", "cloudy", false),
    ] {
        let config = format!(
            "model: 'ollama:big'
fallback_models: ['{fallback}']
llm_providers:
  ollama: {{base_url: '{url}'}}
  mock: {{base_url: '{url}', api_key: made-up}}
"
        );
        let (home, mut client, _) = start_home(&config, "").await;
        for (rule, expected) in [("", true), ("safety: {cloud_escalation: never}\n", taken)] {
            std::fs::write(home.path().join("config.yaml"), format!("{config}{rule}")).unwrap();
            let session = client.create().await;
            client.turn(&session).await;
            let models: Vec<String> = seen.lock().unwrap().drain(..).map(|(m, _)| m).collect();
            let fell_back = models.iter().any(|model| model == name);
            assert_eq!(fell_back, expected, "{fallback} {rule:?}: {models:?}");
        }
    }
}
