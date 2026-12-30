// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use axum::response::Redirect;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) async fn listen(routes: axum::Router) -> (u16, tokio::task::JoinHandle<()>) {
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let server = tokio::spawn(async move { axum::serve(socket, routes).await.unwrap() });
    (port, server)
}

fn row(id: &str, status: &str) -> Value {
    json!({"id":id,"source":"preset","context_length":FLOOR,"status":{"value":status}})
}

#[tokio::test]
async fn a_redirect_cannot_move_a_request_or_router_operation() {
    let hits = Arc::new(AtomicUsize::new(0));
    let count = hits.clone();
    let routes = axum::Router::new()
        .route("/models", get(|| async { Redirect::temporary("/other") }))
        .route(
            "/models/load",
            post(|| async { Redirect::temporary("/other") }),
        )
        .route(
            "/v1/chat/completions",
            post(|| async { Redirect::temporary("/other") }),
        )
        .fallback(move || async move {
            count.fetch_add(1, Ordering::Relaxed);
            StatusCode::OK
        });
    let (port, server) = listen(routes).await;
    let router = Router::new(port).unwrap();
    assert!(router.catalogue().await.is_err());
    assert!(router
        .load(&parse(&fixture()).models[0].steps[1])
        .await
        .is_err());
    assert!(router
        .chat(&mut json!({"model":LOW}))
        .await
        .unwrap()
        .status()
        .is_redirection());
    assert_eq!(hits.load(Ordering::Relaxed), 0);
    server.abort();
}

#[tokio::test]
async fn rejects_oversized_malformed_and_duplicate_control_data() {
    let entry = row(LOW, "unloaded");
    for (text, expected) in [
        ("{".to_owned(), "invalid router reply"),
        ("x".repeat(2 * 1024 * 1024 + 1), "oversized router reply"),
        (
            json!({"data":[entry,entry]}).to_string(),
            "ambiguous router catalogue",
        ),
    ] {
        let (port, server) =
            listen(axum::Router::new().route("/models", get(move || async move { text }))).await;
        let router = Router::new(port).unwrap();
        assert_eq!(router.catalogue().await.err(), Some(expected));
        server.abort();
    }
}

#[tokio::test]
async fn accepts_a_complete_catalogue_at_the_exact_size_limit() {
    let mut data = json!({"data":[row(LOW, "unloaded")]}).to_string();
    data.push_str(&" ".repeat(2 * 1024 * 1024 - data.len()));
    let (port, server) =
        listen(axum::Router::new().route("/models", get(move || async move { data }))).await;
    let router = Router::new(port).unwrap();
    let entries = router.catalogue().await.unwrap();
    let config = parse(&fixture());
    assert!(entries.available(&config.models[0].steps[1]));
    assert!(!entries.available(&config.models[0].steps[0]));
    server.abort();
}

#[tokio::test]
async fn rejects_an_already_failed_child_without_waiting_for_startup() {
    let mut failed = row(LOW, "loading");
    failed["status"]["failed"] = json!(true);
    let routes = axum::Router::new().route(
        "/models",
        get(move || async move { Json(json!({"data":[failed]})) }),
    );
    let (port, server) = listen(routes).await;
    let router = Router::new(port).unwrap();
    let config = parse(&fixture());
    let result = tokio::time::timeout(
        Duration::from_secs(3),
        router.ready(&config.models[0].steps[1]),
    )
    .await;
    assert_eq!(
        result.unwrap(),
        Err("router did not provide the measured context")
    );
    server.abort();
}

#[test]
fn catalogue_requires_a_local_preset_and_a_consistent_status() {
    let config = parse(&fixture());
    let step = &config.models[0].steps[1];
    let catalogue = |entry| {
        serde_json::from_value::<crate::router::Catalogue>(json!({"data":[entry]})).unwrap()
    };
    let mut entry = row(LOW, "unloaded");
    entry["context_length"] = json!(4096);
    assert!(!catalogue(entry.clone()).available(step));
    entry["context_length"] = json!(FLOOR);
    entry["status"]["failed"] = json!(true);
    assert!(!catalogue(entry.clone()).available(step));
    entry["status"]["value"] = json!("loaded");
    assert!(!catalogue(entry.clone()).entry(LOW).unwrap().ready(FLOOR));
    entry["status"]["failed"] = json!(false);
    entry["source"] = json!("spawned");
    assert!(!catalogue(entry).entry(LOW).unwrap().ready(FLOOR));
    for state in ["incomplete", "downloaded", "unloaded"] {
        assert!(!catalogue(row(LOW, state)).occupied_by_other(None));
    }
    for state in ["loading", "sleeping", "loaded", "unknown", "downloading"] {
        assert!(catalogue(row(LOW, state)).occupied_by_other(Some(HIGH)));
        assert!(!catalogue(row(LOW, state)).occupied_by_other(Some(LOW)));
    }
}

#[tokio::test]
async fn verifies_the_child_after_startup_and_accepts_an_already_released_preset() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let routes = axum::Router::new().route(
        "/models",
        get(move || {
            let state = match seen.fetch_add(1, Ordering::Relaxed) {
                0 => "loading",
                1 => "loaded",
                _ => "unloaded",
            };
            async move { Json(json!({"data":[row(LOW,state)]})) }
        }),
    );
    let (port, server) = listen(routes).await;
    let router = Router::new(port).unwrap();
    let config = parse(&fixture());
    let steps = &config.models[0].steps;
    router.ready(&steps[1]).await.unwrap();
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    router.unload(LOW).await.unwrap();
    assert_eq!(
        router.ready(&steps[0]).await.unwrap_err(),
        "router preset disappeared"
    );
    assert_eq!(
        router.unload(HIGH).await.unwrap_err(),
        "cannot verify preset ownership"
    );
    server.abort();
}

#[tokio::test]
async fn a_broken_connection_surfaces_without_retrying_the_completion() {
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = socket.local_addr().unwrap().port();
    let router = Router::new(port).unwrap();
    let disconnect = tokio::spawn(async move {
        let (stream, _) = socket.accept().await.unwrap();
        drop(stream);
        socket
    });
    let one = tokio::time::timeout(
        Duration::from_secs(5),
        router.chat(&mut json!({"model":LOW})),
    )
    .await;
    assert_eq!(one.unwrap().unwrap_err(), "local completion interrupted");
    let socket = disconnect.await.unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(50), socket.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_memory_monitor_exits_if_the_server_drops_its_shutdown_sender() {
    let Harness {
        controller, server, ..
    } = harness().await;
    let (sender, stopped) = oneshot::channel();
    drop(sender);
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        watch_memory(App::new(controller), stopped),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Other);
    server.abort();
}

#[tokio::test]
async fn the_running_monitor_yields_when_telemetry_disappears() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    controller.request(request()).await.unwrap();
    device.state().memory = None;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let app = App::new(controller);
    let monitor = app.controller.clone();
    let stop = async move {
        loop {
            if monitor.lock().await.status()["error"] == "available memory is unknown" {
                break Ok(());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(10), serve(listener, app, stop))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(device.state().log, ["load atlas-128", "unload atlas-128"]);
    server.abort();
}

#[tokio::test]
async fn a_healthy_monitor_keeps_the_preset_loaded_until_graceful_shutdown() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    controller.request(request()).await.unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let app = App::new(controller);
    let observed = device.clone();
    let samples = observed.state().samples;
    let stop = async move {
        while observed.state().samples == samples {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(observed.state().active.as_deref(), Some(HIGH));
        Ok(())
    };
    tokio::time::timeout(Duration::from_secs(5), serve(listener, app, stop))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(device.state().log, ["load atlas-128", "unload atlas-128"]);
    server.abort();
}

#[tokio::test]
async fn a_failed_signal_listener_reports_the_error_and_releases_its_model() {
    let Harness {
        mut controller,
        device,
        server,
    } = harness().await;
    controller.request(request()).await.unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let failure = async { Err(io::Error::other("signal failed")) };
    let result = tokio::time::timeout(
        Duration::from_secs(5),
        serve(listener, App::new(controller), failure),
    )
    .await
    .unwrap();
    assert_eq!(result.unwrap_err().to_string(), "signal failed");
    assert_eq!(device.state().log, ["load atlas-128", "unload atlas-128"]);
    server.abort();
}
