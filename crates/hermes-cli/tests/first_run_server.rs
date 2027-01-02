// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Session commands in a home where no variable selects a profile.
#![cfg(feature = "gateway-api-server")]

#[path = "support/isolated_hermes.rs"]
mod support;

use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout, Instant};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const REPLY: &str = "ready";
const TOKEN: &str = "0123456789abcdef0123456789abcdef-first-run";

const SESSION_COMMANDS: &[&[&str]] = &[
    &[],
    &["chat"],
    &["chat", "--query", "hi"],
    &["resume"],
    &["up", "--dry-run"],
    &["dashboard", "--no-open", "--port", "0"],
    &["serve", "--no-open", "--port", "0"],
    &["desktop-gateway", "--private"],
    &["mcp", "serve"],
    &["acp"],
    &["acp", "start"],
    &["acp", "restart"],
    &["gateway"],
    &["gateway", "run"],
    &["gateway", "start"],
    &["gateway", "restart"],
    &["gateway", "ensure", "--timeout", "1"],
    &["gateway", "install"],
    &["-z", "hi"],
    &["-z", "hi", "serve"],
    &["-z", "hi", "gateway", "run"],
];

/// The CLI with `HOME` and `USERPROFILE` on `sandbox` and no home variable set.
fn unselected(sandbox: &Path, args: &[&str]) -> Command {
    let mut command = support::isolated_hermes(sandbox);
    command
        .env_remove("HERMES_HOME")
        .env_remove("REFORMED_AGENT_HOME")
        .env_remove("HERMES_AGENT_ULTRA_HOME")
        .env("RUST_LOG", "error")
        .args(args)
        .stdin(Stdio::null());
    command
}

/// Every path under `root`, sorted, without following links.
fn tree(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            }
            found.push(entry.path());
        }
    }
    found.sort();
    found
}

/// Wait for the command's own ready message without printing a launch ticket on failure.
async fn start(mut command: Command, log: &Path, ready: &str) -> Child {
    let output = fs::File::create(log).unwrap();
    command.stdout(output.try_clone().unwrap()).stderr(output);
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let transcript = fs::read_to_string(log).unwrap_or_default();
        if transcript
            .split_inclusive('\n')
            .any(|line| line.ends_with('\n') && line.contains(ready))
        {
            return child;
        }
        if child.try_wait().unwrap().is_some() || Instant::now() > deadline {
            let _ = child.kill().await;
            panic!("server did not report readiness: {ready}");
        }
        sleep(Duration::from_millis(50)).await;
    }
}

/// The local addresses `pid` listens on over TCP, read from `/proc`.
#[cfg(target_os = "linux")]
fn listening(pid: u32) -> Vec<String> {
    let sockets: Vec<String> = fs::read_dir(format!("/proc/{pid}/fd"))
        .unwrap()
        .flatten()
        .filter_map(|fd| fs::read_link(fd.path()).ok())
        .filter_map(|link| {
            let link = link.to_str()?;
            Some(link.strip_prefix("socket:[")?.strip_suffix(']')?.to_owned())
        })
        .collect();
    ["tcp", "tcp6"]
        .iter()
        .flat_map(|table| {
            let rows = fs::read_to_string(format!("/proc/{pid}/net/{table}")).unwrap_or_default();
            rows.lines().skip(1).map(str::to_owned).collect::<Vec<_>>()
        })
        .filter_map(|row| {
            let fields: Vec<&str> = row.split_whitespace().collect();
            let listens = fields.get(3) == Some(&"0A");
            let owned = fields
                .get(9)
                .is_some_and(|inode| sockets.iter().any(|s| s == inode));
            (listens && owned).then(|| fields[1].to_owned())
        })
        .collect()
}

/// Redeem the test launch link only on the loopback port owned by this child.
async fn dashboard_status(serve: Command, sandbox: &Path) -> String {
    let log = sandbox.join("serve.log");
    let mut child = start(serve, &log, "/launch#ticket=").await;
    #[cfg(target_os = "linux")]
    {
        let sockets = listening(child.id().unwrap());
        assert_eq!(sockets.len(), 1);
        let (host, _) = sockets[0].split_once(':').unwrap();
        assert_eq!(host, "0100007F");
    }
    let output = fs::read_to_string(&log).unwrap();
    let link = output
        .split_whitespace()
        .find(|word| word.starts_with("http://127.0.0.1:") && word.contains("/launch#ticket="))
        .unwrap_or_else(|| panic!("no launch link in {output}"));
    let (origin, ticket) = link.split_once("/launch#ticket=").unwrap();
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let login = client
        .post(format!("{origin}/launch/redeem"))
        .header("origin", origin)
        .header("x-dashboard-ticket", ticket)
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), reqwest::StatusCode::NO_CONTENT);
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let status = client
        .get(origin)
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(status.status(), reqwest::StatusCode::OK);
    let page = status.text().await.unwrap();
    child.kill().await.unwrap();
    page
}

/// Every listening address of `child` is on loopback.
#[cfg(target_os = "linux")]
fn assert_loopback_only(child: &Child) {
    for address in listening(child.id().unwrap()) {
        let host = address.split(':').next().unwrap();
        assert!(
            host == "0100007F" || host == "00000000000000000000000001000000",
            "listens beyond loopback: {address}"
        );
    }
}

async fn mock_provider() -> MockServer {
    let provider = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "fixture",
            "object": "chat.completion",
            "created": 0,
            "model": "gpt-6-luna",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": REPLY},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        })))
        .mount(&provider)
        .await;
    provider
}

fn point_at_provider(command: &mut Command, provider: &MockServer) {
    command
        .env("OPENAI_BASE_URL", format!("{}/v1", provider.uri()))
        .env("OPENAI_API_KEY", "fixture-key")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("NO_PROXY", "127.0.0.1")
        .env("HERMES_QUERY_DISABLE_TOOLS", "1");
}

async fn run_within(command: &mut Command, seconds: u64, label: &str) -> std::process::Output {
    timeout(Duration::from_secs(seconds), command.output())
        .await
        .unwrap_or_else(|_| panic!("{label} did not finish"))
        .unwrap()
}

fn assert_not_refused(output: &std::process::Output, label: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("Choose a profile"), "{label}: {stderr}");
}

async fn mcp_initialize(sandbox: &Path) -> std::process::Output {
    let mut command = unselected(sandbox, &["mcp", "serve"]);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "first-run", "version": "1"}
        }
    });
    stdin
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    drop(stdin);
    let output = timeout(Duration::from_secs(60), child.wait_with_output())
        .await
        .expect("MCP server exits after EOF")
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let reply: Value = serde_json::from_str(stdout.lines().next().expect("initialize reply"))
        .expect("JSON-RPC reply");
    assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
    assert!(reply["result"]["serverInfo"].is_object(), "{reply}");
    output
}

async fn desktop_gateway_ready(sandbox: &Path) -> String {
    let mut command = unselected(sandbox, &["desktop-gateway", "--private"]);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(format!("{TOKEN}\n").as_bytes())
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();
    let line = timeout(Duration::from_secs(60), lines.next_line())
        .await
        .expect("desktop gateway ready line")
        .unwrap()
        .expect("desktop gateway output");
    child.kill().await.unwrap();
    line
}

async fn first_reply(sandbox: &Path, provider: &MockServer, args: &[&str]) {
    let mut command = unselected(sandbox, args);
    point_at_provider(&mut command, provider);
    let output = run_within(&mut command, 120, &format!("{args:?}")).await;
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_not_refused(&output, &format!("{args:?}"));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(REPLY),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(sandbox.join(".reformed-agent").is_dir(), "{args:?}");
    assert!(!sandbox.join(".hermes").exists(), "{args:?}");
}

#[tokio::test]
async fn a_fresh_home_serves_on_the_default_home_over_loopback_only() {
    for args in [
        &["serve", "--no-open", "--port", "0"][..],
        &["dashboard", "--no-open", "--port", "0"][..],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let sandbox = dir.path();
        let page = dashboard_status(unselected(sandbox, args), sandbox).await;
        assert!(page.contains(".reformed-agent</code>"), "{args:?}");
        assert!(page.contains("reformed setup"), "{args:?}");
        assert!(!sandbox.join(".reformed-agent/config.yaml").exists());
        assert!(!sandbox.join(".hermes").exists());
    }

    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let mut run = unselected(sandbox, &["gateway", "run"]);
    // What launchd gives a process that a terminal, not the gateway service, started.
    run.env("XPC_SERVICE_NAME", "application.com.apple.Terminal");
    let mut child = start(run, &sandbox.join("run.log"), "Gateway is ready").await;
    #[cfg(target_os = "linux")]
    assert_loopback_only(&child);
    child.kill().await.unwrap();
    assert!(sandbox.join(".reformed-agent/cron").is_dir());
    assert!(!sandbox.join(".hermes").exists());
}

#[tokio::test]
async fn a_clean_home_gets_a_first_reply_without_setup() {
    let provider = mock_provider().await;
    for args in [
        &["-z", "Reply with ready"][..],
        &["chat", "--query", "Reply with ready"][..],
        &["-z", "Reply with ready", "serve"][..],
        &["-z", "Reply with ready", "gateway", "run"][..],
    ] {
        let dir = tempfile::tempdir().unwrap();
        first_reply(dir.path(), &provider, args).await;
    }
}

#[tokio::test]
async fn every_short_session_command_starts_on_the_default_home() {
    for args in [
        &["up", "--dry-run"][..],
        &["acp"],
        &["acp", "start"],
        &["acp", "restart"],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let sandbox = dir.path();
        let mut command = unselected(sandbox, args);
        let output = run_within(&mut command, 60, &format!("{args:?}")).await;
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_not_refused(&output, &format!("{args:?}"));
        assert!(!sandbox.join(".hermes").exists(), "{args:?}");
    }

    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let output = run_within(&mut unselected(sandbox, &["acp", "start"]), 60, "acp start").await;
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Starting ACP server"));
    assert!(sandbox.join(".reformed-agent/cron").is_dir());
}

#[tokio::test]
async fn interactive_session_commands_pass_the_profile_check_and_ask_for_a_tty() {
    for args in [&[][..], &["chat"], &["resume"]] {
        let dir = tempfile::tempdir().unwrap();
        let sandbox = dir.path();
        let mut command = unselected(sandbox, args);
        let output = run_within(&mut command, 60, &format!("{args:?}")).await;
        assert_not_refused(&output, &format!("{args:?}"));
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("interactive Hermes requires a terminal (TTY)"),
            "{args:?}: {stderr}"
        );
        assert!(!sandbox.join(".hermes").exists(), "{args:?}");
    }
}

#[tokio::test]
async fn a_clean_home_serves_mcp_initialize() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let output = mcp_initialize(sandbox).await;
    assert_not_refused(&output, "mcp serve");
    assert!(!sandbox.join(".hermes").exists());
}

#[tokio::test]
async fn a_clean_home_starts_desktop_gateway_and_gateway_foreground_commands() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let line = desktop_gateway_ready(sandbox).await;
    assert!(line.starts_with("HERMES_BACKEND_READY port="), "{line}");
    assert!(!sandbox.join(".hermes").exists());

    for args in [
        &["gateway"][..],
        &["gateway", "run"],
        &["gateway", "start"],
        &["gateway", "restart"],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let sandbox = dir.path();
        let mut command = unselected(sandbox, args);
        command.env("XPC_SERVICE_NAME", "application.com.apple.Terminal");
        let log = sandbox.join("gateway.log");
        let mut child = start(command, &log, "Gateway is ready").await;
        child.kill().await.unwrap();
        assert!(sandbox.join(".reformed-agent/cron").is_dir(), "{args:?}");
        assert!(!sandbox.join(".hermes").exists(), "{args:?}");
    }
}

#[tokio::test]
async fn a_clean_home_starts_gateway_ensure() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    // ensure requires the home folder to exist; it holds no profile data.
    fs::create_dir(sandbox.join(".reformed-agent")).unwrap();
    let output = run_within(
        &mut unselected(sandbox, &["gateway", "ensure", "--timeout", "10"]),
        60,
        "gateway ensure",
    )
    .await;
    assert!(
        output.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let verdict: Value = serde_json::from_str(stdout.lines().last().unwrap()).unwrap();
    assert_eq!(verdict["state"], "ready", "{verdict}");
    assert!(sandbox.join(".reformed-agent/cron").is_dir());
    let stop = run_within(
        &mut unselected(sandbox, &["gateway", "stop"]),
        60,
        "gateway stop",
    )
    .await;
    assert!(
        stop.status.success(),
        "{}",
        String::from_utf8_lossy(&stop.stderr)
    );
}

#[tokio::test]
async fn empty_config_dir_never_selects_the_default_home() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = unselected(
        dir.path(),
        &["--config-dir", "", "serve", "--no-open", "--port", "0"],
    );
    let output = timeout(Duration::from_secs(30), command.output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Choose a profile"));
    assert!(!dir.path().join(".reformed-agent").exists());
}

#[tokio::test]
async fn a_home_beside_the_default_still_needs_a_profile_choice() {
    type Setup = fn(&Path, &mut Command);
    let states: Vec<(&str, Setup, &str)> = vec![
        (
            "upstream's home",
            |h, _| {
                fs::create_dir(h.join(".hermes")).unwrap();
                fs::write(h.join(".hermes/config.yaml"), "model: kept\n").unwrap();
            },
            "Folders that may hold a profile in",
        ),
        (
            "upstream's home as HERMES_DATA_DIR_SUFFIX names it, a file",
            |h, command| {
                command.env("HERMES_DATA_DIR_SUFFIX", "-work");
                let upstream = if cfg!(windows) {
                    h.join("AppData/Local/hermes-work")
                } else {
                    h.join(".hermes-work")
                };
                fs::create_dir_all(upstream.parent().unwrap()).unwrap();
                fs::write(upstream, "").unwrap();
            },
            "Choose a profile",
        ),
        (
            "an empty earlier home",
            |h, _| fs::create_dir(h.join(".hermes-agent-ultra")).unwrap(),
            "Your earlier home",
        ),
        (
            "2 named profiles in the default",
            |h, _| {
                fs::create_dir_all(h.join(".reformed-agent/profiles/work")).unwrap();
                fs::create_dir_all(h.join(".reformed-agent/profiles/home")).unwrap();
            },
            "Choose a profile",
        ),
        (
            "another installation beside an empty default",
            |h, _| {
                fs::create_dir(h.join(".reformed-agent")).unwrap();
                fs::create_dir(h.join(".reformed-agent-work")).unwrap();
            },
            ".reformed-agent-work.",
        ),
        (
            "the default spelt in other letter cases",
            |h, _| fs::create_dir(h.join(".Reformed-Agent")).unwrap(),
            ".Reformed-Agent.",
        ),
        (
            "a systemd unit",
            |_, command| {
                command.env("INVOCATION_ID", "1");
            },
            "Choose a profile",
        ),
        (
            "the gateway's launchd service",
            |_, command| {
                command.env("XPC_SERVICE_NAME", "com.reformed_agent.gateway");
            },
            "Choose a profile",
        ),
        (
            "the earlier release's launchd service",
            |_, command| {
                command.env("XPC_SERVICE_NAME", "com.hermes_agent_ultra.gateway");
            },
            "Choose a profile",
        ),
        (
            "no user home variable, from the home folder",
            |_, command| {
                command.env_remove("HOME").env_remove("USERPROFILE");
            },
            "Choose a profile",
        ),
    ];
    #[cfg(unix)]
    let states = {
        let mut states = states;
        states.extend([
            (
                "a dangling link in the default's place",
                |h, _| symlink(h.join("gone"), h.join(".reformed-agent")).unwrap(),
                "Choose a profile",
            ),
            (
                "a dangling configuration link in the default",
                |h, _| {
                    fs::create_dir(h.join(".reformed-agent")).unwrap();
                    symlink(h.join("gone"), h.join(".reformed-agent/config.yaml")).unwrap();
                },
                "Choose a profile",
            ),
        ]);
        states
    };
    for (state, setup, names) in states {
        for args in [
            &["serve", "--no-open", "--port", "0"][..],
            &["gateway", "run"],
        ] {
            let dir = tempfile::tempdir().unwrap();
            let sandbox = dir.path();
            // After the harness has made its empty policy folder.
            let mut command = unselected(sandbox, args);
            setup(sandbox, &mut command);
            let before = tree(sandbox);
            let output = timeout(Duration::from_secs(15), command.output())
                .await
                .unwrap_or_else(|_| panic!("{state}, {args:?} started"))
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert_eq!(output.status.code(), Some(2), "{state}, {args:?}: {stderr}");
            assert!(
                stderr.contains("Choose a profile before starting"),
                "{state}: {stderr}"
            );
            assert!(stderr.contains(names), "{state}: {stderr}");
            assert_eq!(tree(sandbox), before, "{state}, {args:?} changed the home");
            if let Ok(kept) = fs::read_to_string(sandbox.join(".hermes/config.yaml")) {
                assert_eq!(kept, "model: kept\n", "{state}");
            }
        }
    }
}

#[tokio::test]
async fn every_session_command_needs_a_profile_choice_beside_another_home() {
    for args in SESSION_COMMANDS {
        let dir = tempfile::tempdir().unwrap();
        let sandbox = dir.path();
        fs::create_dir(sandbox.join(".hermes")).unwrap();
        let mut command = unselected(sandbox, args);
        let before = tree(sandbox);
        let output = timeout(Duration::from_secs(15), command.output())
            .await
            .unwrap_or_else(|_| panic!("{args:?} started beside another home"))
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(
            stderr.contains("Choose a profile before starting"),
            "{args:?}: {stderr}"
        );
        assert_eq!(tree(sandbox), before, "{args:?} changed the home");
    }
}

#[tokio::test]
async fn serve_reads_the_explicit_home_without_changing_either_config() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let upstream = sandbox.join(".hermes");
    fs::create_dir(&upstream).unwrap();
    fs::write(upstream.join("config.yaml"), "model: kept\n").unwrap();
    let selected = sandbox.join("selected");
    fs::create_dir(&selected).unwrap();
    let config = selected.join("config.yaml");
    let initial = "model: selected-model\n";
    fs::write(&config, initial).unwrap();
    let mut serve = unselected(sandbox, &["serve", "--no-open", "--port", "0"]);
    serve.env("HERMES_HOME", &selected);
    let page = dashboard_status(serve, sandbox).await;
    assert!(page.contains("selected-model"));
    assert_eq!(fs::read_to_string(config).unwrap(), initial);
    assert!(!sandbox.join(".reformed-agent").exists());
    assert_eq!(tree(&upstream), [upstream.join("config.yaml")]);
    assert_eq!(
        fs::read_to_string(upstream.join("config.yaml")).unwrap(),
        "model: kept\n"
    );
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn gateway_install_errors_when_it_cannot_install_a_service() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let mut command = unselected(sandbox, &["gateway", "install"]);
    let output = run_within(&mut command, 30, "gateway install").await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no gateway service was installed"),
        "{stderr}"
    );
    assert_not_refused(&output, "gateway install");
}

#[cfg(windows)]
#[tokio::test]
async fn a_windows_clean_machine_starts_on_the_default_home() {
    let provider = mock_provider().await;
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let mut command = unselected(sandbox, &["-z", "Reply with ready"]);
    command
        .env_remove("HOME")
        .env("USERPROFILE", sandbox)
        .env("LOCALAPPDATA", sandbox.join("AppData").join("Local"));
    point_at_provider(&mut command, &provider);
    let output = run_within(&mut command, 120, "windows first reply").await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains(REPLY));
    assert!(sandbox.join(".reformed-agent").is_dir());
    assert!(!sandbox.join(".hermes").exists());
    assert!(!sandbox.join("AppData/Local/hermes").exists());

    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let upstream = sandbox.join("AppData/Local/hermes");
    fs::create_dir_all(&upstream).unwrap();
    fs::write(upstream.join("config.yaml"), "model: kept\n").unwrap();
    let mut command = unselected(sandbox, &["serve", "--no-open", "--port", "0"]);
    command
        .env_remove("HOME")
        .env("USERPROFILE", sandbox)
        .env("LOCALAPPDATA", sandbox.join("AppData").join("Local"));
    let output = timeout(Duration::from_secs(15), command.output())
        .await
        .expect("upstream home refuses before serving")
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Choose a profile"));
    assert!(!sandbox.join(".reformed-agent").exists());
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_macos_clean_machine_starts_on_the_default_home_and_offers_launchd_service() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let mut run = unselected(sandbox, &["gateway", "run"]);
    run.env("XPC_SERVICE_NAME", "application.com.apple.Terminal");
    let mut child = start(run, &sandbox.join("run.log"), "Gateway is ready").await;
    child.kill().await.unwrap();
    assert!(sandbox.join(".reformed-agent/cron").is_dir());

    let mut install = unselected(sandbox, &["gateway", "install", "--dry-run"]);
    let output = run_within(&mut install, 30, "gateway install --dry-run").await;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Dry-run: would install gateway service plist at"),
        "{stdout}"
    );
    assert!(
        stdout.contains("com.reformed_agent.gateway.plist"),
        "{stdout}"
    );
    assert!(!sandbox.join("Library").exists());

    let mut service = unselected(sandbox, &["serve", "--no-open", "--port", "0"]);
    service.env("XPC_SERVICE_NAME", "com.reformed_agent.gateway");
    let output = timeout(Duration::from_secs(15), service.output())
        .await
        .expect("launchd service refuses before serving")
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Choose a profile"));
}
