// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

use super::*;
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn http_errors_report_status_and_hint_without_upstream_body() {
    let server = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(401).set_body_string("upstream-secret-body"))
        .mount(&server)
        .await;
    let root = server.uri();
    let key = || "test-key".to_string();
    let page = "https://docs.example.com/page";
    let results = [
        (
            "Exa",
            ExaSearchBackend::with_base_url(key(), root.clone())
                .search("q", 1, None)
                .await,
        ),
        (
            "Exa extract",
            ExaExtractBackend::with_base_url(key(), root.clone())
                .extract(page, false)
                .await,
        ),
        (
            "Tavily",
            TavilySearchBackend::new(key(), root.clone())
                .search("q", 1, None)
                .await,
        ),
        (
            "Tavily extract",
            TavilyExtractBackend::new(key(), root.clone())
                .extract(page, false)
                .await,
        ),
        (
            "Tavily crawl",
            TavilyCrawlBackend::new(key(), root.clone())
                .crawl(page, None, "basic", 1)
                .await,
        ),
        (
            "SearXNG",
            SearxngSearchBackend::new(root.clone())
                .search("q", 1, None)
                .await,
        ),
        (
            "Brave Search",
            BraveFreeSearchBackend::new(key(), root.clone())
                .search("q", 1, None)
                .await,
        ),
        (
            "DuckDuckGo",
            DuckDuckGoSearchBackend::new(root.clone())
                .search("q", 1, None)
                .await,
        ),
    ];
    for (backend, result) in results {
        assert_eq!(
            result.unwrap_err().to_string(),
            format!("Tool execution failed: {backend} API error (HTTP 401): check the API key")
        );
    }
}
