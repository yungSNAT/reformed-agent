// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TEST_ACCOUNT_SID: &str = "fixture-sec-account";
const TEST_FROM: &str = "+10000000000";
const TEST_TO: &str = "+10000000001";
const TEST_MESSAGES_PATH: &str = "/2010-04-01/Accounts/fixture-sec-account/Messages.json";

fn build_test_adapter(base_url: &str, token: &str) -> SmsAdapter {
    let mut adapter = SmsAdapter::new(SmsConfig {
        provider: "twilio".into(),
        account_sid: TEST_ACCOUNT_SID.into(),
        auth_token: token.into(),
        from_number: TEST_FROM.into(),
        proxy: AdapterProxyConfig::default(),
    })
    .expect("valid SMS config should build adapter");
    adapter.messages_url = format!("{base_url}{TEST_MESSAGES_PATH}");
    adapter
}

async fn mount_redirect_pair(expected_hits: u64) -> (MockServer, MockServer) {
    let origin = MockServer::start().await;
    let sink = MockServer::start().await;
    for verb in ["POST", "GET"] {
        Mock::given(method(verb))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&sink)
            .await;
    }
    let redirect_target = format!("{}/capture", sink.uri());
    Mock::given(method("POST"))
        .and(path(TEST_MESSAGES_PATH))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", redirect_target.as_str())
                .set_body_string("redirect refused"),
        )
        .expect(expected_hits)
        .mount(&origin)
        .await;
    (origin, sink)
}

#[test]
fn sms_new_rejects_invalid_proxy_url() {
    let err = match SmsAdapter::new(SmsConfig {
        provider: "twilio".into(),
        account_sid: TEST_ACCOUNT_SID.into(),
        auth_token: "fixture-proxy-check".into(),
        from_number: TEST_FROM.into(),
        proxy: AdapterProxyConfig {
            http_proxy: Some("http://[::1".into()),
            socks_proxy: None,
        },
    }) {
        Ok(_) => panic!("invalid HTTP proxy must fail client creation"),
        Err(err) => err,
    };
    assert!(
        matches!(err, GatewayError::ConnectionFailed(ref msg) if msg.contains("Invalid HTTP proxy")),
        "unexpected error: {err:?}"
    );
}

#[tokio::test]
async fn sms_client_refuses_redirects_and_withholds_basic_auth() {
    let (origin, sink) = mount_redirect_pair(2).await;
    let adapter = build_test_adapter(&origin.uri(), "fixture-redirect-guard");

    let sms_err = match adapter.send_sms(TEST_TO, "Hello").await {
        Ok(()) => panic!("302 redirect must be rejected for SMS"),
        Err(err) => err,
    };
    assert!(
        matches!(
            sms_err,
            GatewayError::SendFailed(ref msg)
                if msg.contains("HTTP 302") && msg.contains("redirect refused")
        ),
        "unexpected SMS redirect error: {sms_err:?}"
    );

    let mms_err = match adapter
        .send_file(TEST_TO, "https://example.invalid/pic.png", Some("cap"))
        .await
    {
        Ok(()) => panic!("302 redirect must be rejected for MMS"),
        Err(err) => err,
    };
    assert!(
        matches!(mms_err, GatewayError::SendFailed(ref msg) if msg.contains("HTTP 302")),
        "unexpected MMS redirect error: {mms_err:?}"
    );

    origin.verify().await;
    sink.verify().await;
}

#[tokio::test]
async fn twilio_rejection_preserves_exact_limit_and_truncates_oversized_errors() {
    const ERROR_CAP: usize = 8192;
    let server = MockServer::start().await;
    let adapter = build_test_adapter(&server.uri(), "fixture-error-cap");

    let exact_body = "a".repeat(ERROR_CAP);
    Mock::given(method("POST"))
        .and(path(TEST_MESSAGES_PATH))
        .respond_with(ResponseTemplate::new(500).set_body_string(exact_body.clone()))
        .expect(1)
        .mount(&server)
        .await;

    let exact_err = match adapter.send_sms(TEST_TO, "exact").await {
        Ok(()) => panic!("500 status must fail"),
        Err(err) => err,
    };
    let expected_exact = format!("Twilio API error: HTTP 500 Internal Server Error: {exact_body}");
    assert!(
        matches!(exact_err, GatewayError::SendFailed(ref msg) if msg == &expected_exact),
        "exact-cap body must not be truncated"
    );

    server.reset().await;
    let oversized_body = "b".repeat(ERROR_CAP + 1);
    Mock::given(method("POST"))
        .and(path(TEST_MESSAGES_PATH))
        .respond_with(ResponseTemplate::new(502).set_body_string(oversized_body))
        .expect(1)
        .mount(&server)
        .await;

    let over_err = match adapter.send_sms(TEST_TO, "oversized").await {
        Ok(()) => panic!("502 status must fail"),
        Err(err) => err,
    };
    let expected_prefix = format!(
        "Twilio API error: HTTP 502 Bad Gateway: {}...[truncated]",
        "b".repeat(ERROR_CAP)
    );
    assert!(
        matches!(over_err, GatewayError::SendFailed(ref msg) if msg == &expected_prefix),
        "oversized error body must be capped at TWILIO_ERROR_BODY_MAX_BYTES"
    );
}

async fn read_raw_error_response(payload: &[u8], cap: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback socket");
    let addr = listener.local_addr().expect("socket local addr");
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .expect("build client");
    let server_fut = async {
        let (mut conn, _) = listener.accept().await.expect("accept test client");
        let mut scratch = [0u8; 1024];
        let _ = conn.read(&mut scratch).await;
        conn.write_all(payload).await.expect("write raw reply");
        let _ = conn.shutdown().await;
    };
    let client_fut = async {
        let resp = client
            .get(format!("http://{addr}/"))
            .send()
            .await
            .expect("send test GET");
        read_twilio_error_body(resp, cap).await
    };
    let ((), text) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(server_fut, client_fut)
    })
    .await
    .expect("raw error read timed out");
    text
}

#[tokio::test]
async fn read_twilio_error_body_handles_chunked_overflow_and_broken_stream() {
    let chunked = b"HTTP/1.1 500 Internal Server Error\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n3\r\nabc\r\n5\r\ndefgh\r\n0\r\n\r\n";
    assert_eq!(
        read_raw_error_response(chunked, 5).await,
        "abcde...[truncated]"
    );

    let broken = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 50\r\nConnection: close\r\n\r\npartial";
    assert_eq!(read_raw_error_response(broken, 64).await, "partial");
}
