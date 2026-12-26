// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use std::time::Duration;

use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::memory::memory_panel_with_builder;

fn url_with_userinfo(scheme: &str, user: &str, pass: &str, rest: &str) -> String {
    [scheme, "://", user, ":", pass, "@", rest].concat()
}

fn secret_origin_url() -> String {
    url_with_userinfo(
        "https",
        "acct",
        "sample",
        "hook.example.com:8443/hooks/secret-token?key=xyz#frag",
    )
}

fn assert_no_secret_fragments(haystack: &str, secrets: &[&str]) {
    for (index, secret) in secrets.iter().enumerate() {
        assert!(!haystack.contains(secret), "secret fragment {index} leaked");
    }
}

#[tokio::test]
async fn memory_panel_skipped_redacts_credentials_paths_queries_and_ipv6() {
    let secret_url = secret_origin_url();
    let panel = memory_panel_with_builder(&secret_url, false, reqwest::Client::builder()).await;
    assert_eq!(
        panel["contextlattice_url"],
        "https://hook.example.com:8443/<redacted>"
    );
    assert_eq!(
        panel["health_url"],
        "https://hook.example.com:8443/<redacted>/health"
    );
    assert_eq!(panel["status"], "skipped");
    assert_no_secret_fragments(
        &panel.to_string(),
        &["acct:sample", "secret-token", "key=xyz", "#frag", "/hooks/"],
    );

    let ipv6 = memory_panel_with_builder(
        "http://[::1]:8080/secret?tok=1",
        false,
        reqwest::Client::builder(),
    )
    .await;
    assert_eq!(ipv6["contextlattice_url"], "http://[::1]:8080/<redacted>");
    assert_eq!(ipv6["health_url"], "http://[::1]:8080/<redacted>/health");
    assert_no_secret_fragments(&ipv6.to_string(), &["secret", "tok=1"]);

    let invalid = memory_panel_with_builder(
        "not-a-url/secret-token?key=xyz",
        false,
        reqwest::Client::builder(),
    )
    .await;
    assert_eq!(invalid["contextlattice_url"], "<invalid-url>");
    assert_eq!(invalid["health_url"], "<invalid-url>/health");
    assert_no_secret_fragments(&invalid.to_string(), &["secret-token", "key=xyz"]);
}

#[tokio::test]
async fn memory_panel_http_errors_strip_url_credentials_path_and_query() {
    let reserved = tokio::net::TcpSocket::new_v4().expect("socket");
    reserved
        .bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
        .expect("bind");
    let port = reserved.local_addr().expect("addr").port();
    // macOS drops, not refuses, a connection to a port that is not listening.
    #[cfg(target_os = "macos")]
    drop(reserved);

    let url = url_with_userinfo(
        "http",
        "acct",
        "sample",
        &format!("127.0.0.1:{port}/hooks/secret-token?key=xyz#frag"),
    );
    let builder = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(Duration::from_millis(200))
        .timeout(Duration::from_millis(200));
    let panel = memory_panel_with_builder(&url, true, builder).await;
    assert_eq!(panel["probe"], "WARN");
    assert_eq!(panel["status"], "warn");
    assert_eq!(
        panel["contextlattice_url"],
        format!("http://127.0.0.1:{port}/<redacted>")
    );
    assert_eq!(
        panel["health_url"],
        format!("http://127.0.0.1:{port}/<redacted>/health")
    );
    let err = panel["error"].as_str().expect("error string");
    assert!(!err.is_empty());
    assert!(!err.contains("http://"), "error leaked URL: {err}");
    assert_no_secret_fragments(
        &panel.to_string(),
        &["acct:sample", "secret-token", "key=xyz", "#frag", "/hooks/"],
    );

    let invalid = memory_panel_with_builder(
        "not-a-url/secret-token?key=xyz",
        true,
        reqwest::Client::builder().no_proxy(),
    )
    .await;
    assert_eq!(invalid["contextlattice_url"], "<invalid-url>");
    assert_eq!(invalid["health_url"], "<invalid-url>/health");
    assert_eq!(invalid["status"], "warn");
    assert_no_secret_fragments(&invalid.to_string(), &["secret-token", "key=xyz"]);
}

#[tokio::test]
async fn memory_panel_probe_responses_and_client_build_error_redact_urls() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/tenant/secret-token/health"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&server)
        .await;

    let port = server.address().port();
    let url = url_with_userinfo(
        "http",
        "acct",
        "sample",
        &format!("127.0.0.1:{port}/tenant/secret-token"),
    );
    let panel = memory_panel_with_builder(&url, true, reqwest::Client::builder().no_proxy()).await;
    assert_eq!(panel["probe"], "PASS");
    assert_eq!(panel["status"], "pass");
    assert_eq!(panel["http_status"], 200);
    assert_eq!(
        panel["contextlattice_url"],
        format!("http://127.0.0.1:{port}/<redacted>")
    );
    assert_eq!(
        panel["health_url"],
        format!("http://127.0.0.1:{port}/<redacted>/health")
    );
    assert_no_secret_fragments(
        &panel.to_string(),
        &["acct:sample", "tenant", "secret-token"],
    );
    server.verify().await;

    let build_err =
        memory_panel_with_builder(&url, true, reqwest::Client::builder().user_agent("\n")).await;
    assert_eq!(build_err["probe"], "WARN");
    assert_eq!(build_err["status"], "warn");
    assert!(build_err["error"]
        .as_str()
        .is_some_and(|e| e.starts_with("client build failed:")));
    assert_no_secret_fragments(
        &build_err.to_string(),
        &["acct:sample", "tenant", "secret-token"],
    );
}
