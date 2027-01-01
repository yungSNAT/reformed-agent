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
    let exa = HostedExaSearch::with_url(&server.uri());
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
        let exa = HostedExaSearch::with_url(&server.uri());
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
    let parallel = HostedParallelSearch::with_url(&server.uri());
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
    let other = HostedParallelSearch::with_url(&server.uri());
    assert_ne!(other.session_id, parallel.session_id);
}

#[tokio::test]
async fn parallel_answering_in_another_shape_is_an_error() {
    for text in ["", "no json", "{}", "{\"results\": [1]}"] {
        let server = server(text, false).await;
        let parallel = HostedParallelSearch::with_url(&server.uri());
        let err = parallel.search("q", 5, None).await.unwrap_err().to_string();
        assert!(
            err.ends_with("Parallel search returned an unreadable answer"),
            "{text:?} gave {err}"
        );
    }
}

const WEB_ENV: &[&str] = &[
    "NO_PROXY",
    "no_proxy",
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

/// Reads which hosts each choice asks for from a proxy that refuses them all, so that nothing leaves
/// the machine.
#[test]
fn each_choice_without_a_key_reaches_only_its_own_hosts() {
    let test = "each_choice_without_a_key_reaches_only_its_own_hosts";
    if crate::test_env::run_isolated_test(module_path!(), test) {
        return;
    }
    let home = tempfile::tempdir().unwrap();
    std::env::set_var("HERMES_HOME", home.path());
    let proxy_env = crate::backends::vision::PROXY_ENV;
    for name in WEB_ENV.iter().chain(&proxy_env) {
        std::env::remove_var(name);
    }
    let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = proxy.local_addr().unwrap();
    std::env::set_var("HTTPS_PROXY", format!("http://{address}"));
    let (ask, asked) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in proxy.incoming() {
            let mut stream = stream.unwrap();
            let mut request = [0; 1024];
            let read = stream.read(&mut request).unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            let host = request.split_whitespace().nth(1).unwrap();
            ask.send(host.to_owned()).unwrap();
            let refusal = b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n";
            stream.write_all(refusal).unwrap();
        }
    });
    let chain = [
        "api.keenable.ai:443",
        "mcp.exa.ai:443",
        "search.parallel.ai:443",
    ];
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let none: &[(&str, &str)] = &[];
    for (settings, hosts) in [
        (none, &chain[..]),
        (
            &[
                ("HERMES_WEB_SEARCH_BACKEND", "keyless"),
                ("EXA_API_KEY", "exa-key"),
            ],
            &chain,
        ),
        (&[("HERMES_WEB_SEARCH_BACKEND", "keenable")], &chain[..1]),
        (&[("HERMES_WEB_SEARCH_BACKEND", "exa")], &chain[1..2]),
        (&[("HERMES_WEB_BACKEND", "parallel")], &chain[2..]),
        (
            &[("PARALLEL_API_KEY", "parallel-key")],
            &["api.parallel.ai:443"],
        ),
    ] {
        for (name, value) in settings {
            std::env::set_var(name, value);
        }
        let backend = search_backend_from_env_or_fallback();
        let err = runtime.block_on(backend.search("rust", 1, None));
        assert!(err.is_err(), "{settings:?}");
        for (name, _) in settings {
            std::env::remove_var(name);
        }
        let asked: Vec<_> = asked.try_iter().collect();
        assert_eq!(asked, hosts, "{settings:?}");
    }
}
