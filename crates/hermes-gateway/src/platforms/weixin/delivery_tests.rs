// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use hermes_core::traits::PlatformAdapter;

use super::super::{
    WeChatAdapter, WeixinConfig, API_TIMEOUT_MS, EP_GET_UPLOAD_URL, EP_SEND_MESSAGE,
};
use super::*;
use crate::adapter::AdapterProxyConfig;

/// A public address, so that the URL checks pass. The proxy answers for it.
const IMAGE_URL: &str = "http://93.184.216.34/chart.png";

fn adapter(base_url: &str, http_proxy: Option<String>) -> WeChatAdapter {
    WeChatAdapter::new(WeixinConfig {
        account_id: "delivery".into(),
        token: "fixture".into(),
        base_url: base_url.into(),
        cdn_base_url: base_url.into(),
        dm_policy: "open".into(),
        group_policy: "disabled".into(),
        allow_from: vec![],
        group_allow_from: vec![],
        proxy: AdapterProxyConfig {
            http_proxy,
            socks_proxy: None,
        },
    })
    .unwrap()
}

/// Post an empty payload and return the error.
async fn post_error(base_url: &str, endpoint: &str) -> GatewayError {
    let adapter = adapter(base_url, None);
    WeChatAdapter::ilink_post(&adapter.inner, endpoint, json!({}), API_TIMEOUT_MS)
        .await
        .unwrap_err()
}

/// Accept a connection and read all of the request that `post_error` sends.
async fn accept_request(listener: &TcpListener) -> TcpStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"}}") {
        assert_ne!(stream.read_buf(&mut request).await.unwrap(), 0);
    }
    stream
}

#[tokio::test]
async fn only_a_message_without_a_usable_reply_may_have_been_delivered() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    for (reply, reason, refused) in [
        ("", "weixin POST", false),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 20\r\n\r\n{",
            "weixin read",
            false,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\n<html>",
            "weixin JSON",
            false,
        ),
        (
            "HTTP/1.1 413 Too Large\r\nContent-Length: 6\r\n\r\n<html>",
            "413 Payload Too Large [<html>]",
            true,
        ),
        (
            "HTTP/1.1 500 Failed\r\nContent-Length: 10\r\n\r\n{\"ret\":-1}",
            "500 Internal Server Error [{\"ret\":-1}]",
            true,
        ),
        (
            "HTTP/1.1 413 Too Large\r\nContent-Length: 20\r\n\r\n<html>",
            "weixin read",
            true,
        ),
        (
            "HTTP/1.1 302 Found\r\nLocation: http://other.invalid/\r\nContent-Length: 0\r\n\r\n",
            "weixin POST",
            true,
        ),
    ] {
        for endpoint in [EP_SEND_MESSAGE, EP_GET_UPLOAD_URL] {
            let serve = async {
                let mut stream = accept_request(&listener).await;
                stream.write_all(reply.as_bytes()).await.unwrap();
            };
            let (error, ()) = tokio::join!(post_error(&base_url, endpoint), serve);
            let unconfirmed = endpoint == EP_SEND_MESSAGE && !refused;
            assert!(error.to_string().contains(reason), "{error}");
            assert_eq!(may_have_arrived(&error), unconfirmed, "{error}");
            assert_eq!(
                matches!(error, GatewayError::SendFailed(_)),
                unconfirmed,
                "{error}"
            );
        }
    }
}

#[tokio::test]
async fn a_message_not_answered_before_the_deadline_may_have_been_delivered() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let silent = tokio::spawn(async move {
        let _stream = accept_request(&listener).await;
        // With the clock paused, the wait for a reply runs straight to its deadline.
        tokio::time::pause();
        std::future::pending::<()>().await;
    });
    let error = post_error(&base_url, EP_SEND_MESSAGE).await;
    silent.abort();
    assert!(may_have_arrived(&error), "{error}");
}

#[tokio::test(start_paused = true)]
async fn a_message_that_never_left_was_not_delivered() {
    // Nothing answers the TLS handshake, so the first case times out while connecting.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unanswered = format!("https://{}", silent.local_addr().unwrap());
    for base_url in [unanswered.as_str(), "not a URL"] {
        let error = post_error(base_url, EP_SEND_MESSAGE).await;
        assert!(
            matches!(error, GatewayError::ConnectionFailed(_)),
            "{error}"
        );
        assert!(!may_have_arrived(&error), "{error}");
    }
}

/// Send an image when iLink's first reply to a message is unusable and later ones are fine.
///
/// Returns the result and the messages that iLink received.
async fn send_image(caption: Option<&str>) -> (Result<(), GatewayError>, Vec<Value>) {
    let server = MockServer::start().await;
    let accepted = ResponseTemplate::new(200)
        .insert_header("x-encrypted-param", "fixture")
        .set_body_json(json!({"upload_param": "fixture"}));
    let send_path = format!("/{EP_SEND_MESSAGE}");
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("fixture", "image/png"))
        .mount(&server)
        .await;
    Mock::given(path(send_path.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(accepted)
        .mount(&server)
        .await;

    let sent = adapter(&server.uri(), Some(server.uri()))
        .send_image_url("u1", IMAGE_URL, caption)
        .await;
    let requests = server.received_requests().await.unwrap();
    let messages = requests
        .iter()
        .filter(|request| request.url.path() == send_path)
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect();
    (sent, messages)
}

#[tokio::test]
async fn an_image_that_may_have_arrived_is_not_repeated_as_text() {
    let (sent, messages) = send_image(None).await;
    let error = sent.unwrap_err();
    assert!(may_have_arrived(&error), "{error}");
    assert_eq!(messages.len(), 1);
    assert!(messages[0]["msg"]["item_list"][0]["image_item"].is_object());
}

#[tokio::test]
async fn an_image_whose_caption_was_not_confirmed_falls_back_to_text() {
    let (sent, messages) = send_image(Some("Chart")).await;
    sent.unwrap();
    let texts: Vec<_> = messages
        .iter()
        .map(|message| &message["msg"]["item_list"][0]["text_item"]["text"])
        .collect();
    assert_eq!(
        texts,
        [&json!("Chart"), &json!(format!("Chart\n{IMAGE_URL}"))]
    );
}

#[test]
fn a_refused_caption_keeps_its_own_error() {
    let refused = GatewayError::ConnectionFailed("refused".into());
    assert_eq!(
        caption_error(refused).to_string(),
        "Connection failed: refused"
    );
}
