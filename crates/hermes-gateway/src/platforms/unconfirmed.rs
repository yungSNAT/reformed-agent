// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Failed sends that may have reached the chat all the same.

use hermes_core::errors::GatewayError;

/// Ends the error for a message that was handed over but not confirmed.
const MAY_HAVE_ARRIVED: &str = "; the message may have been delivered";

/// Report whether a failed send may have reached the chat all the same.
///
/// Adapters say so with one of 2 wordings at the end of their error text, and only there does it
/// count: the text before can be the provider's. The kind of error proves nothing: some adapters
/// also return `ConnectionFailed` after connecting.
pub(crate) fn may_have_arrived(error: &GatewayError) -> bool {
    let text = error.to_string();
    text.ends_with(MAY_HAVE_ARRIVED) || ends_with_delivered_count(&text)
}

/// Report whether `text` ends as in `; 1 of 2 messages already delivered`.
fn ends_with_delivered_count(text: &str) -> bool {
    text.strip_suffix(" messages already delivered")
        .and_then(|text| text.rsplit_once("; "))
        .and_then(|(_, counts)| counts.split_once(" of "))
        .is_some_and(|(sent, total)| [sent, total].iter().all(|n| n.parse::<usize>().is_ok()))
}

/// Build the error for a message that was handed over but not confirmed.
pub(super) fn unconfirmed_send(reason: &str) -> GatewayError {
    GatewayError::SendFailed(format!("{reason}{MAY_HAVE_ARRIVED}"))
}

/// Report whether a request failed before the platform could act on it.
///
/// A redirect to another host is not followed, so nothing arrived.
#[cfg(any(
    test,
    feature = "bluebubbles",
    feature = "mattermost",
    feature = "qqbot",
    feature = "signal",
    feature = "wecom",
    feature = "wecom-callback",
    feature = "weixin",
))]
pub(super) fn never_arrived(error: &reqwest::Error) -> bool {
    error.is_connect() || error.is_builder() || error.is_redirect()
}

/// Describe a message request that got no usable reply, and say if the message may have arrived.
#[cfg(any(
    test,
    feature = "bluebubbles",
    feature = "mattermost",
    feature = "qqbot",
    feature = "signal",
    feature = "wecom",
    feature = "wecom-callback",
))]
pub(super) fn describe_lost_reply(label: &str, error: reqwest::Error) -> String {
    let outcome = if never_arrived(&error) {
        ""
    } else {
        MAY_HAVE_ARRIVED
    };
    // The address can hold a password or an access token.
    format!("{label}: {}{outcome}", error.without_url())
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::*;
    use crate::adapter::{build, BasePlatformAdapter};

    #[test]
    fn a_refusal_in_similar_words_did_not_arrive() {
        for (reason, arrived) in [
            ("550 Rejected content: already delivered", false),
            ("550 It may have been delivered", false),
            ("550 Duplicate; messages already delivered", false),
            ("550 Duplicate; all of 2 messages already delivered", false),
            ("HTTP 502; 1 of 2 messages already delivered</p>", false),
            ("HTTP 502; the message may have been delivered</p>", false),
            ("timed out; 1 of 2 messages already delivered", true),
            ("timed out; the message may have been delivered", true),
        ] {
            let error = GatewayError::SendFailed(reason.into());
            assert_eq!(may_have_arrived(&error), arrived, "{error}");
        }
    }

    #[tokio::test]
    async fn only_a_request_that_reached_the_platform_may_have_arrived() {
        let server = MockServer::start().await;
        Mock::given(path("/moved"))
            .respond_with(
                ResponseTemplate::new(302).insert_header("Location", "http://other.invalid/"),
            )
            .mount(&server)
            .await;
        Mock::given(path("/lost"))
            .respond_with_err(|_: &Request| std::io::Error::other("connection dropped"))
            .mount(&server)
            .await;
        let builder = BasePlatformAdapter::new("fixture").proxied_client_builder();
        let client = build(builder.unwrap().no_proxy()).unwrap();
        for (url, arrived) in [
            ("not a URL".to_string(), false),
            ("http://127.0.0.1:1/?password=fixture".to_string(), false),
            (format!("{}/moved?password=fixture", server.uri()), false),
            (format!("{}/lost?password=fixture", server.uri()), true),
        ] {
            let error = client.post(&url).send().await.unwrap_err();
            let text = describe_lost_reply("Fixture send failed", error);
            assert!(text.starts_with("Fixture send failed: "), "{text}");
            assert_eq!(text.ends_with(MAY_HAVE_ARRIVED), arrived, "{url}: {text}");
            assert!(!text.contains("password"), "{text}");
        }
    }
}
