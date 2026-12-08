use super::*;
use base64::{engine::general_purpose, Engine as _};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fixture_jwt(subject: &str, exp_offset_secs: i64) -> String {
    let claims = json!({
        "sub": subject,
        "exp": jiff::Timestamp::now().as_second() + exp_offset_secs,
        "scope": "inference:invoke",
    });
    format!(
        "e30.{}.fixture",
        general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap())
    )
}

/// Saves a Nous login holding `access_token`, points the auth flow at `server`
/// and returns an app on a Nous model that streams its lifecycle notices.
async fn nous_app(
    server: &MockServer,
    access_token: &str,
) -> (App, tokio::sync::mpsc::UnboundedReceiver<crate::tui::Event>) {
    let home = hermes_home_dir();
    tokio::fs::create_dir_all(home.join("auth")).await.unwrap();
    let origin = server.uri();
    let inference_url = format!("{origin}/inference/v1");
    let legacy = home.join("nous-fixture.json");
    tokio::fs::write(
        &legacy,
        json!({
            "portal_base_url": origin,
            "inference_base_url": inference_url,
            "client_id": "fixture-client",
            "scope": "inference:invoke",
            "token_type": "Bearer",
            "access_token": access_token,
            "refresh_token": "fixture-renewal",
            "obtained_at": hermes_core::time::now_rfc3339(),
        })
        .to_string(),
    )
    .await
    .unwrap();
    for proxy in ["HTTP_PROXY", "HTTPS_PROXY"] {
        std::env::set_var(proxy, "http://127.0.0.1:1");
    }
    std::env::set_var("NO_PROXY", "127.0.0.1");
    std::env::set_var("HERMES_CONTEXTLATTICE_UI_STATUS", "0");
    std::env::set_var("HERMES_NOUS_OAUTH_FILE", &legacy);
    std::env::set_var("HERMES_PORTAL_BASE_URL", &origin);
    std::env::set_var("NOUS_INFERENCE_BASE_URL", &inference_url);
    std::env::set_var("HERMES_AUTO_NOUS_REAUTH", "off");
    std::env::set_var(
        "HERMES_TOKEN_STORE_KEY_B64",
        general_purpose::STANDARD.encode([0u8; 32]),
    );

    let cli = <crate::cli::Cli as clap::Parser>::try_parse_from(["hermes"])
        .expect("default cli args should parse");
    let mut app = App::new(cli).await.expect("app should construct");
    app.current_model = "nous:fixture".into();
    let (tx, events) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(StreamHandle::from(tx)));
    (app, events)
}

/// Lifecycle notices the app has streamed so far, in order.
fn notices(events: &mut tokio::sync::mpsc::UnboundedReceiver<crate::tui::Event>) -> Vec<String> {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            crate::tui::Event::StreamChunk(chunk) => chunk.delta.and_then(|delta| delta.extra),
            _ => None,
        })
        .filter(|extra| extra["ui_event"] == "lifecycle")
        .map(|extra| extra["message"].as_str().expect("notice text").to_owned())
        .collect()
}

#[tokio::test]
async fn nous_runtime_refresh_applies_a_usable_saved_credential_without_a_request() {
    if !crate::isolated_test_profile::enter(
        "app::auth_context_w6r2_tests::nous_runtime_refresh_applies_a_usable_saved_credential_without_a_request",
    ) {
        return;
    }
    let server = MockServer::start().await;
    let token = fixture_jwt("saved", 3600);
    let (mut app, mut events) = nous_app(&server, &token).await;

    app.refresh_runtime_provider_credentials_if_needed(false)
        .await;

    assert_eq!(std::env::var("NOUS_API_KEY").unwrap(), token);
    assert_eq!(notices(&mut events), ["refreshed Nous runtime credential"]);
    assert!(server.received_requests().await.unwrap().is_empty());

    // The same credential again changes nothing, so nothing is announced.
    app.refresh_runtime_provider_credentials_if_needed(false)
        .await;
    assert!(notices(&mut events).is_empty());
    assert_eq!(app.current_model, "nous:fixture");
}

#[tokio::test]
async fn nous_runtime_refresh_reports_a_failed_cache_read_after_contention() {
    if !crate::isolated_test_profile::enter(
        "app::auth_context_w6r2_tests::nous_runtime_refresh_reports_a_failed_cache_read_after_contention",
    ) {
        return;
    }
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/oauth/token"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({"error": "slow_down"})))
        .expect(2)
        .mount(&server)
        .await;
    let (mut app, mut events) = nous_app(&server, &fixture_jwt("expired", -60)).await;

    app.refresh_runtime_provider_credentials_if_needed(true)
        .await;

    let notices = notices(&mut events);
    assert_eq!(notices.len(), 2, "{notices:?}");
    assert!(
        notices[0].starts_with(
            "warning: Nous cached credential hydration failed after refresh contention ("
        ),
        "{notices:?}",
    );
    assert!(
        notices[1].starts_with("warning: Nous credential refresh skipped ("),
        "{notices:?}",
    );
    assert!(std::env::var("NOUS_API_KEY").is_err());
    server.verify().await;
}
