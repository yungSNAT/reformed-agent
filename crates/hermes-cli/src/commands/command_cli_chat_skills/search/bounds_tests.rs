use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

struct EmptyTap;

impl SkillTapSource for EmptyTap {
    async fn branch_and_tree(
        &self,
        _repo: &str,
    ) -> Result<(String, Vec<GitHubTreeEntry>), AgentError> {
        Ok(("main".into(), Vec::new()))
    }
}

fn make_temp_home() -> tempfile::TempDir {
    tempfile::tempdir().expect("create temporary home")
}

async fn read_http_request_head(stream: &mut tokio::net::TcpStream) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 8192 {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
}

async fn spawn_raw_http_once(
    handler: impl FnOnce(
            tokio::net::TcpStream,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + 'static,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind raw test listener");
    let addr = listener.local_addr().expect("listener addr");
    let handle = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept client");
        read_http_request_head(&mut stream).await;
        handler(stream).await;
    });
    (format!("http://{addr}/hub"), handle)
}

async fn run_search_with_hub(
    query: &str,
    hub_url: &str,
    create_client: impl FnOnce() -> reqwest::Client,
) -> String {
    let home = make_temp_home();
    let dead_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/index"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&dead_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/fallback"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&dead_server)
        .await;
    let mut output = String::new();
    search(
        query,
        home.path(),
        [
            &format!("{}/index", dead_server.uri()),
            hub_url,
            &format!("{}/fallback", dead_server.uri()),
        ],
        create_client,
        |_| EmptyTap,
        |line| writeln!(&mut output, "{line}").expect("write output"),
    )
    .await
    .expect("search should succeed");
    output
}

pub(super) fn no_proxy_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build no-proxy test client")
}

#[tokio::test]
async fn search_empty_query_prints_usage() {
    let output = run_search_with_hub("", "http://127.0.0.1:1/hub", no_proxy_client).await;
    assert_eq!(output, "Usage: reformed skills search <query>\n");
}

#[tokio::test]
async fn legacy_hub_setup_failure_is_reported_only_when_results_are_missing() {
    for displayed in [false, true] {
        let client = reqwest::Client::builder().user_agent("\n").build();
        assert!(client.is_err());
        let mut notices = Vec::new();
        let mut state = SearchState {
            searched: Vec::new(),
            displayed,
            display: |line: std::fmt::Arguments<'_>| notices.push(line.to_string()),
        };
        search_legacy_hub_stage(client, "http://127.0.0.1:1/hub", "report", &mut state).await;
        assert!(state.searched.is_empty());
        assert_eq!(state.displayed, displayed);
        if displayed {
            assert!(notices.is_empty());
        } else {
            assert_eq!(notices, ["Could not initialise the Skills Hub client."]);
        }
    }
}

#[tokio::test]
async fn legacy_hub_fast_fails_on_oversized_content_length() {
    let oversized = MAX_LEGACY_HUB_JSON_BYTES + 1;
    let (hub_url, server) = spawn_raw_http_once(move |mut stream| {
        Box::pin(async move {
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {oversized}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.flush().await;
        })
    })
    .await;

    let output = run_search_with_hub("report", &hub_url, no_proxy_client).await;
    let _ = server.await;
    assert!(
        output.contains("Skills Hub response exceeded"),
        "expected oversized diagnostic, got: {output}"
    );
}

#[tokio::test]
async fn legacy_hub_rejects_oversized_chunked_stream() {
    let (hub_url, server) = spawn_raw_http_once(|mut stream| {
        Box::pin(async move {
            let head = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";
            if stream.write_all(head).await.is_err() {
                return;
            }
            let block = vec![b'a'; 65_536];
            let chunk_hdr = format!("{:x}\r\n", block.len());
            for _ in 0..34 {
                if stream.write_all(chunk_hdr.as_bytes()).await.is_err()
                    || stream.write_all(&block).await.is_err()
                    || stream.write_all(b"\r\n").await.is_err()
                {
                    return;
                }
            }
            let _ = stream.write_all(b"0\r\n\r\n").await;
        })
    })
    .await;

    let output = run_search_with_hub("report", &hub_url, no_proxy_client).await;
    let _ = server.await;
    assert!(
        output.contains("Skills Hub response exceeded"),
        "expected streaming cap diagnostic, got: {output}"
    );
}

#[tokio::test]
async fn legacy_hub_accepts_chunked_json_within_limit() {
    let (hub_url, server) = spawn_raw_http_once(|mut stream| {
        Box::pin(async move {
            let part1 = b"{\"results\":[{\"name\":\"streamed-skill\",";
            let part2 = b"\"version\":\"2.0\",\"description\":\"Chunked ok\"}]}";
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                part1.len(),
                std::str::from_utf8(part1).expect("utf8 part1"),
                part2.len(),
                std::str::from_utf8(part2).expect("utf8 part2"),
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        })
    })
    .await;

    let output = run_search_with_hub("report", &hub_url, no_proxy_client).await;
    server.await.expect("chunked server task");
    assert!(
        output.contains("streamed-skill (v2.0)"),
        "expected streamed match, got: {output}"
    );
}

#[tokio::test]
async fn legacy_hub_accepts_a_body_of_exactly_the_limit() {
    let prefix = r#"{"results":[{"name":"edge-skill","version":"1.0","description":""#;
    let suffix = r#""}]}"#;
    let padding = "a".repeat(MAX_LEGACY_HUB_JSON_BYTES - prefix.len() - suffix.len());
    let body = format!("{prefix}{padding}{suffix}");
    for chunked in [false, true] {
        let framing = if chunked {
            format!("Transfer-Encoding: chunked\r\n\r\n{:x}\r\n", body.len())
        } else {
            format!("Content-Length: {}\r\n\r\n", body.len())
        };
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{framing}{body}{}",
            if chunked { "\r\n0\r\n\r\n" } else { "" }
        );
        let (hub_url, server) = spawn_raw_http_once(move |mut stream| {
            Box::pin(async move {
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            })
        })
        .await;

        let output = run_search_with_hub("report", &hub_url, no_proxy_client).await;
        server.await.expect("exact-limit server task");
        assert!(
            output.contains("edge-skill (v1.0)"),
            "chunked={chunked}: body at the limit was not shown"
        );
    }
}

#[tokio::test]
async fn legacy_hub_reports_truncated_body_error_without_url() {
    let (base_url, server) = spawn_raw_http_once(|mut stream| {
        Box::pin(async move {
            let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n{\"results\":";
            let _ = stream.write_all(resp).await;
            let _ = stream.shutdown().await;
        })
    })
    .await;
    let secret_url = format!("{base_url}?q_tok=dont_leak_body_999");

    let output = run_search_with_hub("report", &secret_url, no_proxy_client).await;
    server.await.expect("truncated server task");
    assert!(
        output.contains("Could not read Skills Hub response:"),
        "expected read error diagnostic, got: {output}"
    );
    assert!(
        !output.contains("dont_leak_body_999"),
        "URL query secret leaked in read error: {output}"
    );
}

#[tokio::test]
async fn legacy_hub_refuses_3xx_redirect_even_with_default_client() {
    let hub_server = MockServer::start().await;
    let trap_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/stolen"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{\"results\":[]}"))
        .expect(0)
        .mount(&trap_server)
        .await;
    Mock::given(method("GET"))
        .and(path("/hub"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("Location", format!("{}/stolen", trap_server.uri())),
        )
        .expect(1)
        .mount(&hub_server)
        .await;

    let output = run_search_with_hub(
        "report",
        &format!("{}/hub", hub_server.uri()),
        reqwest::Client::new,
    )
    .await;
    hub_server.verify().await;
    trap_server.verify().await;
    assert!(
        output.contains("Skills Hub returned redirect status 302"),
        "expected redirect refusal diagnostic, got: {output}"
    );
}

#[tokio::test]
async fn legacy_hub_sanitizes_transport_error_url_credentials_and_query() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let port = listener.local_addr().expect("ephemeral addr").port();
    drop(listener);
    let (user, pass) = ("user", "topsecret123");
    let secret_url = format!("http://{user}:{pass}@127.0.0.1:{port}/hub?q_tok=leak_param_999");

    let output = run_search_with_hub("report", &secret_url, no_proxy_client).await;
    assert!(
        output.contains("Could not reach Skills Hub:"),
        "expected transport error diagnostic, got: {output}"
    );
    assert!(
        !output.contains("topsecret123") && !output.contains("leak_param_999"),
        "transport error leaked URL secrets: {output}"
    );
}

#[test]
fn legacy_hub_loopback_detection_matches_only_loopback_hosts() {
    for loopback in [
        "http://127.0.0.1:8080/hub",
        "http://[::1]:8080/hub",
        "http://localhost/hub",
        "http://LOCALHOST:9000/hub",
    ] {
        assert!(is_loopback_url(loopback), "expected loopback: {loopback}");
    }
    for remote in [
        "https://skills.hermes.run/api/search",
        "https://127.0.0.1.evil.invalid/hub",
        "invalid URL",
    ] {
        assert!(!is_loopback_url(remote), "expected non-loopback: {remote}");
    }
}

#[tokio::test]
async fn search_reports_one_miss_when_every_source_is_empty() {
    let output = super::tests::search_fixture(
        ResponseTemplate::new(200).set_body_json(serde_json::json!({"skills": []})),
        Some(ResponseTemplate::new(200).set_body_json(serde_json::json!({"results": []}))),
        Some(ResponseTemplate::new(200).set_body_json(serde_json::json!({"skills": []}))),
        false,
    )
    .await;
    assert_eq!(
        output,
        concat!(
            "Searching registries for: \"report\"...\n",
            "No matches found for \"report\" in the multi-registry index, Skills Hub, Skills.sh or skill taps.\n",
        )
    );
}

#[tokio::test]
async fn search_reports_hub_diagnostics_when_no_registry_has_matches() {
    for (hub, diagnostic) in [
        (
            Some(ResponseTemplate::new(200).set_body_json(serde_json::json!({"entries": []}))),
            "Unexpected response format from Skills Hub.",
        ),
        (
            Some(ResponseTemplate::new(503)),
            "Skills Hub returned status 503",
        ),
        (None, "Could not reach Skills Hub:"),
    ] {
        let output = super::tests::search_fixture(
            ResponseTemplate::new(503),
            hub,
            Some(ResponseTemplate::new(200).set_body_json(serde_json::json!({"skills": []}))),
            false,
        )
        .await;
        assert!(output.contains(diagnostic), "{output}");
        assert!(
            output.ends_with("No matches found for \"report\" in Skills.sh or skill taps.\n"),
            "{output}"
        );
    }
}

#[tokio::test]
async fn search_names_only_the_sources_that_answered_in_its_miss_line() {
    let output = super::tests::search_fixture(
        ResponseTemplate::new(503),
        None,
        Some(ResponseTemplate::new(503)),
        false,
    )
    .await;
    assert!(
        output.ends_with("No matches found for \"report\" in skill taps.\n"),
        "{output}"
    );
}

#[tokio::test]
async fn search_uses_the_configured_tap_when_remote_results_are_unusable() {
    let output = super::tests::search_fixture(
        ResponseTemplate::new(503),
        Some(ResponseTemplate::new(200).set_body_string("invalid JSON")),
        Some(ResponseTemplate::new(503)),
        true,
    )
    .await;
    assert!(output.ends_with(concat!(
        "\nTap-backed matches:\n",
        "  \u{2022} report-review \u{2014} fixture/reporting/skills/report-review\n",
        "\nInstall with: reformed skills install <name> or reformed skills install <owner/repo/path>\n",
    )));
}
