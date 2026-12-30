// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Exercise the published binary with an empty private profile.

use serde_json::{json, Value};
use std::net::{Ipv4Addr, TcpListener};
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

fn command(home: &Path) -> Command {
    let mut process = Command::new(env!("CARGO_BIN_EXE_reformed-turbofit"));
    process
        .env_clear()
        .current_dir(home)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("HERMES_HOME", home.join("profile"))
        .kill_on_drop(true);
    if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
        process.env(
            "LLVM_PROFILE_FILE",
            std::env::current_dir().unwrap().join(profile),
        );
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        process.env("SystemRoot", root);
    }
    process
}

fn profile(folder: &Path, port: u16, router: u16) {
    let config = json!({
        "listen_port":port, "router_port":router, "recovery_samples":2,
        "reserve_ram_mib":1024, "reserve_vram_mib":512,
        "models":[{"name":format!("local-{port}"),
            "steps":[{"preset":"writer","context":65536,"ram_mib":8192}]}]
    });
    std::fs::write(folder.join("profiles.json"), config.to_string()).unwrap();
}

#[tokio::test]
async fn check_and_usage_do_not_connect_or_write_settings() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let error = timeout(Duration::from_secs(15), command(home).output())
        .await
        .unwrap()
        .unwrap();
    assert!(!error.status.success());
    assert!(String::from_utf8(error.stderr)
        .unwrap()
        .contains("usage: reformed-turbofit"));
    let router = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    router.set_nonblocking(true).unwrap();
    profile(home, 8091, router.local_addr().unwrap().port());
    let mut check = command(home);
    check.args(["check", "profiles.json"]);
    let output = timeout(Duration::from_secs(15), check.output())
        .await
        .unwrap()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!({"models":1})
    );
    assert_eq!(
        router.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(!home.join("profile").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn non_unicode_command_is_a_usage_error_before_opening_a_profile() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let temp = tempfile::tempdir().unwrap();
    let mut invalid = command(temp.path());
    invalid
        .arg(OsStr::from_bytes(b"check\xff"))
        .arg("missing.json");
    let result = timeout(Duration::from_secs(15), invalid.output())
        .await
        .unwrap()
        .unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8(result.stderr)
        .unwrap()
        .contains("usage: reformed-turbofit"));
    assert!(!temp.path().join("profile").exists());
}

#[tokio::test]
async fn occupied_gateway_port_is_a_startup_error() {
    let temp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    profile(temp.path(), listener.local_addr().unwrap().port(), 8080);
    let mut serve = command(temp.path());
    serve.args(["serve", "profiles.json"]);
    let error = timeout(Duration::from_secs(15), serve.output())
        .await
        .unwrap()
        .unwrap();
    assert!(!error.status.success());
    assert!(!error.stderr.is_empty());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn running_service_advertises_configured_models_and_handles_termination() {
    assert_service_stops("-TERM").await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn running_service_handles_a_keyboard_interrupt() {
    assert_service_stops("-INT").await;
}

#[cfg(target_os = "linux")]
async fn assert_service_stops(signal: &str) {
    let temp = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    profile(temp.path(), port, 8080);
    let mut process = command(temp.path());
    process.args(["serve", "profiles.json"]);
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    drop(listener);
    let mut child = process.spawn().unwrap();
    let url = format!("http://127.0.0.1:{port}/v1/models");
    let list = timeout(Duration::from_secs(15), async {
        loop {
            assert!(child.try_wait().unwrap().is_none());
            if let Ok(response) = client.get(&url).send().await {
                break response.json::<Value>().await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(list["data"][0]["id"], "auto");
    assert_eq!(list["data"][1]["id"], format!("local-{port}"));
    let pid = child.id().unwrap();
    let signal = Command::new("/bin/kill")
        .arg(signal)
        .arg(pid.to_string())
        .status()
        .await
        .unwrap();
    assert!(signal.success());
    assert!(timeout(Duration::from_secs(15), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert!(!temp.path().join("profile").exists());
}
