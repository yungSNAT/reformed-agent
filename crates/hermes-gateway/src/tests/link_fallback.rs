// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! What an adapter does once a remote image is uploaded and the message that shows it fails.

use hermes_core::traits::PlatformAdapter;
use serde_json::json;
use wiremock::matchers::{any, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::adapter::AdapterProxyConfig;
use crate::platforms::unconfirmed::may_have_arrived;

/// A public address, so that the URL checks pass. The mock server answers for it as a proxy.
const IMAGE_URL: &str = "http://93.184.216.34/chart.png";

/// Check that the link follows as text after a refused image, but not after an unanswered one.
///
/// The image's message goes to `message_path` and the text to `text_path`. `adapter` builds an
/// adapter for the address of a mock server and for the proxy settings that lead to it.
pub(crate) async fn check_link_fallback<A: PlatformAdapter>(
    message_path: &str,
    text_path: &str,
    adapter: impl Fn(String, AdapterProxyConfig) -> A,
) {
    for unanswered in [false, true] {
        let server = MockServer::start().await;
        let message = Mock::given(path(message_path));
        let message = if unanswered {
            message.respond_with_err(|_: &Request| std::io::Error::other("connection dropped"))
        } else {
            message.respond_with(ResponseTemplate::new(400))
        };
        message.up_to_n_times(1).mount(&server).await;
        Mock::given(path("/chart.png"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("fixture", "image/png"))
            .mount(&server)
            .await;
        // Accepts every token request, upload and later message, on all the platforms.
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "fixture",
                "file_info": "fixture",
                "file_infos": [{"id": "fixture"}],
                "id": "fixture",
                "media_id": "fixture",
            })))
            .mount(&server)
            .await;

        let proxy = AdapterProxyConfig {
            http_proxy: Some(server.uri()),
            socks_proxy: None,
        };
        let sent = adapter(server.uri(), proxy)
            .send_image_url("u1", IMAGE_URL, None)
            .await;
        let requests = server.received_requests().await.unwrap();
        let is_link = |request: &&Request| {
            request.url.path() == text_path
                && String::from_utf8_lossy(&request.body).contains(IMAGE_URL)
        };
        let links = requests.iter().filter(is_link).count();
        if unanswered {
            let error = sent.unwrap_err();
            assert!(may_have_arrived(&error), "{error}");
            assert_eq!(links, 0);
        } else {
            sent.unwrap();
            assert_eq!(links, 1);
        }
    }
}
