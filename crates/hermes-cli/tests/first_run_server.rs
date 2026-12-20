#![cfg(feature = "gateway-api-server")]
//! `serve` and `gateway run` in a home where no variable selects a profile.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::time::{sleep, Instant};

/// The CLI with `HOME` and `USERPROFILE` on `sandbox` and no home variable set.
fn unselected(sandbox: &Path, args: &[&str]) -> Command {
    let mut command = support::isolated_hermes(sandbox);
    command
        .env_remove("HERMES_HOME")
        .env("RUST_LOG", "error")
        .args(args)
        .stdin(Stdio::null());
    command
}

fn free_port() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port().to_string()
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

/// Starts `command` with its output in `log` and waits until the gateway says it is ready.
async fn start(mut command: Command, log: &Path) -> Child {
    let output = fs::File::create(log).unwrap();
    command.stdout(output.try_clone().unwrap()).stderr(output);
    let mut child = command.spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let transcript = fs::read_to_string(log).unwrap_or_default();
        if transcript.contains("Gateway is ready") {
            return child;
        }
        if child.try_wait().unwrap().is_some() || Instant::now() > deadline {
            let _ = child.kill().await;
            panic!("the gateway did not start:\n{transcript}");
        }
        sleep(Duration::from_millis(50)).await;
    }
}

async fn health(port: &str) -> u16 {
    let url = format!("http://127.0.0.1:{port}/health");
    for _ in 0..100 {
        if let Ok(response) = reqwest::get(&url).await {
            return response.status().as_u16();
        }
        sleep(Duration::from_millis(100)).await;
    }
    panic!("nothing answered {url}");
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

/// Every listening address of `child` is on loopback (Linux, where `/proc` shows them).
fn assert_loopback_only(child: &Child, must_listen: bool) {
    #[cfg(target_os = "linux")]
    {
        let addresses = listening(child.id().unwrap());
        assert!(!must_listen || !addresses.is_empty(), "no listener found");
        for address in addresses {
            let host = address.split(':').next().unwrap();
            assert!(
                host == "0100007F" || host == "00000000000000000000000001000000",
                "listens beyond loopback: {address}"
            );
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (child, must_listen);
}

#[tokio::test]
async fn a_fresh_home_serves_on_the_default_home_over_loopback_only() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let port = free_port();
    let serve = unselected(sandbox, &["serve", "--no-open", "--port", &port]);
    let mut child = start(serve, &sandbox.join("serve.log")).await;
    assert_eq!(health(&port).await, 200);
    assert_loopback_only(&child, true);
    child.kill().await.unwrap();
    let config: serde_yaml::Value = serde_yaml::from_str(
        &fs::read_to_string(sandbox.join(".reformed-agent/config.yaml")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        config["platforms"]["api_server"]["host"].as_str(),
        Some("127.0.0.1")
    );
    assert!(!sandbox.join(".hermes").exists());

    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let mut child = start(
        unselected(sandbox, &["gateway", "run"]),
        &sandbox.join("run.log"),
    )
    .await;
    assert_loopback_only(&child, false);
    child.kill().await.unwrap();
    assert!(sandbox.join(".reformed-agent/cron").is_dir());
    assert!(!sandbox.join(".hermes").exists());
}

#[tokio::test]
async fn a_home_beside_the_default_still_needs_a_profile_choice() {
    type Setup = fn(&Path);
    let states: [(&str, Setup, &str); 4] = [
        (
            "upstream's home",
            |h| {
                fs::create_dir(h.join(".hermes")).unwrap();
                fs::write(h.join(".hermes/config.yaml"), "model: kept\n").unwrap();
            },
            "Other homes in",
        ),
        (
            "an empty earlier home",
            |h| {
                fs::create_dir(h.join(".hermes-agent-ultra")).unwrap();
            },
            "Your earlier home",
        ),
        (
            "2 named profiles in the default",
            |h| {
                fs::create_dir_all(h.join(".reformed-agent/profiles/work")).unwrap();
                fs::create_dir_all(h.join(".reformed-agent/profiles/home")).unwrap();
            },
            "Choose a profile",
        ),
        (
            "another installation beside an empty default",
            |h| {
                fs::create_dir(h.join(".reformed-agent")).unwrap();
                fs::create_dir(h.join(".reformed-agent-work")).unwrap();
            },
            ".reformed-agent-work.",
        ),
    ];
    let port = free_port();
    for (state, setup, names) in states {
        for args in [
            &["serve", "--no-open", "--port", &port][..],
            &["gateway", "run"],
        ] {
            let dir = tempfile::tempdir().unwrap();
            let sandbox = dir.path();
            setup(sandbox);
            // After the harness has made its empty policy folder.
            let mut command = unselected(sandbox, args);
            let before = tree(sandbox);
            let output = command.output().await.unwrap();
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
async fn an_explicit_home_serves_as_before_beside_upstreams() {
    let dir = tempfile::tempdir().unwrap();
    let sandbox = dir.path();
    let upstream = sandbox.join(".hermes");
    fs::create_dir(&upstream).unwrap();
    fs::write(upstream.join("config.yaml"), "model: kept\n").unwrap();
    let selected = sandbox.join("selected");
    fs::create_dir(&selected).unwrap();
    let port = free_port();
    let mut serve = unselected(sandbox, &["serve", "--no-open", "--port", &port]);
    serve.env("HERMES_HOME", &selected);
    let mut child = start(serve, &sandbox.join("serve.log")).await;
    assert_eq!(health(&port).await, 200);
    child.kill().await.unwrap();
    assert!(selected.join("config.yaml").is_file());
    assert!(!sandbox.join(".reformed-agent").exists());
    assert_eq!(tree(&upstream), [upstream.join("config.yaml")]);
}
