// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The settings read from the environment when a server starts without sign-in.
//! One test only, because it changes the environment of the whole process.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hermes_http::{router, HttpServerState};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

const OPEN: &str = "HERMES_HTTP_ALLOW_UNAUTHENTICATED";
const ROOT: &str = "HERMES_HTTP_WORKSPACE_ROOT";

/// Start a server from the current environment and ask it to list `folder`.
async fn list_folder(folder: &std::path::Path, host: &str) -> (StatusCode, Value) {
    let config = hermes_config::GatewayConfig {
        home_dir: Some(folder.join("home").to_string_lossy().into_owned()),
        ..hermes_config::GatewayConfig::default()
    };
    let app = router(HttpServerState::build(config).await.unwrap());
    let payload = json!({ "id": 1, "method": "project.tree", "params": { "cwd": folder } });
    let request = Request::post("/v1/rpc")
        .header("host", host)
        .header("content-type", "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

#[tokio::test]
async fn open_access_is_opt_in_and_stays_within_the_workspace_root() {
    let folder = tempfile::tempdir().unwrap();
    let local = "127.0.0.1:8787";
    std::env::remove_var(ROOT);

    std::env::remove_var(OPEN);
    let (status, _) = list_folder(folder.path(), local).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    std::env::set_var(OPEN, "true");
    let (status, _) = list_folder(folder.path(), local).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    std::env::set_var(OPEN, "1");
    let (status, _) = list_folder(folder.path(), "evil.example:8787").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Unset or empty, the root is the folder the server was started in.
    for root in [None, Some("")] {
        if let Some(root) = root {
            std::env::set_var(ROOT, root);
        }
        let (status, body) = list_folder(folder.path(), local).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["error"]["code"], 4032, "{body}");
    }
    // A server started in the root of a file system has no bound until one is set. The setting may
    // name that root on purpose.
    let file_system_root = folder.path().ancestors().last().unwrap();
    std::env::set_current_dir(file_system_root).unwrap();
    let (status, body) = list_folder(folder.path(), local).await;
    assert_eq!(status, StatusCode::OK);
    let message = body["error"]["message"].as_str().unwrap();
    assert!(message.contains(ROOT), "{body}");
    for root in [folder.path(), file_system_root] {
        std::env::set_var(ROOT, root);
        let (status, body) = list_folder(folder.path(), local).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.get("error").is_none(), "{body}");
    }
}
