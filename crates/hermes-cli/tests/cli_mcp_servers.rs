// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Stdio MCP servers listed in config.yaml must contribute their tools to CLI
//! sessions. This binary is both the test and, started with `SERVE_FLAG`, the
//! MCP server the test configures, so it runs without the libtest harness.

use std::io::{BufRead, Write};
use std::path::Path;
use std::time::{Duration, Instant};

use clap::Parser;
use hermes_cli::app::App;
use hermes_cli::cli::Cli;
use serde_json::{json, Value};

const SERVE_FLAG: &str = "--serve-mcp-fixture";
const FIXTURE_REPLY: &str = "hello, friend";
/// The fixture's `ping` tool as registered from the `fixture` server.
const SESSION_TOOL: &str = "mcp_fixture_ping";

/// Read one message as the stdio client frames it by default: one JSON
/// message per line.
fn read_message(reader: &mut impl BufRead) -> Option<Value> {
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if !line.trim().is_empty() {
            return serde_json::from_str(&line).ok();
        }
    }
}

/// Serve one `ping` tool over stdio, answering each request in turn. One
/// reader lives for the whole session: the client sends its `initialized`
/// notification and `tools/list` back to back. The client clears the child
/// environment, so the marker path arrives as an argument.
fn serve_fixture(marker: &str) {
    std::fs::write(marker, b"started").expect("write fixture marker");
    let mut reader = std::io::stdin().lock();
    let mut writer = std::io::stdout().lock();
    while let Some(request) = read_message(&mut reader) {
        let Some(id) = request.get("id").cloned() else {
            continue; // a notification
        };
        let mut reply = json!({"jsonrpc": "2.0", "id": id});
        match request["method"].as_str() {
            Some("initialize") => {
                reply["result"] = json!({
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "fixture", "version": "0"}
                });
            }
            Some("tools/list") => {
                reply["result"] = json!({"tools": [{
                    "name": "ping",
                    "description": "Fixture tool",
                    "inputSchema": {"type": "object"}
                }]});
            }
            Some("tools/call") => {
                reply["result"] = json!({"content": [{"type": "text", "text": FIXTURE_REPLY}]});
            }
            _ => reply["error"] = json!({"code": -32601, "message": "method not found"}),
        }
        let body = reply.to_string();
        writeln!(writer, "{body}").expect("write reply");
        writer.flush().expect("flush reply");
    }
}

/// Configure the fixture as config.yaml lists it on ll (name and command
/// only), with the `mcp_servers.json` record `hermes mcp add` keeps beside it.
fn write_home(home: &Path, marker: &Path, endpoint: &str, settings: &str) {
    let exe = std::env::current_exe().expect("test binary path");
    let exe = exe.to_str().expect("UTF-8 test binary path");
    // A JSON string is a valid YAML scalar, which keeps Windows paths intact.
    let exe_yaml = serde_json::to_string(exe).expect("quote path");
    std::fs::write(
        home.join("config.yaml"),
        format!(
            r#"
model: local-test:deterministic
llm_providers:
  local-test:
    base_url: {endpoint}/v1
    discover_models: false
    models:
      deterministic: {{}}
mcp_servers:
  - name: fixture
    command: {exe_yaml}
{settings}
"#
        ),
    )
    .expect("write config.yaml");
    let record = json!({
        "fixture": {
            "command": exe,
            "args": [SERVE_FLAG, marker.to_str().expect("UTF-8 marker path")],
        }
    });
    std::fs::write(home.join("mcp_servers.json"), record.to_string())
        .expect("write mcp_servers.json");
}

/// The TUI and the app-runtime one-shot build their session with `App::new`.
fn app_session_registers_configured_server_tools(home: &Path) {
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let cli = Cli::parse_from(["hermes", "--config-dir", home.to_str().expect("UTF-8 home")]);
    let app = runtime.block_on(App::new(cli)).expect("session starts");

    assert!(
        app.tool_schemas
            .iter()
            .any(|schema| schema.name == SESSION_TOOL),
        "{SESSION_TOOL} missing from the session's tools"
    );
    let reply = runtime.block_on(app.tool_registry.dispatch_async(SESSION_TOOL, json!({})));
    assert!(reply.contains(FIXTURE_REPLY), "unexpected reply: {reply}");

    // The binary drops its runtime like this when a session ends. On Windows
    // a stderr pipe drained through tokio stalled that drop while the server
    // lived.
    let registry = app.tool_registry.downgrade();
    drop(app);
    let bound = Duration::from_secs(20);
    let shutdown = Instant::now();
    runtime.shutdown_timeout(bound);
    assert!(
        shutdown.elapsed() < bound,
        "the session's runtime took over {bound:?} to shut down"
    );
    // Its MCP clients, and so the server processes, go with the registry.
    assert!(
        registry.upgrade().is_none(),
        "the session's tool registry outlived the session"
    );
}

/// `-z` without the app runtime builds its session in `handle_cli_chat`. The
/// model call then fails against the closed port, so only the marker the
/// server writes on start-up is checked.
fn oneshot_session_starts_configured_servers(home: &Path, marker: &Path) {
    let _ = std::fs::remove_file(marker);
    let _ = assert_cmd::Command::cargo_bin("reformed")
        .expect("hermes binary")
        .env("HERMES_HOME", home)
        .args(["-z", "reply with 1"])
        .timeout(Duration::from_secs(180))
        .output();
    assert!(
        marker.exists(),
        "`hermes -z` did not start the configured MCP server"
    );
}

/// Check the schemas sent to the provider, not just the registry on disk.
fn query_budgets_reach_the_provider(home: &Path, marker: &Path) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let server = runtime.block_on(MockServer::start());
    let response = json!({
        "id": "chatcmpl-fixture", "object": "chat.completion", "model": "deterministic",
        "created": 0, "choices": [{
            "index": 0, "message": {"role": "assistant", "content": "ready"},
            "finish_reason": "stop"
        }]
    });
    runtime.block_on(
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(response))
            .mount(&server),
    );
    for (query, format, settings, expected) in [
        (&["-z", "ping"][..], "json", "", true),
        (
            &["chat", "--query", "ping"][..],
            "ndjson",
            "tools_config:\n  mcp_query_max_tools: 0",
            false,
        ),
    ] {
        write_home(home, marker, &server.uri(), settings);
        let output = assert_cmd::Command::cargo_bin("reformed")
            .expect("CLI")
            .current_dir(home)
            .args(query)
            .args(["--output-format", format])
            .timeout(Duration::from_secs(180))
            .output()
            .expect("run query");
        assert!(output.status.success(), "{output:?}");
        let result: Value = serde_json::from_slice(&output.stdout).expect("single result");
        assert_eq!(result["reply"], "ready");
        let requests = runtime.block_on(server.received_requests()).unwrap();
        let request = requests.last().unwrap().body_json::<Value>().unwrap();
        let tools = request["tools"].as_array().expect("direct tools");
        let offered = |name: &str| tools.iter().any(|tool| tool["function"]["name"] == name);
        assert!(offered("read_file"));
        assert_eq!(offered(SESSION_TOOL), expected, "{format}");
    }
}

/// A chat turn through `gateway run` offers the server's tool, once it has
/// connected in the background.
fn gateway_turns_offer_configured_servers_tools(home: &Path, marker: &Path) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let server = runtime.block_on(MockServer::start());
    runtime.block_on(
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "chatcmpl-fixture", "object": "chat.completion",
                "model": "deterministic", "created": 0, "choices": [{
                    "index": 0, "message": {"role": "assistant", "content": "ready"},
                    "finish_reason": "stop"
                }]
            })))
            .mount(&server),
    );
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .expect("free port")
        .port();
    let token = format!("fixture-{}", uuid::Uuid::new_v4());
    // The `mcp` tool's reach follows the CLI's tools, so the gateway lists
    // each MCP tool in either mode.
    let settings = format!(
        r#"mcp_tool_mode: gateway
streaming:
  enabled: false
platforms:
  api_server:
    enabled: true
    token: {token}
    host: 127.0.0.1
    port: {port}
    allowed_users: [fixture-client]
"#
    );
    write_home(home, marker, &server.uri(), &settings);
    let log = home.join("gateway-test.log");
    let output = std::fs::File::create(&log).expect("gateway log");
    let mut gateway = std::process::Command::new(assert_cmd::cargo::cargo_bin("reformed"))
        .current_dir(home)
        .args(["gateway", "run"])
        .env("HOME", home)
        .env("USERPROFILE", home)
        .stdin(std::process::Stdio::null())
        .stdout(output.try_clone().expect("share log"))
        .stderr(output)
        .spawn()
        .expect("start the gateway");

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut offered = Vec::new();
    while Instant::now() < deadline && !offered.iter().any(|name| name == SESSION_TOOL) {
        std::thread::sleep(Duration::from_millis(250));
        let turn = client
            .post(format!("http://127.0.0.1:{port}/v1/chat/completions"))
            .bearer_auth(&token)
            .timeout(Duration::from_secs(20))
            .json(&json!({
                "user": "fixture-client",
                "messages": [{"role": "user", "content": "ping"}]
            }));
        let _ = runtime.block_on(async { turn.send().await?.bytes().await });
        let requests = runtime.block_on(server.received_requests()).unwrap();
        offered = requests
            .last()
            .and_then(|request| request.body_json::<Value>().ok())
            .and_then(|body| body["tools"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|tool| tool["function"]["name"].as_str().map(str::to_owned))
            .collect();
    }
    let _ = gateway.kill();
    let _ = gateway.wait();
    let transcript = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        offered.iter().any(|name| name == SESSION_TOOL),
        "{SESSION_TOOL} missing from the gateway's tools {offered:?}\n{transcript}"
    );
    assert!(!offered.iter().any(|name| name == "mcp"), "{offered:?}");
}

const TEST_NAMES: [&str; 4] = [
    "app_session_registers_configured_server_tools",
    "oneshot_session_starts_configured_servers",
    "query_budgets_reach_the_provider",
    "gateway_turns_offer_configured_servers_tools",
];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(index) = args.iter().position(|arg| arg == SERVE_FLAG) {
        serve_fixture(args.get(index + 1).expect("marker path argument"));
        return;
    }
    // Honour libtest listing and name filters (`cargo test -p hermes-cli <name>`).
    if args.iter().any(|arg| arg == "--list") {
        for name in TEST_NAMES {
            println!("{name}: test");
        }
        return;
    }
    // shortcut: a flag's separate value (`--test-threads 4`) reads as a filter;
    // write `--flag=value`, or parse libtest's value flags if that bites.
    let filters: Vec<&str> = args[1..]
        .iter()
        .map(String::as_str)
        .filter(|arg| !arg.starts_with('-'))
        .collect();
    let selected = |name: &str| filters.is_empty() || filters.iter().any(|f| name.contains(f));
    let [app_test, oneshot_test, budget_test, gateway_test] = TEST_NAMES;
    if !TEST_NAMES.into_iter().any(selected) {
        return;
    }

    let home = tempfile::tempdir().expect("temp home");
    let marker = home.path().join("fixture-started");
    write_home(home.path(), &marker, "http://127.0.0.1:9", "");
    // App::new reads skills, memory and sessions through HERMES_HOME, and the
    // `-z` child inherits this environment. The rest would block the fixture
    // or skip the code under test. No other threads exist yet.
    std::env::set_var("HERMES_HOME", home.path());
    for key in [
        "HERMES_MCP_SANDBOX_PROFILE",
        "HERMES_ONESHOT_APP_RUNTIME",
        "HERMES_QUORUM_AUTO_ARM",
        "HERMES_QUERY_DISABLE_TOOLS",
    ] {
        std::env::remove_var(key);
    }

    if selected(app_test) {
        app_session_registers_configured_server_tools(home.path());
        println!("{app_test}: ok");
    }
    if selected(oneshot_test) {
        oneshot_session_starts_configured_servers(home.path(), &marker);
        println!("{oneshot_test}: ok");
    }
    if selected(budget_test) {
        query_budgets_reach_the_provider(home.path(), &marker);
        println!("{budget_test}: ok");
    }
    if cfg!(feature = "gateway-api-server") && selected(gateway_test) {
        gateway_turns_offer_configured_servers_tools(home.path(), &marker);
        println!("{gateway_test}: ok");
    }
}
