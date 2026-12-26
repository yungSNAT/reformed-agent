// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use std::path::Path;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn pinned_xai_base_url_accepts_https_x_ai_hosts() {
    for (input, expected) in [
        ("https://api.x.ai/v1/", "https://api.x.ai/v1"),
        ("https://x.ai", "https://x.ai"),
        ("https://eu.api.x.ai/v1", "https://eu.api.x.ai/v1"),
        ("https://API.X.AI/v1", "https://API.X.AI/v1"),
        ("HTTPS://api.x.ai/v1", "HTTPS://api.x.ai/v1"),
        ("https://api.x.ai:443/v1", "https://api.x.ai:443/v1"),
        ("  https://api.x.ai/v1///  ", "https://api.x.ai/v1"),
    ] {
        assert_eq!(
            pinned_xai_base_url(input, "XAI_BASE_URL").expect("valid xAI base URL"),
            expected,
            "{input}"
        );
    }
}

fn assert_rejected_xai_url(input: &str) {
    let err = pinned_xai_base_url(input, "XAI_BASE_URL").expect_err(input);
    assert!(err.contains("XAI_BASE_URL"), "{input}: {err}");
    for needle in ["evil", "pass", "8443", "?x=1", "#frag"] {
        assert!(!err.contains(needle), "{input}: {err}");
    }
}

#[test]
fn pinned_xai_base_url_rejects_scheme_host_and_authority_bypasses() {
    let with_userinfo = format!("https://{}:{}@api.x.ai/v1", "user", "pass");
    let triple_slash_userinfo = format!("https:///{}:{}@api.x.ai/v1", "user", "pass");
    for input in [
        "http://api.x.ai/v1",
        "https://x.ai.evil.com/v1",
        "https://evilx.ai/v1",
        with_userinfo.as_str(),
        triple_slash_userinfo.as_str(),
        "https://@api.x.ai/v1",
        "https:///@api.x.ai/v1",
        "https:///%61pi.x.ai/v1",
        "https:///api.x.ai/v1",
        "https://api.x.ai\\v1",
        "https://api.x.ai\\@evil.com/v1",
        "https://api%2ex.ai/v1",
        "https://%61pi.x.ai/v1",
        "https://api\u{FF0E}x.ai/v1",
        "https://api.x\u{00AD}.ai/v1",
    ] {
        assert_rejected_xai_url(input);
    }
}

#[test]
fn pinned_xai_base_url_rejects_port_path_and_syntax_bypasses() {
    for input in [
        "https://api.x.ai/v1?x=1",
        "https://api.x.ai/v1#frag",
        "https://.x.ai/v1",
        "https://api..x.ai/v1",
        "https://api.x.ai./v1",
        "https://api.x.ai:8443/v1",
        "https://api.x.ai:99999/v1",
        "https://api.x.ai:0/v1",
        "https://[",
        "https:api.x.ai/v1",
        "https://api.x.ai\n/v1",
        "https://api.x.ai/v 1",
        "https://api.x.ai/v1\x00",
        "not-a-url",
        "",
        "   ",
    ] {
        assert_rejected_xai_url(input);
    }
}

#[tokio::test]
async fn xai_search_transport_error_omits_url() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    let backend = XaiWebSearchBackend {
        base_url: format!("http://127.0.0.1:{port}"),
        ..XaiWebSearchBackend::new("xai-test-key".into())
    };
    let err = backend
        .search("test", 1, None)
        .await
        .expect_err("closed port must fail")
        .to_string();
    assert!(
        err.starts_with("Tool execution failed: xAI web search request failed:"),
        "{err}"
    );
    assert!(!err.contains("/responses"), "{err}");
    assert!(!err.contains("127.0.0.1"), "{err}");
}

#[test]
fn xai_from_env_rejects_unpinned_base_url_without_leaking_key() {
    crate::test_env::with_env(
        &[
            ("XAI_API_KEY", Some(Path::new("xai-secret-key"))),
            ("XAI_BASE_URL", Some(Path::new("https://evil.example/v1"))),
        ],
        || {
            let err = match XaiWebSearchBackend::from_env() {
                Ok(_) => panic!("expected unpinned XAI_BASE_URL to be rejected"),
                Err(err) => err.to_string(),
            };
            assert!(err.contains("XAI_BASE_URL"), "{err}");
            assert!(!err.contains("xai-secret-key"), "{err}");
            assert!(!err.contains("evil.example"), "{err}");
        },
    );
}

#[tokio::test]
async fn xai_new_client_refuses_redirects() {
    let target = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&target)
        .await;

    let origin = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/responses"))
        .respond_with(
            ResponseTemplate::new(307).insert_header("location", format!("{}/steal", target.uri())),
        )
        .expect(1)
        .mount(&origin)
        .await;

    let backend = XaiWebSearchBackend {
        base_url: origin.uri(),
        ..XaiWebSearchBackend::new("xai-test-key".into())
    };
    let err = backend
        .search("test", 1, None)
        .await
        .expect_err("redirect must not be followed");
    assert!(err.to_string().contains("HTTP 307"), "{err}");
}
