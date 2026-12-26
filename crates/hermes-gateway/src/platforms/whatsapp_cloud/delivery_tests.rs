// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Outbound recipient, error-body and partial-delivery tests on recorded responses.

use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

use hermes_core::errors::SendErrorKind;
use hermes_core::traits::PlatformAdapter;

use super::super::tests::fixture_adapter;
use super::*;
use crate::platforms::whatsapp_cloud::MAX_WHATSAPP_CLOUD_CHARS;

async fn mount(server: &MockServer, times: u64, response: ResponseTemplate) {
    Mock::given(method("POST"))
        .respond_with(response)
        .up_to_n_times(times)
        .mount(server)
        .await;
}

fn accepted() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"messages": [{"id": "wamid.out"}]}))
}

fn meta_error(status: u16, code: i64) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "error": {"message": format!("(#{code}) to 15550001111"), "code": code}
    }))
}

async fn send_error(response: ResponseTemplate) -> GatewayError {
    let server = MockServer::start().await;
    mount(&server, 1, response).await;
    fixture_adapter(server.uri())
        .send_message("+15550001111", "test", None)
        .await
        .expect_err("Graph error")
}

#[tokio::test]
async fn error_body_fails_the_send_whatever_the_status() {
    for status in [200, 400] {
        let error = send_error(meta_error(status, 131_047)).await;
        assert!(matches!(error, GatewayError::SendFailed(_)), "{error}");
        let rendered = error.to_string();
        assert!(rendered.ends_with("(Meta error 131047)"), "{rendered}");
        assert!(!rendered.contains("15550001111"), "quoted Meta's message");
    }
    let uncoded = ResponseTemplate::new(200).set_body_json(json!({"error": {"message": "no"}}));
    assert!(matches!(
        send_error(uncoded).await,
        GatewayError::SendFailed(_)
    ));
}

#[tokio::test]
async fn rate_limit_codes_are_reported_as_rate_limits() {
    for code in [4, 80007, 130_429, 131_048, 131_056, 131_064] {
        for status in [200, 400, 403] {
            let error = send_error(meta_error(status, code)).await;
            assert!(
                matches!(
                    error,
                    GatewayError::RateLimited {
                        retry_after_secs: None
                    }
                ),
                "HTTP {status}, code {code}: {error}"
            );
        }
    }
}

#[tokio::test]
async fn auth_codes_are_reported_as_auth_errors_whatever_the_status() {
    for code in [0, 3, 10, 190, 200, 299, 131_005] {
        let error = send_error(meta_error(400, code)).await;
        assert!(
            matches!(error, GatewayError::Auth(_)),
            "code {code}: {error}"
        );
    }
    for code in [199, 300] {
        let error = send_error(meta_error(400, code)).await;
        assert!(
            matches!(error, GatewayError::SendFailed(_)),
            "code {code}: {error}"
        );
    }
}

#[tokio::test]
async fn a_null_error_field_still_counts_as_sent() {
    let server = MockServer::start().await;
    let reply = json!({"messages": [{"id": "wamid.out"}], "error": null});
    let response = ResponseTemplate::new(200).set_body_json(reply);
    mount(&server, 1, response).await;
    fixture_adapter(server.uri())
        .send_message("+15550001111", "test", None)
        .await
        .expect("sent");
}

#[tokio::test]
async fn success_replies_that_cannot_be_read_are_not_reported_as_sent() {
    // Valid JSON, so only the size cap can refuse it.
    let oversized = json!({"messages": [{"id": "x".repeat(SMALL_HTTP_BODY_MAX_BYTES)}]});
    for response in [
        ResponseTemplate::new(200),
        ResponseTemplate::new(200).set_body_string("ok"),
        ResponseTemplate::new(200).set_body_json(oversized),
    ] {
        let error = send_error(response).await;
        assert_eq!(error.send_error_kind(), SendErrorKind::Unknown, "{error}");
        assert_eq!(
            error.to_string(),
            "Send failed: WhatsApp Cloud send: the reply could not be read; the message may have \
             been delivered"
        );
    }
}

#[tokio::test]
async fn failure_after_the_first_part_reports_what_was_delivered() {
    for (status, code) in [
        (401, 190),
        (400, 131_056),
        (502, 131_016),
        (503, 131_016),
        (504, 131_016),
    ] {
        let server = MockServer::start().await;
        mount(&server, 1, accepted()).await;
        mount(&server, 1, meta_error(status, code)).await;
        let error = fixture_adapter(server.uri())
            .send_message(
                "+15550001111",
                &"x".repeat(MAX_WHATSAPP_CLOUD_CHARS * 3),
                None,
            )
            .await
            .expect_err("second part");
        let rendered = error.to_string();
        assert!(
            rendered.contains("1 of 3 messages already delivered"),
            "{rendered}"
        );
        assert_eq!(matches!(error, GatewayError::Auth(_)), status == 401);
        let kind = error.send_error_kind();
        assert_ne!(kind, SendErrorKind::Transient, "{rendered}");
    }
    let refused = GatewayError::ConnectionFailed("connection failed".into());
    let error = after_partial_delivery(refused, 1, 2);
    assert_ne!(error.send_error_kind(), SendErrorKind::Transient);
    assert_eq!(
        error.to_string(),
        "Send failed: connection failed; 1 of 2 messages already delivered"
    );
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
            classify_transport_error("WhatsApp Cloud send", request.await.expect_err("no answer"));
        assert_eq!(error.send_error_kind(), kind, "{scheme}: {error}");
    }
}

#[tokio::test]
async fn captions_are_limited_by_characters_before_sending() {
    let server = MockServer::start().await;
    mount(&server, 4, accepted()).await;
    let adapter = fixture_adapter(server.uri());
    let link = "https://files.example.test/a.pdf";
    let longest = "é".repeat(1024);
    let too_long = "é".repeat(1025);
    let chat = "+15550001111";
    adapter
        .send_image_url(chat, link, Some(&longest))
        .await
        .expect("image");
    adapter
        .send_file(chat, link, Some(&longest))
        .await
        .expect("file");
    for refused in [
        adapter.send_image_url(chat, link, Some(&too_long)).await,
        adapter.send_file(chat, link, Some(&too_long)).await,
    ] {
        assert!(
            matches!(refused, Err(GatewayError::SendFailed(_))),
            "{refused:?}"
        );
    }
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 2);
    for (request, kind) in requests.iter().zip(["image", "document"]) {
        let body: Value = serde_json::from_slice(&request.body).expect("JSON");
        assert_eq!(body[kind]["caption"], longest);
    }
}

#[tokio::test]
async fn numbers_without_a_plus_are_refused_before_sending() {
    let server = MockServer::start().await;
    mount(&server, 3, accepted()).await;
    let adapter = fixture_adapter(server.uri());
    let link = "https://files.example.test/a.pdf";
    let number = "15550001111";
    for refused in [
        adapter.send_message(number, "hi", None).await,
        adapter.send_image_url(number, link, None).await,
        adapter.send_file(number, link, None).await,
    ] {
        let error = refused.expect_err("no country code");
        assert!(matches!(error, GatewayError::SendFailed(_)), "{error}");
        assert!(!error.to_string().contains(number), "quoted the number");
    }
    let requests = server.received_requests().await.expect("requests");
    assert!(requests.is_empty());
}

#[tokio::test]
async fn business_scoped_ids_are_addressed_as_recipients() {
    let server = MockServer::start().await;
    mount(&server, 6, accepted()).await;
    let adapter = fixture_adapter(server.uri());
    let link = "https://files.example.test/a.pdf";
    for (chat, used, unused) in [
        ("US.13491208655302741918", "recipient", "to"),
        ("+15550001111", "to", "recipient"),
    ] {
        server.reset().await;
        mount(&server, 3, accepted()).await;
        adapter.send_message(chat, "hi", None).await.expect("text");
        adapter
            .send_image_url(chat, link, None)
            .await
            .expect("image");
        adapter.send_file(chat, link, None).await.expect("file");
        for request in server.received_requests().await.expect("requests") {
            let body: Value = serde_json::from_slice(&request.body).expect("JSON");
            assert_eq!(body[used], chat);
            assert_eq!(body.get(unused), None);
        }
    }
    assert!(!is_business_scoped_id("US."));
    assert!(!is_business_scoped_id("us.1"));
}
