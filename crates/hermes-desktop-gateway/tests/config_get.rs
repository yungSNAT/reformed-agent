//! `config.get` as Hermes Desktop and the terminal UI send it: the working folder and branch a
//! new chat shows, the busy-input, reasoning and daybreak settings, `/config`'s full read and
//! the terminal UI's change poll. Each value is read from the served home's `config.yaml`.

use std::path::Path;
use std::process::Command;

use futures::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

const TOKEN: &str = "0123456789abcdef0123456789abcdef-config-get-token";

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A gateway serving a home whose `config.yaml` is `config` (none when empty).
async fn start(config: &str) -> (Socket, tempfile::TempDir) {
    let home = tempfile::tempdir().unwrap();
    if !config.is_empty() {
        std::fs::write(home.path().join("config.yaml"), config).unwrap();
    }
    let loaded = hermes_config::load_config(home.path().to_str()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(hermes_desktop_gateway::serve(
        listener,
        TOKEN.to_string(),
        hermes_desktop_gateway::Chat::new(loaded),
    ));
    let request = format!("ws://{addr}/api/ws?token={TOKEN}")
        .into_client_request()
        .unwrap();
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(next(&mut socket).await["params"]["type"], "gateway.ready");
    (socket, home)
}

async fn next(socket: &mut Socket) -> Value {
    loop {
        let frame = tokio::time::timeout(std::time::Duration::from_secs(20), socket.next())
            .await
            .expect("no frame within 20 seconds")
            .expect("socket closed")
            .unwrap();
        if let Message::Text(text) = frame {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

async fn call(socket: &mut Socket, params: Value) -> Value {
    let request = json!({"jsonrpc": "2.0", "id": 9, "method": "config.get", "params": params});
    socket
        .send(Message::text(request.to_string()))
        .await
        .unwrap();
    loop {
        let frame = next(socket).await;
        if frame["id"] == 9 {
            return frame;
        }
    }
}

async fn result(socket: &mut Socket, params: Value) -> Value {
    let reply = call(socket, params).await;
    assert!(reply["error"].is_null(), "{reply}");
    reply["result"].clone()
}

fn error(reply: &Value) -> (i64, String) {
    (
        reply["error"]["code"].as_i64().unwrap(),
        reply["error"]["message"].as_str().unwrap().to_string(),
    )
}

/// A repository on branch `feat` with no commits, made without running anything in it.
fn repository(dir: &Path) {
    let ok = Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    std::fs::write(dir.join(".git").join("HEAD"), "ref: refs/heads/feat\n").unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_keys_and_parameters_are_refused_with_upstreams_codes() {
    let (mut socket, _home) = start("").await;
    let reply = call(&mut socket, json!({})).await;
    assert_eq!(error(&reply), (4002, "unknown config key: ".into()));
    let reply = call(&mut socket, json!({"key": "no-such-key"})).await;
    assert_eq!(
        error(&reply),
        (4002, "unknown config key: no-such-key".into())
    );
    // The approval mode is not served here.
    let reply = call(&mut socket, json!({"key": "approvals.mode"})).await;
    assert_eq!(error(&reply).0, 4002);
    let reply = call(&mut socket, json!({"key": 5})).await;
    assert_eq!(error(&reply), (4000, "key must be a string".into()));
    let reply = call(&mut socket, json!({"key": "project", "cwd": ["/"]})).await;
    assert_eq!(error(&reply), (4000, "cwd must be a string".into()));
    let reply = call(&mut socket, json!(["project"])).await;
    assert_eq!(error(&reply).0, 4000);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_chats_folder_and_branch() {
    let work = tempfile::tempdir().unwrap();
    let config = format!("terminal:\n  cwd: '{}'\n", work.path().display());
    let (mut socket, _home) = start(&config).await;
    let repo = tempfile::tempdir().unwrap();
    repository(repo.path());

    // A folder the user picked, as the desktop sends it.
    let got = result(
        &mut socket,
        json!({"key": "project", "cwd": repo.path().to_str().unwrap()}),
    )
    .await;
    assert_eq!(
        got,
        json!({"cwd": repo.path().to_str().unwrap(), "branch": "feat"})
    );

    // No folder, or one that is gone: the configured folder, outside any repository.
    let configured = std::fs::canonicalize(work.path()).unwrap();
    let configured = json!({"cwd": configured.to_str().unwrap(), "branch": ""});
    assert_eq!(
        result(&mut socket, json!({"key": "project"})).await,
        configured
    );
    let gone = repo.path().join("gone");
    let got = result(
        &mut socket,
        json!({"key": "project", "cwd": gone.to_str().unwrap()}),
    )
    .await;
    assert_eq!(got, configured);
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_read_from_the_config_file() {
    let config = "custom_prompt: Be brief\n\
                  agent:\n  reasoning_effort: high\n  daybreak: true\n\
                  display:\n  busy_input_mode: ' Queue '\n  show_reasoning: false\n  \
                  skin: ares\n  details_mode: expanded\n  tui_compact: true\n  \
                  tui_theme: DARK\n  tui_statusbar: bottom\n  mouse_tracking: scroll\n";
    let (mut socket, _home) = start(config).await;
    let session = json!("any-session");
    let cases = [
        ("busy", json!({"value": "queue"})),
        ("reasoning", json!({"value": "high", "display": "hide"})),
        ("daybreak", json!({"value": true})),
        ("prompt", json!({"prompt": "Be brief"})),
        ("skin", json!({"value": "ares"})),
        ("details_mode", json!({"value": "expanded"})),
        ("thinking_mode", json!({"value": "full"})),
        ("density", json!({"value": "on"})),
        ("theme", json!({"value": "dark"})),
        ("statusbar", json!({"value": "bottom"})),
        ("mouse", json!({"value": "wheel"})),
    ];
    for (key, want) in cases {
        let got = result(&mut socket, json!({"key": key, "session_id": session})).await;
        assert_eq!(got, want, "{key}");
    }
    let full = result(&mut socket, json!({"key": "full"})).await;
    assert_eq!(full["config"]["display"]["skin"], "ares");
    assert_eq!(full["config"]["custom_prompt"], "Be brief");
    let mtime = result(&mut socket, json!({"key": "mtime"})).await;
    assert!(mtime["mtime"].as_f64().unwrap() > 0.0, "{mtime}");
    assert_eq!(mtime["mcp_rev"], "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_home_with_no_config_reads_upstreams_defaults() {
    let (mut socket, _home) = start("").await;
    let cases = [
        ("busy", json!({"value": "interrupt"})),
        ("reasoning", json!({"value": "medium", "display": "show"})),
        ("daybreak", json!({"value": false})),
        ("prompt", json!({"prompt": ""})),
        ("skin", json!({"value": "default"})),
        ("details_mode", json!({"value": "collapsed"})),
        ("thinking_mode", json!({"value": "collapsed"})),
        ("density", json!({"value": "off"})),
        ("theme", json!({"value": "auto"})),
        ("statusbar", json!({"value": "top"})),
        ("mouse", json!({"value": "all"})),
        ("full", json!({"config": {}})),
        ("mtime", json!({"mtime": 0, "mcp_rev": ""})),
    ];
    for (key, want) in cases {
        assert_eq!(
            result(&mut socket, json!({"key": key})).await,
            want,
            "{key}"
        );
    }
}
