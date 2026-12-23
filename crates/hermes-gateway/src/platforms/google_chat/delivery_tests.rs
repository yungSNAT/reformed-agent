//! Outbound markup, threading, pacing and partial-delivery tests on recorded responses.

use std::sync::Arc;
use std::time::Instant;

use wiremock::matchers::{method, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use hermes_core::traits::{ParseMode, PlatformAdapter};

use super::super::tests::fixture_adapter;
use super::*;
use crate::dm::DmManager;
use crate::gateway::{Gateway, GatewayConfig};
use crate::platforms::google_chat::MAX_GOOGLE_CHAT_CHARS;
use crate::session::SessionManager;

const SPACE: &str = "spaces/AAA";
const THREAD: &str = "spaces/AAA/threads/T1";

async fn accepting_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    server
}

/// Build an adapter that waits only briefly between parts.
fn quick_adapter(server: &MockServer) -> GoogleChatAdapter {
    let mut adapter = fixture_adapter(format!("{}/v1", server.uri()));
    adapter.write_interval = Duration::from_millis(1);
    adapter
}

fn parts(count: usize) -> String {
    "x".repeat(MAX_GOOGLE_CHAT_CHARS * count)
}

fn body(request: &Request) -> Value {
    serde_json::from_slice(&request.body).expect("request JSON")
}

async fn requests(server: &MockServer) -> Vec<Request> {
    server.received_requests().await.expect("requests")
}

#[tokio::test]
async fn sends_and_edits_ask_for_chat_markup_whatever_the_app_default() {
    let server = accepting_server().await;
    let adapter = quick_adapter(&server);
    for mode in [None, Some(ParseMode::Markdown), Some(ParseMode::Plain)] {
        adapter
            .send_message(SPACE, "**hi**", mode)
            .await
            .expect("send");
    }
    adapter
        .edit_message(SPACE, "m1", "**hi**")
        .await
        .expect("edit");

    let requests = requests(&server).await;
    assert_eq!(requests.len(), 4);
    for request in &requests {
        assert_eq!(body(request)["markupSyntax"], "MARKUP_SYNTAX_CHAT");
    }
    // Google rejects an update mask that names markupSyntax.
    assert_eq!(requests[3].url.query(), Some("updateMask=text"));
}

#[tokio::test]
async fn parts_of_a_long_message_wait_their_turn_in_one_thread() {
    let server = accepting_server().await;
    let mut adapter = fixture_adapter(format!("{}/v1", server.uri()));
    assert_eq!(adapter.write_interval, Duration::from_secs(1));
    adapter.write_interval = Duration::from_millis(300);
    let started = Instant::now();
    adapter
        .send_message(SPACE, &parts(3), None)
        .await
        .expect("three parts");
    assert!(started.elapsed() >= Duration::from_millis(600));
    adapter
        .send_message(SPACE, &parts(2), None)
        .await
        .expect("another message");
    adapter
        .send_message(SPACE, "short", None)
        .await
        .expect("one part");

    let requests = requests(&server).await;
    let keys: Vec<Option<String>> = requests
        .iter()
        .map(|request| {
            let key = body(request)["thread"]["threadKey"]
                .as_str()
                .map(ToOwned::to_owned);
            let asks_for_thread = request.url.query()
                == Some("messageReplyOption=REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD");
            assert_eq!(key.is_some(), asks_for_thread);
            key
        })
        .collect();
    assert_eq!(keys.len(), 6);
    assert!(keys[0].is_some() && keys[3].is_some());
    assert!(keys[0] == keys[1] && keys[1] == keys[2]);
    assert_eq!(keys[3], keys[4]);
    assert_ne!(keys[0], keys[3]);
    assert_eq!(keys[5], None);
}

#[tokio::test]
async fn failure_after_the_first_part_reports_what_was_delivered() {
    for status in [401, 429, 503] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).insert_header("retry-after", "7"))
            .mount(&server)
            .await;

        let error = quick_adapter(&server)
            .send_message(SPACE, &parts(4), None)
            .await
            .expect_err("third part");

        let rendered = error.to_string();
        assert!(
            rendered.contains("2 of 4 messages already delivered"),
            "HTTP {status}: {rendered}"
        );
        assert_eq!(matches!(error, GatewayError::Auth(_)), status == 401);
        assert_eq!(rendered.contains("retry after 7s"), status == 429);
        assert_eq!(requests(&server).await.len(), 3);
    }
}

#[test]
fn partial_delivery_keeps_the_connection_error_kind() {
    let refused = || GatewayError::ConnectionFailed("Google Chat send: connection failed".into());
    let error = after_partial_delivery(refused(), 1, 2);
    assert!(matches!(error, GatewayError::ConnectionFailed(_)));
    assert!(error
        .to_string()
        .ends_with("1 of 2 messages already delivered"));
    let error = after_partial_delivery(refused(), 0, 2);
    assert!(!error.to_string().contains("already delivered"));
}

#[tokio::test]
async fn expired_access_token_is_named_as_the_cause() {
    for status in [401, 403] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(query_param_is_missing("messageReplyOption"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&server)
            .await;
        let error = quick_adapter(&server)
            .send_message(SPACE, "hi", None)
            .await
            .expect_err("refused");
        assert!(matches!(error, GatewayError::Auth(_)));
        let rendered = error.to_string();
        assert_eq!(
            rendered.contains("the access token is invalid or has expired"),
            status == 401,
            "HTTP {status}: {rendered}"
        );
        assert!(!rendered.contains("fixture-token"));
    }
}

#[tokio::test]
async fn images_in_a_reply_stay_in_its_thread() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(query_param(
            "messageReplyOption",
            "REPLY_MESSAGE_FALLBACK_TO_NEW_THREAD",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let gateway = Gateway::new(
        Arc::new(SessionManager::new(Default::default())),
        DmManager::with_ignore_behavior(),
        GatewayConfig::default(),
    );
    gateway
        .register_adapter("google_chat", Arc::new(quick_adapter(&server)))
        .await;

    let image = "https://img.example.test/chart.png";
    gateway
        .send_message_threaded(
            "google_chat",
            SPACE,
            &format!("Here it is\n![Chart]({image})"),
            None,
            Some(THREAD),
        )
        .await
        .expect("reply with an image");

    let requests = requests(&server).await;
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(body(request)["thread"]["name"], THREAD);
    }
    assert_eq!(body(&requests[1])["text"], format!("Chart\n{image}"));
}
