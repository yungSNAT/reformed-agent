// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use axum::body::{to_bytes, Body};
use axum::http::{Method, Request};
use axum::response::Response;

fn call(method: Method, path: &str, body: Value) -> Request<Body> {
    raw_call(method, path, serde_json::to_vec(&body).unwrap())
}

fn raw_call(method: Method, path: &str, body: Vec<u8>) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "127.0.0.1:8091")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap()
}

fn chat() -> Value {
    json!({
        "model": MAIN,
        "messages": [{"role":"user","content":"Hello"}],
        "tools": [{"type":"function","function":{"name":"weather"}}],
        "max_tokens": 256
    })
}

async fn read(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

const CHAT: &str = "/v1/chat/completions";

async fn status(app: &axum::Router) -> Value {
    let request = call(Method::GET, "/turbofit/status", Value::Null);
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    read(response).await
}

#[test]
fn registered_provider_obeys_the_local_only_policy() {
    use hermes_agent::local_backends::local_backend_spec;
    use hermes_provider_runtime::{validate_cloud_escalation, CloudEscalationPolicy};

    let spec = local_backend_spec("turbofit").unwrap();
    assert_eq!(spec.default_base_url, "http://127.0.0.1:8091/v1");
    assert!(spec.api_key_env_vars.is_empty());
    let check = |url| {
        validate_cloud_escalation(
            CloudEscalationPolicy::Never,
            spec.provider,
            spec.provider,
            url,
        )
    };
    check(Some(spec.default_base_url)).unwrap();
    assert!(check(Some("https://example.invalid/v1")).is_err());
    assert!(check(None).is_err());
}

#[tokio::test]
async fn the_monitor_skips_a_busy_controller_without_queuing_another_probe() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    let app = App::new(controller);
    let _selecting = app.controller.lock().await;
    tokio::time::timeout(Duration::from_secs(2), app.monitor())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(device.state().samples, 0);
    let response = app
        .clone()
        .routes()
        .oneshot(call(Method::GET, "/turbofit/status", Value::Null))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    server.abort();
}

#[tokio::test]
async fn a_stopped_controller_task_releases_the_request_and_hides_the_failure() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FailOnce(AtomicBool, Fake);

    #[async_trait]
    impl Probe for FailOnce {
        async fn sample(&self) -> Option<Memory> {
            assert!(
                self.0.swap(true, Ordering::Relaxed),
                "private probe details"
            );
            self.1.sample().await
        }
    }

    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    let probe = Arc::new(FailOnce(AtomicBool::new(false), device.clone()));
    let app = App::new(Controller::new(controller.config, controller.router, probe)).routes();
    let failure = app
        .clone()
        .oneshot(call(Method::POST, CHAT, chat()))
        .await
        .unwrap();
    assert_eq!(failure.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        read(failure).await["error"]["message"],
        "local controller stopped"
    );
    assert!(device.state().requests.is_empty());
    let reply = app.oneshot(call(Method::POST, CHAT, chat())).await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(device.state().requests.len(), 1);
    server.abort();
}

#[tokio::test]
async fn sends_one_local_request_preserving_tools_and_output_budget() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    let app = App::new(controller).routes();
    let list = app
        .clone()
        .oneshot(call(Method::GET, "/v1/models", Value::Null))
        .await
        .unwrap();
    let ids = read(list).await;
    assert_eq!(ids["data"][0]["id"], MAIN);
    assert_eq!(ids["data"][1]["id"], AUX);
    // Padding isolates the HTTP limit from the model's context budget.
    let padded = |size| {
        let mut body = serde_json::to_vec(&chat()).unwrap();
        body.resize(size, b' ');
        raw_call(Method::POST, CHAT, body)
    };
    let limit = 2 * 1024 * 1024;
    let over = app.clone().oneshot(padded(limit + 1)).await.unwrap();
    assert_eq!(over.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let mut req = padded(limit);
    req.headers_mut()
        .insert(header::AUTHORIZATION, "local-no-key".parse().unwrap());
    let response = app.oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        read(response).await["choices"][0]["message"]["content"],
        "ready"
    );
    let mut expected = chat();
    expected["model"] = json!(HIGH);
    assert_eq!(device.state().requests, [expected]);
    server.abort();
}

#[tokio::test]
async fn shutdown_waits_for_the_last_admitted_request() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    let app = App::new(controller);
    let pending = app
        .clone()
        .routes()
        .oneshot(call(Method::POST, CHAT, chat()))
        .await
        .unwrap();
    assert_eq!(pending.status(), StatusCode::OK);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let stopping = serve(listener, app, async { Ok(()) });
    tokio::pin!(stopping);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut stopping)
            .await
            .is_err()
    );
    assert_eq!(device.state().log, ["load atlas-128"]);
    drop(pending);
    tokio::time::timeout(Duration::from_secs(5), stopping)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(device.state().log, ["load atlas-128", "unload atlas-128"]);
    server.abort();
}

#[tokio::test]
async fn holds_residency_until_the_stream_is_consumed_or_dropped() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    device.state().streaming = true;
    let monitor = App::new(controller);
    let app = monitor.clone().routes();
    let mut body = chat();
    body["stream"] = json!(true);
    for consume in [true, false] {
        let request = || call(Method::POST, CHAT, body.clone());
        let first = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(first.headers()[header::CONTENT_TYPE], "text/event-stream");
        let second = app.clone().oneshot(request()).await.unwrap();
        assert_eq!(second.status(), StatusCode::SERVICE_UNAVAILABLE);
        device.capacity(800, 200);
        monitor.monitor().await.unwrap();
        let live = status(&app).await;
        assert_eq!(live["in_flight"], true);
        assert_eq!(live["active"]["preset"], HIGH);
        assert_eq!(live["main"][0]["active"], true);
        assert_eq!(live["auxiliary"][0]["active"], false);
        let shift = call(Method::POST, "/turbofit/shift", json!({"pinned":"mercury"}));
        assert_eq!(
            app.clone().oneshot(shift).await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        device.capacity(20_000, 10_000);
        if consume {
            let bytes = to_bytes(first.into_body(), 1024).await.unwrap();
            assert!(bytes.ends_with(b"data: [DONE]\n\n"));
        } else {
            drop(first);
        }
        monitor.monitor().await.unwrap();
        let idle = status(&app).await;
        assert_eq!(idle["in_flight"], false);
        assert_eq!(idle["active"]["preset"], HIGH);
    }
    assert_eq!(device.state().requests.len(), 2);
    assert_eq!(device.state().log.len(), 1);
    server.abort();
}

#[tokio::test]
async fn no_replay_or_router_diagnostics_after_handing_off_a_prompt() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    device.state().disconnect = true;
    let app = App::new(controller).routes();
    let response = app.oneshot(call(Method::POST, CHAT, chat())).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(
        read(response).await["error"]["message"],
        "local completion failed"
    );
    assert_eq!(device.state().requests.len(), 1);
    server.abort();
}

#[tokio::test]
async fn malformed_cross_origin_and_oversized_requests_never_reach_the_router() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    let app = App::new(controller).routes();
    for (key, value) in [
        (header::HOST, "elsewhere.invalid"),
        (header::ORIGIN, "null"),
    ] {
        let mut request = call(Method::POST, CHAT, chat());
        request.headers_mut().insert(key, value.parse().unwrap());
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    for (field, input) in [
        ("model", json!("unknown")),
        ("max_tokens", json!(-1)),
        ("max_tokens", json!(0)),
        ("messages", json!([])),
        ("n_predict", json!(12)),
        ("stream", json!(1)),
        ("model_path", json!("other")),
        ("n", json!(2)),
        ("max_completion_tokens", json!(100)),
        ("max_tokens", json!(u32::MAX)),
    ] {
        let mut body = chat();
        body[field] = input;
        let response = app
            .clone()
            .oneshot(call(Method::POST, CHAT, body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{field}");
    }
    for bytes in [170_000, 2_100_000] {
        let mut body = chat();
        body["messages"][0]["content"] = json!("x".repeat(bytes));
        let response = app
            .clone()
            .oneshot(call(Method::POST, CHAT, body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }
    assert!(device.state().log.is_empty());
    server.abort();
}

#[tokio::test]
async fn accepts_tool_results_and_text_parts_but_rejects_media_before_loading() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    let app = App::new(controller).routes();
    for messages in [
        json!([{"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.invalid"}}]}]),
        json!([{"role":"user","content":null}]),
        json!([{"role":"user","content":false}]),
        json!([{"role":"assistant","content":null,"tool_calls":[]}]),
        json!([{"content":"missing role"}]),
        json!([{"role":"user","content":[]}]),
        json!([{"role":"user","content":[{"type":"text"}]}]),
    ] {
        let body = json!({"model": MAIN, "messages":messages});
        let response = app
            .clone()
            .oneshot(call(Method::POST, CHAT, body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(device.state().samples, 0);
    let body = json!({"model":AUX,"messages":[
        {"role":"user","content":[{"type":"text","text":"hello"}]},
        {"role":"assistant","content":null,"tool_calls":[{"id":"abc","type":"function"}]},
        {"role":"tool","tool_call_id":"abc","content":"done"}
    ]});
    let response = app.oneshot(call(Method::POST, CHAT, body)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let state = device.state();
    assert_eq!(state.requests[0]["max_tokens"], 4096);
    assert_eq!(state.requests[0]["model"], "aux-64");
    assert_eq!(state.requests[0]["messages"][2]["content"], "done");
    server.abort();
}

#[tokio::test]
async fn charges_the_entire_wire_request_and_message_framing_at_the_context_boundary() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    let app = App::new(controller).routes();
    let mut body = chat();
    body["model"] = json!("mercury");
    body["messages"] =
        json!([{"role":"system","content":"Important"},{"role":"user","content":"café"}]);
    body["max_tokens"] = json!(10_000);
    let encoded = serde_json::to_vec(&body).unwrap().len();
    let budget = 65_536 - 512 - 128 - encoded;
    for (allowance, status) in [
        (budget + 1, StatusCode::PAYLOAD_TOO_LARGE),
        (budget, StatusCode::OK),
    ] {
        body["max_tokens"] = json!(allowance);
        let response = app
            .clone()
            .oneshot(call(Method::POST, CHAT, body.clone()))
            .await
            .unwrap();
        assert_eq!(response.status(), status);
    }
    let state = device.state();
    assert_eq!(state.requests.len(), 1);
    assert_eq!(state.requests[0]["max_tokens"], budget);
    server.abort();
}

#[tokio::test]
async fn explicit_output_limit_and_localhost_alias_survive_dispatch() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    let app = App::new(controller).routes();
    let mut body = chat();
    body.as_object_mut().unwrap().remove("max_tokens");
    body["max_completion_tokens"] = json!(65536);
    let mut request = call(Method::POST, CHAT, body);
    request
        .headers_mut()
        .insert(header::HOST, "localhost:8091".parse().unwrap());
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let state = device.state();
    assert_eq!(state.requests[0]["max_completion_tokens"], 65536);
    assert!(state.requests[0].get("max_tokens").is_none());
    assert_eq!(state.requests[0]["model"], HIGH);
    server.abort();
}

#[tokio::test]
async fn rescan_is_passive_and_manual_selection_cannot_bypass_memory_limits() {
    let Harness {
        controller,
        device,
        server,
    } = harness().await;
    let app = App::new(controller).routes();
    for path in ["/turbofit/rescan", "/turbofit/status"] {
        let method = if path.ends_with("status") {
            Method::GET
        } else {
            Method::POST
        };
        let response = app
            .clone()
            .oneshot(call(method, path, Value::Null))
            .await
            .unwrap();
        assert_eq!(read(response).await["available_mib"]["ram_mib"], 20000);
    }
    let shift = |name| call(Method::POST, "/turbofit/shift", json!({"pinned":name}));
    let response = app.clone().oneshot(shift("helper")).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = app.clone().oneshot(shift("atlas")).await.unwrap();
    assert_eq!(read(response).await["selection"]["pinned"], "atlas");
    device.capacity(3000, 100);
    let response = app.oneshot(call(Method::POST, CHAT, chat())).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(device.state().log.is_empty());
    server.abort();
}

#[tokio::test]
async fn reformed_agent_uses_the_same_local_provider_for_both_completion_modes() {
    use futures::StreamExt;
    use hermes_core::Message;
    use hermes_provider_runtime::{build_provider, CloudEscalationPolicy};

    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = socket.local_addr().unwrap().port();
    Arc::get_mut(&mut controller.config).unwrap().listen_port = port;
    let routes = App::new(controller).routes();
    let gateway = tokio::spawn(async move { axum::serve(socket, routes).await.unwrap() });

    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.yaml");
    let mut settings = example("yaml").replace("127.0.0.1:8091", &format!("127.0.0.1:{port}"));
    settings.push_str("\n  custom:\n    model: unchanged\n");
    std::fs::write(&path, settings).unwrap();
    let config = hermes_config::loader::load_from_yaml(&path).unwrap();
    assert_eq!(
        config.llm_providers["custom"].model.as_deref(),
        Some("unchanged")
    );
    assert!(matches!(
        CloudEscalationPolicy::from_config(&config),
        Ok(CloudEscalationPolicy::Never)
    ));
    let provider = build_provider(&config, "turbofit:auto");
    let messages = [Message::user("Hello")];
    let reply = provider
        .chat_completion(&messages, &[], None, None, None, None)
        .await
        .unwrap();
    assert_eq!(reply.message.content.as_deref(), Some("ready"));
    device.state().streaming = true;
    let mut stream = provider.chat_completion_stream(&messages, &[], Some(250), None, None, None);
    let mut text = String::new();
    while let Some(chunk) = stream.next().await {
        if let Some(content) = chunk.unwrap().delta.and_then(|delta| delta.content) {
            text.push_str(&content);
        }
    }
    assert_eq!(text, "ready");
    assert_eq!(device.state().requests.len(), 2);
    assert_eq!(device.state().log, ["load atlas-128"]);
    gateway.abort();
    server.abort();
}
