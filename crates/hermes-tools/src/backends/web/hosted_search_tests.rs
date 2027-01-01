// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The answers are trimmed from what each server was recorded sending.

use super::*;
use crate::backends::web::search_backend_from_env_or_fallback;
use serde_json::Value;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

const EXA_ANSWER: &str = "\
Note: No results matched the site restriction.

Title: Executors: a guide
URL: https://example.com/executors
Published: N/A
Author: N/A
Highlights:
## Runtimes

URL: https://example.com/not-the-link

---

More of the same page.

---

Title: of a section
Below the rule.

---

Title: Lesson 8
URL: https://docs.example.com/lesson-8
Published: 2025-10-02T00:00:00.000Z
Author: A. Writer
Highlights:
Tokio is the default.";

/// A server that answers every call with `text`, as a stream when `stream`.
async fn server(text: &str, stream: bool) -> MockServer {
    let server = MockServer::start().await;
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {"content": [{"type": "text", "text": text}]},
    });
    let reply = if stream {
        let event = format!("event: message\ndata: {body}\n\n");
        ResponseTemplate::new(200).set_body_raw(event, "text/event-stream")
    } else {
        ResponseTemplate::new(200).set_body_json(body)
    };
    Mock::given(method("POST"))
        .respond_with(reply)
        .mount(&server)
        .await;
    server
}

/// The tool each request called and the arguments it passed.
async fn calls(server: &MockServer) -> Vec<(Value, Value)> {
    let requests = server.received_requests().await.unwrap();
    requests
        .iter()
        .map(|request| {
            let body: Value = request.body_json().unwrap();
            let params = &body["params"];
            (params["name"].clone(), params["arguments"].clone())
        })
        .collect()
}

fn parsed(output: Result<String, ToolError>) -> Value {
    serde_json::from_str(&output.unwrap()).unwrap()
}

#[test]
fn exas_text_answer_is_read_result_by_result() {
    assert_eq!(
        exa_hits(EXA_ANSWER),
        [
            SearchHit {
                title: "Executors: a guide".into(),
                url: "https://example.com/executors".into(),
                description: "## Runtimes\n\nURL: https://example.com/not-the-link\n\n---\n\n\
                              More of the same page.\n\n---\n\n\
                              Title: of a section\nBelow the rule."
                    .into(),
                published: String::new(),
            },
            SearchHit {
                title: "Lesson 8".into(),
                url: "https://docs.example.com/lesson-8".into(),
                description: "Tokio is the default.".into(),
                published: "2025-10-02T00:00:00.000Z".into(),
            },
        ]
    );
    assert_eq!(exa_hits("Title: No link here\nHighlights:\nText"), []);
}

#[tokio::test]
async fn exa_is_asked_for_the_number_of_results_and_the_category() {
    let server = server(EXA_ANSWER, true).await;
    let exa = HostedExaSearch::with_url(&server.uri()).unwrap();
    let output = parsed(exa.search("async", 100, Some("news")).await);
    assert_eq!(output["provider"], "exa");
    assert_eq!(output["results"].as_array().unwrap().len(), 2);
    let output = parsed(exa.search("async", 1, None).await);
    assert_eq!(output["results"].as_array().unwrap().len(), 1);
    assert_eq!(
        calls(&server).await,
        [
            (
                json!("web_search_exa"),
                json!({"query": "async", "numResults": 20, "objective": "async (category: news)"}),
            ),
            (
                json!("web_search_exa"),
                json!({"query": "async", "numResults": 1, "objective": "async"}),
            ),
        ]
    );
}

#[tokio::test]
async fn exa_finding_nothing_is_told_from_an_answer_it_cannot_read() {
    for (text, expected) in [
        (
            "No search results found. Please try a different query.",
            Ok(json!([])),
        ),
        ("{\"results\": []}", Err("returned an unreadable answer")),
        ("", Err("returned an unreadable answer")),
    ] {
        let server = server(text, true).await;
        let exa = HostedExaSearch::with_url(&server.uri()).unwrap();
        match (exa.search("q", 5, None).await, expected) {
            (Ok(output), Ok(rows)) => assert_eq!(parsed(Ok(output))["results"], rows),
            (Err(err), Err(problem)) => assert!(err.to_string().ends_with(problem), "{err}"),
            (got, _) => panic!("{text:?} gave {got:?}"),
        }
    }
}

#[tokio::test]
async fn parallel_joins_excerpts_and_keeps_one_session() {
    let rows: Vec<Value> = (0..10)
        .map(|i| {
            json!({
                "url": format!("https://example.com/{i}"),
                "title": null,
                "publish_date": "2026-10-09",
                "excerpts": ["One.", "Two."],
            })
        })
        .collect();
    let server = server(
        &json!({"results": rows, "warnings": null}).to_string(),
        false,
    )
    .await;
    let parallel = HostedParallelSearch::with_url(&server.uri()).unwrap();
    let output = parsed(parallel.search("async", 4, Some("pdf")).await);
    assert_eq!(output["provider"], "parallel");
    let rows = output["results"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["title"], "");
    assert_eq!(rows[0]["description"], "One.\n…\nTwo.");
    assert_eq!(rows[0]["published"], "2026-10-09");
    parsed(parallel.search("again", 4, None).await);

    let calls = calls(&server).await;
    assert_eq!(calls[0].0, "web_search");
    assert_eq!(calls[0].1["objective"], "async (category: pdf)");
    assert_eq!(calls[0].1["search_queries"], json!(["async"]));
    assert_eq!(calls[0].1["session_id"].as_str().unwrap().len(), 32);
    assert_eq!(calls[0].1["session_id"], calls[1].1["session_id"]);
    let other = HostedParallelSearch::with_url(&server.uri()).unwrap();
    assert_ne!(other.session_id, parallel.session_id);
}

#[tokio::test]
async fn parallel_answering_in_another_shape_is_an_error() {
    for text in ["", "no json", "{}", "{\"results\": [1]}"] {
        let server = server(text, false).await;
        let parallel = HostedParallelSearch::with_url(&server.uri()).unwrap();
        let err = parallel.search("q", 5, None).await.unwrap_err().to_string();
        assert!(
            err.ends_with("Parallel search returned an unreadable answer"),
            "{text:?} gave {err}"
        );
    }
}

#[test]
fn a_long_query_fits_the_objective() {
    let long = "é".repeat(MAX_OBJECTIVE_CHARS + 1);
    assert_eq!(objective(&long, None).chars().count(), MAX_OBJECTIVE_CHARS);
}

const WEB_ENV: &[&str] = &[
    "EXA_API_KEY",
    "TAVILY_API_KEY",
    "PARALLEL_API_KEY",
    "FIRECRAWL_API_KEY",
    "FIRECRAWL_API_URL",
    "SEARXNG_BASE_URL",
    "SEARXNG_URL",
    "BRAVE_SEARCH_API_KEY",
    "KEENABLE_API_KEY",
    "HERMES_ENABLE_NOUS_MANAGED_TOOLS",
    "HERMES_WEB_BACKEND",
    "HERMES_WEB_SEARCH_BACKEND",
];

/// The real providers, behind a proxy that refuses every connection, so nothing leaves the machine.
#[test]
fn each_choice_without_a_key_reaches_its_provider() {
    let test = "each_choice_without_a_key_reaches_its_provider";
    if crate::test_env::run_isolated_test(module_path!(), test) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    for name in WEB_ENV.iter().chain(&crate::backends::vision::PROXY_ENV) {
        std::env::remove_var(name);
    }
    std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:0");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for (choice, asked) in [
        (None, &["Keenable", "Exa", "Parallel"][..]),
        (Some("keyless"), &["Keenable", "Exa", "Parallel"]),
        (Some("keenable"), &["Keenable"]),
        (Some("exa"), &["Exa"]),
        (Some("parallel"), &["Parallel"]),
    ] {
        match choice {
            Some(choice) => std::env::set_var("HERMES_WEB_SEARCH_BACKEND", choice),
            None => std::env::remove_var("HERMES_WEB_SEARCH_BACKEND"),
        }
        let backend = search_backend_from_env_or_fallback();
        let err = runtime.block_on(backend.search("rust", 1, None));
        let err = err.unwrap_err().to_string();
        let mut named: Vec<_> = ["Keenable", "Exa", "Parallel"]
            .into_iter()
            .filter_map(|name| Some((err.find(&format!("{name} search request failed"))?, name)))
            .collect();
        named.sort_unstable();
        let named: Vec<_> = named.into_iter().map(|(_, name)| name).collect();
        assert_eq!(named, asked, "{choice:?}: {err}");
    }
    std::env::set_var("HERMES_WEB_SEARCH_BACKEND", "parallel");
    std::env::set_var("PARALLEL_API_KEY", "parallel-key");
    let keyed = search_backend_from_env_or_fallback();
    let err = runtime.block_on(keyed.search("rust", 1, None)).unwrap_err();
    assert!(err.to_string().contains("Parallel request failed"), "{err}");
}
