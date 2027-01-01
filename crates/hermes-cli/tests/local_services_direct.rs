// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A request to a service on this computer never goes to the proxy the environment names; every
//! other request still does. Only child processes get the proxy variables.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use serde_json::json;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[path = "support/isolated_hermes.rs"]
mod support;
use support::isolated_hermes;

const PLAIN_CLIENT_TEST: &str = "plain_clients_reach_this_computer_directly_and_others_by_proxy";
/// The local service's port, set only in the child of [`PLAIN_CLIENT_TEST`].
const SERVICE_PORT: &str = "HERMES_LOCAL_SERVICE_TEST_PORT";

/// An address elsewhere given as a number. It is kept for documentation (RFC 5737), so nothing
/// answers there and only the proxy can.
const NUMERIC: &str = "http://192.0.2.1/numeric";

/// The URL of each request a mock server received.
async fn urls(server: &MockServer) -> Vec<String> {
    let requests = server.received_requests().await.expect("recorded requests");
    requests.iter().map(|r| r.url.to_string()).collect()
}

#[tokio::test]
async fn plain_clients_reach_this_computer_directly_and_others_by_proxy() {
    if let Ok(port) = std::env::var(SERVICE_PORT) {
        request_each_address(port.parse().unwrap()).await;
        return;
    }
    for line in ["", "NO_PROXY=example.com\n"] {
        let elsewhere = [
            "http://far.invalid/first",
            NUMERIC,
            "http://far.invalid/second-hop",
        ];
        run_plain_clients(line, &elsewhere).await;
    }
    // The person asked for no proxy, so nothing goes there.
    run_plain_clients("NO_PROXY=*\n", &[]).await;
}

/// Runs [`PLAIN_CLIENT_TEST`] in a child whose `.env` names the proxy and adds `line`, and checks
/// what the proxy got.
async fn run_plain_clients(line: &str, expected: &[&str]) {
    let trap = MockServer::start().await;
    let service = MockServer::start().await;
    Mock::given(path("/away"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", "http://far.invalid/second-hop"),
        )
        .mount(&service)
        .await;
    Mock::given(path("/here"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&service)
        .await;

    let home = tempfile::tempdir().unwrap();
    // The proxy comes from the file, so the list must be extended after the file is loaded.
    std::fs::write(
        home.path().join(".env"),
        format!("HTTP_PROXY={}\n{line}", trap.uri()),
    )
    .unwrap();
    let mut child = tokio::process::Command::new(std::env::current_exe().unwrap()); // nosemgrep: rust.lang.security.current-exe.current-exe
    child
        .args(["--exact", PLAIN_CLIENT_TEST, "--color", "never"])
        .env(SERVICE_PORT, service.address().port().to_string())
        .env("HERMES_HOME", home.path())
        // Hermes also reads the `.env` in the current folder.
        .current_dir(home.path())
        .env("HERMES_MANAGED_DIR", home.path().join("managed"))
        .kill_on_drop(true);
    for name in [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
        // With this set, reqwest uses no proxy at all.
        "REQUEST_METHOD",
    ] {
        child.env_remove(name);
    }
    let output = tokio::time::timeout(Duration::from_secs(60), child.output())
        .await
        .expect("the child finishes")
        .expect("run the child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(urls(&trap).await, expected, "{line}");
}

async fn request_each_address(port: u16) {
    hermes_config::loader::load_dotenv();
    let service = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        // Some systems ask a DNS server for these names.
        .resolve("service.localhost", service)
        .resolve("localhost.", service)
        .build()
        .unwrap();
    for host in ["127.0.0.1", "localhost", "localhost.", "service.localhost"] {
        let url = format!("http://{host}:{port}/here");
        let response = client.get(&url).send().await.expect(&url);
        assert_eq!(response.status(), 200, "{url}");
    }
    // The service may not answer on these, but the proxy must not get them.
    for host in [
        "127.0.0.2",
        "0.0.0.0",
        "[::1]",
        "[::]",
        "[::ffff:127.0.0.1]",
        "[::ffff:0.0.0.0]",
    ] {
        let _ = client
            .get(format!("http://{host}:{port}/here"))
            .send()
            .await;
    }
    if std::env::var("HTTP_PROXY").is_err() {
        let _ = client.get(NUMERIC).send().await;
        return;
    }
    for url in [
        "http://far.invalid/first".to_string(),
        NUMERIC.to_string(),
        format!("http://127.0.0.1:{port}/away"),
    ] {
        // The trap has no page to give, so an answer of 404 shows it was asked.
        let response = client.get(&url).send().await.expect(&url);
        assert_eq!(response.status(), 404, "{url}");
    }
}

fn reply(message: serde_json::Value, finish_reason: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "id": "chatcmpl-local-services",
        "object": "chat.completion",
        "created": 0,
        "model": "deterministic",
        "choices": [{"index": 0, "message": message, "finish_reason": finish_reason}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    }))
}

fn final_reply() -> ResponseTemplate {
    reply(
        json!({"role": "assistant", "content": "under the willow bridge"}),
        "stop",
    )
}

/// Runs `reformed <args> --oneshot` in `sandbox` with the model at `model_url` and every proxy
/// variable naming `trap`, and checks that it prints the final reply.
async fn oneshot(
    sandbox: &std::path::Path,
    model_url: &str,
    trap: &MockServer,
    env: &[(&str, String)],
    args: &[&str],
) {
    let home = sandbox.join("hermes");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("config.yaml"),
        format!(
            "model: local-test:deterministic\nllm_providers:\n  local-test:\n    base_url: {model_url}\n    api_key: test-key\n    discover_models: false\n    models:\n      deterministic: {{}}\nstreaming:\n  enabled: false\n"
        ),
    )
    .unwrap();
    let mut command = isolated_hermes(sandbox);
    for name in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        command.env(name, trap.uri());
    }
    command
        .envs(env.iter().map(|(name, value)| (name, value)))
        .args(args)
        .args(["--oneshot", "where did the heron nest"]);
    let output = tokio::time::timeout(Duration::from_secs(60), command.output())
        .await
        .expect("the one-shot chat finishes")
        .expect("run the one-shot chat");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("under the willow bridge"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The proxy may be asked for hosts elsewhere, such as a model catalogue, but not for this computer.
async fn assert_no_local_request(trap: &MockServer) {
    let trapped = urls(trap).await;
    assert!(
        !trapped.iter().any(|url| url.contains("127.0.0.1")),
        "{trapped:?}"
    );
}

#[tokio::test]
async fn a_oneshot_chat_reaches_local_services_directly() {
    type Settings = &'static [(&'static str, &'static str)];
    // The service's variable, other settings, the tool that calls it and the path it is asked for.
    let services: [(&str, Settings, &str, &str); 4] = [
        ("SEARXNG_BASE_URL", &[], "web_search", "/search"),
        ("FIRECRAWL_API_URL", &[], "web_search", "/v2/search"),
        (
            "FIRECRAWL_GATEWAY_URL",
            &[
                ("HERMES_ENABLE_NOUS_MANAGED_TOOLS", "1"),
                ("TOOL_GATEWAY_USER_TOKEN", "fixture-token"),
            ],
            "web_search",
            "/v1/search",
        ),
        // The app asks for the status before the chat. The plugin's own requests start as the
        // program ends, so they may never arrive.
        (
            "CONTEXTLATTICE_ORCHESTRATOR_URL",
            &[("HERMES_ONESHOT_APP_RUNTIME", "1")],
            "contextlattice_search",
            "/status",
        ),
    ];
    for (variable, settings, tool, endpoint) in services {
        let trap = MockServer::start().await;
        let model = MockServer::start().await;
        let service = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": []})))
            .mount(&service)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(reply(
                json!({
                    "role": "assistant",
                    "content": "searching",
                    "tool_calls": [{
                        "id": "call-search",
                        "type": "function",
                        "function": {"name": tool, "arguments": "{\"query\":\"heron\"}"}
                    }]
                }),
                "tool_calls",
            ))
            .up_to_n_times(1)
            .mount(&model)
            .await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(final_reply())
            .mount(&model)
            .await;

        let mut env: Vec<_> = settings.iter().map(|(k, v)| (*k, v.to_string())).collect();
        env.push((variable, service.uri()));
        let sandbox = tempfile::tempdir().unwrap();
        oneshot(sandbox.path(), &model.uri(), &trap, &env, &[]).await;

        let asked = urls(&service).await;
        if variable == "FIRECRAWL_API_URL" {
            let requests = service.received_requests().await.unwrap();
            let request = requests.iter().find(|r| r.url.path() == endpoint).unwrap();
            assert_eq!(
                request.body_json::<serde_json::Value>().unwrap(),
                json!({"query": "heron", "limit": 10})
            );
        }
        assert!(
            asked.iter().any(|url| url.contains(endpoint)),
            "{variable}: {asked:?}"
        );
        assert_no_local_request(&trap).await;
    }
}

#[tokio::test]
async fn a_oneshot_chat_with_a_remote_model_still_uses_the_proxy() {
    let trap = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(final_reply())
        .mount(&trap)
        .await;
    let sandbox = tempfile::tempdir().unwrap();
    oneshot(sandbox.path(), "http://model.invalid/v1", &trap, &[], &[]).await;
    let trapped = urls(&trap).await;
    assert!(
        trapped.contains(&"http://model.invalid/v1/chat/completions".to_string()),
        "{trapped:?}"
    );
}

/// `--model` skips the first load of the configuration, and the saved Nous sign-in is refreshed
/// before the next one.
#[tokio::test]
async fn a_oneshot_chat_with_a_model_flag_refreshes_a_local_nous_sign_in_directly() {
    let trap = MockServer::start().await;
    let model = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(final_reply())
        .mount(&model)
        .await;
    // It refuses the refresh, which start-up only logs.
    let portal = MockServer::start().await;

    let sandbox = tempfile::tempdir().unwrap();
    let vault = sandbox.path().join("hermes/auth/tokens.json");
    std::fs::create_dir_all(vault.parent().unwrap()).unwrap();
    std::fs::write(&vault, "{}").unwrap();
    let sign_in = sandbox.path().join("nous-sign-in.json");
    std::fs::write(
        &sign_in,
        json!({
            "portal_base_url": portal.uri(),
            "inference_base_url": portal.uri(),
            "client_id": "fixture-client",
            "scope": "inference:invoke",
            "token_type": "Bearer",
            "access_token": "fixture-spent-access",
            "refresh_token": "fixture-refresh",
            "obtained_at": "2026-01-01T00:00:00Z",
        })
        .to_string(),
    )
    .unwrap();
    oneshot(
        sandbox.path(),
        &model.uri(),
        &trap,
        &[
            ("HERMES_PORTAL_BASE_URL", portal.uri()),
            ("HERMES_NOUS_OAUTH_FILE", sign_in.display().to_string()),
            // 32 zero bytes, so the test leaves the computer's own key store alone.
            ("HERMES_TOKEN_STORE_KEY_B64", format!("{}=", "A".repeat(43))),
        ],
        &["--model", "local-test:deterministic"],
    )
    .await;

    let refreshes = urls(&portal).await;
    assert!(
        refreshes
            .iter()
            .any(|url| url.ends_with("/api/oauth/token")),
        "{refreshes:?}"
    );
    assert_no_local_request(&trap).await;
}
