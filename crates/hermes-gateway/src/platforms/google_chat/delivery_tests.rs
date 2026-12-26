// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Outbound markup, threading, pacing and partial-delivery tests on recorded responses.

use std::sync::Arc;
use std::time::Instant;

use wiremock::matchers::{method, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use hermes_core::errors::SendErrorKind;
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

/// Build an adapter that waits only briefly between writes.
fn quick_adapter(server: &MockServer) -> GoogleChatAdapter {
    fixture_adapter(format!("{}/v1", server.uri()))
}

/// Build an adapter whose waits are long enough to measure.
fn paced_adapter(server: &MockServer) -> GoogleChatAdapter {
    let mut adapter = quick_adapter(server);
    adapter.write_interval = Duration::from_millis(300);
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
            .send_message(SPACE, "**hi** <users/all>", mode)
            .await
            .expect("send");
    }
    adapter
        .edit_message(SPACE, "m1", "**hi** <users/all>")
        .await
        .expect("edit");

    let requests = requests(&server).await;
    assert_eq!(requests.len(), 4);
    for request in &requests {
        let body = body(request);
        assert_eq!(body["markupSyntax"], "MARKUP_SYNTAX_CHAT");
        // Google would notify everyone in the space for `<users/all>`.
        assert!(body["text"].as_str().expect("text").ends_with("* @all"));
    }
    // Google rejects an update mask that names markupSyntax.
    assert_eq!(requests[3].url.query(), Some("updateMask=text"));
}

#[tokio::test]
async fn parts_of_a_long_message_wait_their_turn_in_one_thread() {
    let server = accepting_server().await;
    let adapter = paced_adapter(&server);
    let production = GoogleChatAdapter::new(adapter.config().clone()).expect("adapter");
    assert_eq!(production.write_interval, Duration::from_secs(1));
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
async fn a_thread_name_is_a_destination_by_itself() {
    let server = accepting_server().await;
    let adapter = quick_adapter(&server);
    let other = "spaces/AAA/threads/T2";
    for thread_id in [None, Some(other)] {
        adapter
            .send_message_threaded(THREAD, "report", None, thread_id)
            .await
            .expect("send to a thread");
    }
    assert!(adapter
        .send_message("spaces/AAA/threads/", "report", None)
        .await
        .is_err());

    let requests = requests(&server).await;
    assert_eq!(requests.len(), 2);
    for (request, thread) in requests.iter().zip([THREAD, other]) {
        assert_eq!(request.url.path(), "/v1/spaces/AAA/messages");
        assert_eq!(body(request)["thread"], json!({"name": thread}));
    }
}

#[tokio::test]
async fn later_parts_follow_the_thread_google_used() {
    let moved = "spaces/AAA/threads/T2";
    let named = |name: &str| json!({"thread": {"name": name}}).to_string();
    for (reply, expected) in [
        (named(moved), moved),
        // The part was delivered, so a reply without a usable thread must not fail the send.
        (named("spaces/BBB/threads/T2"), THREAD),
        (json!({"thread": {}}).to_string(), THREAD),
        ("not JSON".to_owned(), THREAD),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string(reply.as_str()))
            .mount(&server)
            .await;
        let adapter = quick_adapter(&server);
        adapter
            .send_message_threaded(SPACE, &parts(3), None, Some(THREAD))
            .await
            .expect("threaded reply");
        adapter
            .send_message(SPACE, &parts(2), None)
            .await
            .expect("new thread");

        let threads: Vec<Value> = requests(&server)
            .await
            .iter()
            .map(|request| body(request)["thread"].clone())
            .collect();
        assert_eq!(threads.len(), 5, "{reply}");
        assert_eq!(threads[0], json!({"name": THREAD}), "{reply}");
        for thread in &threads[1..3] {
            assert_eq!(*thread, json!({"name": expected}), "{reply}");
        }
        // Parts that share a key stay together without reading the reply.
        assert!(threads[3]["threadKey"].is_string(), "{reply}");
        assert_eq!(threads[3], threads[4], "{reply}");
    }
}

#[tokio::test]
async fn every_write_to_a_space_waits_its_turn() {
    let server = accepting_server().await;
    let adapter = paced_adapter(&server);
    let started = Instant::now();
    let (sent, edited) = tokio::join!(
        adapter.send_message(SPACE, "one", None),
        adapter.edit_message(SPACE, "m1", "two"),
    );
    sent.expect("send");
    edited.expect("edit");
    assert!(started.elapsed() >= Duration::from_millis(300));
    adapter.delete_message(SPACE, "m1").await.expect("delete");
    assert!(started.elapsed() >= Duration::from_millis(600));
}

#[tokio::test]
async fn spaces_wait_separately_and_are_forgotten_once_free() {
    let server = accepting_server().await;
    let mut adapter = quick_adapter(&server);
    adapter.write_interval = Duration::from_secs(3600);
    for space in [SPACE, "spaces/BBB"] {
        tokio::time::timeout(
            Duration::from_secs(30),
            adapter.send_message(space, "hi", None),
        )
        .await
        .expect("no wait for another space")
        .expect("send");
    }
    assert_eq!(adapter.next_writes.lock().await.len(), 2);

    tokio::time::pause();
    tokio::time::advance(adapter.write_interval).await;
    tokio::time::resume();
    adapter
        .send_message("spaces/CCC", "hi", None)
        .await
        .expect("send");
    assert_eq!(adapter.next_writes.lock().await.len(), 1);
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
        assert_eq!(
            rendered.matches("Google Chat send").count(),
            1,
            "{rendered}"
        );
        assert_ne!(
            error.send_error_kind(),
            SendErrorKind::Transient,
            "HTTP {status}: {rendered}"
        );
        assert_eq!(matches!(error, GatewayError::Auth(_)), status == 401);
        assert_eq!(rendered.contains("retry after 7s"), status == 429);
        assert_eq!(requests(&server).await.len(), 3);
    }
}

#[test]
fn a_partly_delivered_message_is_not_safe_to_retry() {
    let refused = || GatewayError::ConnectionFailed("Google Chat send: connection failed".into());
    let error = after_partial_delivery(refused(), 1, 2);
    assert_ne!(error.send_error_kind(), SendErrorKind::Transient);
    assert_eq!(
        error.to_string(),
        "Send failed: Google Chat send: connection failed; 1 of 2 messages already delivered"
    );
    let error = after_partial_delivery(refused(), 0, 2);
    assert_eq!(error.send_error_kind(), SendErrorKind::Transient);
    assert!(!error.to_string().contains("already delivered"));
}

#[tokio::test]
async fn only_a_failure_to_connect_is_safe_to_retry() {
    // Nothing answers here, so HTTP waits for a reply and HTTPS waits to finish connecting.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = silent.local_addr().expect("address");
    let client = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(std::time::Duration::from_millis(250))
        .timeout(std::time::Duration::from_secs(1))
        .build()
        .expect("client");
    for (scheme, kind) in [
        ("http", SendErrorKind::Unknown),
        ("https", SendErrorKind::Transient),
    ] {
        let request = client.get(format!("{scheme}://{address}")).send();
        let error =
            classify_transport_error("Google Chat send", request.await.expect_err("no answer"));
        assert_eq!(error.send_error_kind(), kind, "{scheme}: {error}");
    }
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
async fn images_in_a_reply_wait_their_turn_and_stay_in_its_thread() {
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
        .register_adapter("google_chat", Arc::new(paced_adapter(&server)))
        .await;

    let image = "https://img.example.test/chart.png";
    let started = Instant::now();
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
    assert!(started.elapsed() >= Duration::from_millis(300));

    let requests = requests(&server).await;
    assert_eq!(requests.len(), 2);
    for request in &requests {
        assert_eq!(body(request)["thread"]["name"], THREAD);
    }
    assert_eq!(body(&requests[1])["text"], format!("Chart\n{image}"));
}
