// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use axum::body::Body;
use axum::http::Request;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Local,
    CloudEnabled,
    NoCloudStatus,
    RemoteTag,
    RemoteShow,
    DynamicContext,
    DifferentContext,
    Unconfirmed,
    ChangedDigest,
    DelayedRelease,
    ReplacedDuringRelease,
}

#[derive(Clone)]
struct Engine {
    case: Case,
    device: Fake,
}

async fn status(State(engine): State<Engine>) -> Json<Value> {
    if engine.case == Case::NoCloudStatus {
        return Json(json!({}));
    }
    Json(json!({"cloud":{"disabled":engine.case != Case::CloudEnabled}}))
}

async fn tags(State(engine): State<Engine>) -> Json<Value> {
    let mut local = json!({"name":"mercury-64:latest","digest":"digest-a"});
    if engine.case == Case::RemoteTag {
        local["remote_model"] = json!("remote");
    }
    Json(json!({"models":[local,
        {"name":"atlas-128:latest","digest":"other","remote_host":"example.invalid"},
        {"name":"atlas-64:latest","digest":""},
        {"name":"not-a-preset:other","digest":"ignored"}
    ]}))
}

async fn processes(State(engine): State<Engine>) -> Json<Value> {
    let mut state = engine.device.state();
    if state.log.last().is_some_and(|action| action == "unload") {
        state.catalogues += 1;
    }
    let Some(active) = state.active.clone() else {
        return Json(json!({"models":[]}));
    };
    if engine.case == Case::DelayedRelease && state.catalogues == 1 {
        state.active = None;
    }
    let context = if engine.case == Case::DifferentContext {
        4096
    } else {
        FLOOR
    };
    let digest = if engine.case == Case::ChangedDigest {
        "digest-b"
    } else {
        "digest-a"
    };
    Json(
        json!({"models":[{"name":format!("{active}:latest"),"context_length":context,"digest":digest}]}),
    )
}

async fn show(State(engine): State<Engine>, Json(request): Json<Value>) -> Json<Value> {
    assert_eq!(request, json!({"model":"mercury-64:local"}));
    Json(match engine.case {
        Case::RemoteShow => json!({"remote_host":"example.invalid","serving_context_length":FLOOR}),
        Case::DynamicContext => json!({"model_info":{"local.context_length":FLOOR}}),
        _ => json!({"serving_context_length":FLOOR}),
    })
}

async fn generate(State(engine): State<Engine>, Json(request): Json<Value>) -> Json<Value> {
    assert_eq!(request["model"], "mercury-64:local");
    assert_eq!(request["stream"], false);
    assert!(request.get("prompt").is_none());
    assert!(request.get("messages").is_none());
    let mut state = engine.device.state();
    let action = match request["keep_alive"].as_i64().unwrap() {
        -1 => "load",
        0 => "unload",
        other => panic!("unexpected keep_alive {other}"),
    };
    state.log.push(action.into());
    if engine.case == Case::Unconfirmed {
        return Json(json!({"done":true,"done_reason":"stop"}));
    }
    state.active = match (action, engine.case) {
        ("load", _) | ("unload", Case::DelayedRelease) => Some(CPU.into()),
        (_, Case::ReplacedDuringRelease) => Some("peer".into()),
        _ => None,
    };
    Json(json!({"done":true,"done_reason":action}))
}

async fn complete(State(engine): State<Engine>, Json(body): Json<Value>) -> Json<Value> {
    assert_eq!(body["model"], "mercury-64:local");
    engine.device.state().requests.push(body);
    Json(json!({"choices":[{"message":{"role":"assistant","content":"ready"}}]}))
}

async fn runtime(case: Case) -> Harness {
    let device = Fake::new();
    let routes = axum::Router::new()
        .route("/api/status", get(status))
        .route("/api/tags", get(tags))
        .route("/api/ps", get(processes))
        .route("/api/show", post(show))
        .route("/api/generate", post(generate))
        .route("/v1/chat/completions", post(complete))
        .with_state(Engine {
            case,
            device: device.clone(),
        });
    let (port, server) = super::transport::listen(routes).await;
    let mut config = fixture();
    config["engine"] = json!("ollama");
    config["router_port"] = json!(port);
    let config = Arc::new(parse(&config));
    let router = Router::configured(&config).unwrap();
    let controller = Controller::new(config, router, Arc::new(device.clone()));
    Harness {
        controller,
        device,
        server,
    }
}

async fn completion(app: &App) -> StatusCode {
    let request = Request::post("/v1/chat/completions")
        .header(header::HOST, "127.0.0.1:8091")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            json!({"model":MAIN,"messages":[{"role":"user","content":"Hello"}]}).to_string(),
        ))
        .unwrap();
    app.clone()
        .routes()
        .oneshot(request)
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn one_local_only_request_and_release_with_confirmed_context() {
    let Harness {
        controller,
        device,
        server,
    } = runtime(Case::Local).await;
    let app = App::new(controller);
    assert_eq!(completion(&app).await, StatusCode::OK);
    assert_eq!(device.state().requests.len(), 1);
    assert_eq!(device.state().log, ["load"]);
    app.controller.lock().await.release().await.unwrap();
    assert_eq!(device.state().log, ["load", "unload"]);
    assert!(device.state().active.is_none());
    server.abort();
}

#[tokio::test]
async fn never_dispatches_on_possible_cloud_routes_or_unverified_context() {
    for case in [
        Case::CloudEnabled,
        Case::NoCloudStatus,
        Case::RemoteTag,
        Case::RemoteShow,
        Case::DynamicContext,
        Case::DifferentContext,
        Case::Unconfirmed,
    ] {
        let Harness {
            controller,
            device,
            server,
        } = runtime(case).await;
        let app = App::new(controller);
        assert_eq!(completion(&app).await, StatusCode::SERVICE_UNAVAILABLE);
        if case == Case::Unconfirmed {
            assert_eq!(
                app.controller.lock().await.status()["error"],
                "Ollama did not confirm the model change"
            );
        }
        let state = device.state();
        assert!(state.requests.is_empty());
        assert!(state.active.is_none());
        match case {
            Case::DifferentContext => assert_eq!(state.log, ["load", "unload"]),
            Case::Unconfirmed => assert_eq!(state.log, ["load"]),
            _ => assert!(state.log.is_empty()),
        }
        server.abort();
    }
}

#[tokio::test]
async fn waits_for_an_unload_but_does_not_interfere_with_a_replacement() {
    for case in [Case::DelayedRelease, Case::ReplacedDuringRelease] {
        let Harness {
            mut controller,
            device,
            server,
        } = runtime(case).await;
        assert_eq!(controller.request(request()).await.unwrap(), CPU);
        let released = controller.release().await;
        let state = device.state();
        assert_eq!(state.log, ["load", "unload"]);
        if case == Case::DelayedRelease {
            released.unwrap();
            assert_eq!(state.catalogues, 2);
            assert!(state.active.is_none());
        } else {
            assert_eq!(released.unwrap_err(), "Ollama changed whilst unloading");
            assert_eq!(state.catalogues, 1);
            assert_eq!(state.active.as_deref(), Some("peer"));
        }
        server.abort();
    }
}

#[tokio::test]
async fn leaves_another_running_revision_untouched() {
    let Harness {
        controller,
        device,
        server,
    } = runtime(Case::ChangedDigest).await;
    device.state().active = Some(CPU.into());
    assert_eq!(
        controller.router.catalogue().await.err(),
        Some("Ollama is running an unknown model revision")
    );
    assert_eq!(
        completion(&App::new(controller)).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(device.state().log.is_empty());
    assert!(device.state().requests.is_empty());
    server.abort();
}
