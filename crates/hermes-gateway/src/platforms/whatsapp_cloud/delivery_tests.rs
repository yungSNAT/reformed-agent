//! Outbound recipient, error-body and partial-delivery tests on recorded responses.

use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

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
async fn accepted_replies_without_a_readable_body_still_count_as_sent() {
    for response in [
        ResponseTemplate::new(200),
        ResponseTemplate::new(200).set_body_string("ok"),
        ResponseTemplate::new(200).set_body_json(json!({"success": true, "error": null})),
    ] {
        let server = MockServer::start().await;
        mount(&server, 1, response).await;
        fixture_adapter(server.uri())
            .send_message("+15550001111", "test", None)
            .await
            .expect("sent");
    }
}

#[tokio::test]
async fn failure_after_the_first_part_reports_what_was_delivered() {
    for (status, code) in [(401, 190), (400, 131_056), (503, 131_016)] {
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
    }
    let refused = GatewayError::ConnectionFailed("connection failed".into());
    assert!(matches!(
        after_partial_delivery(refused, 1, 2),
        GatewayError::ConnectionFailed(reason) if reason.ends_with("1 of 2 messages already delivered")
    ));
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
