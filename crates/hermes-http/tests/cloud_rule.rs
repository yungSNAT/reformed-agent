//! The profile's cloud rule, `safety.cloud_escalation`, in the HTTP server. The provider `mock`
//! stands in for the cloud: the rule refuses it as an unknown name, and with the rule off its calls
//! reach a scripted server on this computer and nothing else. The tests take turns, as they set the
//! environment of this process.

use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::Request;
use axum::routing::post;
use axum::{Json, Router};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const NEVER: &str = "safety: {cloud_escalation: never}\n";
const CHEAP: &str = "smart_model_routing:
  enabled: true
  cheap_model: {provider: mock, model: cheap}
";

type Seen = Arc<Mutex<Vec<String>>>;

async fn complete(State(seen): State<Seen>, Json(body): Json<Value>) -> Json<Value> {
    let model = body["model"].as_str().unwrap_or_default().to_owned();
    seen.lock().unwrap().push(model);
    Json(json!({
        "model": "fixture",
        "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
    }))
}

/// A scripted model's port, and the models it was asked for.
async fn model_server() -> (u16, Seen) {
    let seen = Seen::default();
    let app = Router::new()
        .route("/chat/completions", post(complete))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (port, seen)
}

/// Clears every variable that could name a real key or address.
fn isolate(home: &Path) {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_uppercase();
        if upper.starts_with("HERMES_")
            || ["_KEY", "_TOKEN", "_URL"]
                .iter()
                .any(|end| upper.ends_with(end))
        {
            std::env::remove_var(&name);
        }
    }
    let managed = home.join("managed");
    std::fs::create_dir_all(&managed).unwrap();
    for (name, path) in [("HERMES_HOME", home), ("HERMES_MANAGED_DIR", &managed)] {
        std::env::set_var(name, path);
    }
    std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:0");
}

async fn server(home: &Path) -> Router {
    let config = hermes_config::load_config(home.to_str()).unwrap();
    hermes_http::router(hermes_http::HttpServerState::build(config).await.unwrap())
}

async fn send(server: &Router, uri: &str, body: &Value) -> String {
    let request = Request::post(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = server.clone().oneshot(request).await.unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8_lossy(&body).into_owned()
}

/// The models a scripted server was asked for since the last look, repeats left out.
fn asked(seen: &Seen) -> String {
    let mut models = std::mem::take(&mut *seen.lock().unwrap());
    models.dedup();
    models.join(" ")
}

fn settings(model: &str, [cloud, local]: [u16; 2], extra: &str) -> String {
    format!(
        "model: '{model}'
streaming: {{enabled: false}}
agent: {{background_review_enabled: false}}
llm_providers:
  mock: {{base_url: 'http://127.0.0.1:{cloud}', api_key: made-up}}
  ollama: {{base_url: 'http://127.0.0.1:{local}'}}
{extra}"
    )
}

static ENVIRONMENT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A session that chose no model asks the configured one, in place of a model with no name.
#[tokio::test(flavor = "multi_thread")]
async fn a_one_shot_of_a_session_asks_the_configured_local_model() {
    let _turn = ENVIRONMENT.lock().await;
    let home = tempfile::tempdir().unwrap();
    isolate(home.path());
    let ((cloud_port, cloud), (local_port, local)) = (model_server().await, model_server().await);
    let text = settings("ollama:local", [cloud_port, local_port], NEVER);
    std::fs::write(home.path().join("config.yaml"), text).unwrap();
    let body =
        json!({"id": 1, "method": "llm.oneshot", "params": {"input": "hi", "session_id": "s"}});
    let reply = send(&server(home.path()).await, "/v1/rpc", &body).await;
    assert_eq!([asked(&cloud), asked(&local)], ["", "local"], "{reply}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_sends_nothing_to_a_cloud_provider() {
    let _turn = ENVIRONMENT.lock().await;
    let home = tempfile::tempdir().unwrap();
    isolate(home.path());
    let (cloud_port, cloud) = model_server().await;
    let (local_port, local) = model_server().await;
    // A one-shot call reads this address from the environment. `127.1` is this computer, written
    // so that the rule does not take it for a local address.
    std::env::set_var("OPENAI_BASE_URL", format!("http://127.1:{cloud_port}"));
    std::env::set_var("HERMES_OPENAI_API_KEY", "made-up");
    std::env::set_var("OPENAI_AUXILIARY_MODEL", "helper");

    let chat = "/v1/sessions/fixture/messages";
    let mut failures = Vec::new();
    let hi = json!({"text": "hi"});
    let other = json!({"text": "hi", "provider": "mock", "model": "other"});
    let oneshot = json!({"id": 1, "method": "llm.oneshot", "params": {"input": "hi"}});
    let backup = "fallback_model: 'mock:backup'\n";
    for (name, model, extra, uri, body, without, with) in [
        ("main", "mock:main", "", chat, &hi, ["main", ""], ["", ""]),
        (
            "request",
            "ollama:local",
            "",
            chat,
            &other,
            ["other", ""],
            ["", ""],
        ),
        (
            "fallback",
            "absent:main",
            backup,
            chat,
            &hi,
            ["backup", ""],
            ["", ""],
        ),
        (
            "cheap",
            "ollama:local",
            CHEAP,
            chat,
            &hi,
            ["cheap", ""],
            ["", "local"],
        ),
        (
            "one-shot",
            "mock:main",
            "",
            "/v1/rpc",
            &oneshot,
            ["helper", ""],
            ["", ""],
        ),
    ] {
        for (rule, expected) in [("", without), (NEVER, with)] {
            let extra = format!("{extra}{rule}");
            let settings = settings(model, [cloud_port, local_port], &extra);
            std::fs::write(home.path().join("config.yaml"), settings).unwrap();
            let text = send(&server(home.path()).await, uri, body).await;
            let asked = [asked(&cloud), asked(&local)];
            let told = expected != ["", ""] || text.contains("cloud_escalation");
            if asked != expected || !told {
                failures.push(format!(
                    "{name}, {rule:?}: {asked:?}, want {expected:?}: {text}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
