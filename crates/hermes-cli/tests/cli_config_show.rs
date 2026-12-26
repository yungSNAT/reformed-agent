// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! `reformed config` and `reformed config show` print the settings with secret values masked.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use support::isolated_hermes;

const CONFIG: &str = r#"
model: openai:gpt-5.5
llm_providers:
  openai:
    api_key: canary-provider
    base_url: https://api.example.invalid/v1
    temperature: 0.7
platforms:
  telegram:
    enabled: true
    token: canary-platform
    some_future_setting: canary-unknown
    some_future_pin: 70615243
  ntfy:
    enabled: true
    topic: canary-topic
    allowed_users: [canary-topic]
    home_channel: canary-topic
approval:
  whitelist_commands: [deploy --token canary-command]
"#;

async fn config(sandbox: &Path, args: &[&str], reveal: Option<&str>) -> (String, String) {
    let mut command = isolated_hermes(sandbox);
    if let Some(value) = reveal {
        command.env("HERMES_ALLOW_SECRET_STDOUT", value);
    }
    let run = command.args(args).stdin(Stdio::null()).output();
    let output = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .expect("config finishes")
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn sandbox_with(config: &str) -> tempfile::TempDir {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.yaml"), config).unwrap();
    sandbox
}

#[tokio::test]
async fn config_masks_secret_and_unknown_values_and_says_so_on_stderr() {
    let sandbox = sandbox_with(CONFIG);
    for args in [&["config"][..], &["config", "show"]] {
        for reveal in [None, Some("0")] {
            let (stdout, stderr) = config(sandbox.path(), args, reveal).await;
            for secret in ["canary", "70615243"] {
                assert!(!stdout.contains(secret), "{args:?}: {stdout}");
                assert!(!stderr.contains(secret), "{args:?}: {stderr}");
            }
            let shown: Value = serde_json::from_str(&stdout).expect("stdout is JSON");
            assert_eq!(shown["model"], "openai:gpt-5.5");
            let provider = &shown["llm_providers"]["openai"];
            assert_eq!(provider["api_key"], "***");
            assert_eq!(provider["base_url"], "https://api.example.invalid/v1");
            assert_eq!(provider["temperature"], 0.7);
            let telegram = &shown["platforms"]["telegram"];
            assert_eq!(telegram["enabled"], true);
            for key in ["token", "some_future_setting", "some_future_pin"] {
                assert_eq!(telegram[key], "***", "{key}");
            }
            let notices: Vec<_> = stderr.lines().filter(|line| line.contains("***")).collect();
            assert_eq!(notices.len(), 1, "{stderr}");
            assert!(
                notices[0].contains("HERMES_ALLOW_SECRET_STDOUT=1"),
                "{stderr}"
            );
        }
    }
}

#[tokio::test]
async fn config_prints_every_value_only_when_the_environment_allows_it() {
    let sandbox = sandbox_with(CONFIG);
    let (stdout, stderr) = config(sandbox.path(), &["config", "show"], Some("1")).await;
    let shown: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        shown["llm_providers"]["openai"]["api_key"],
        "canary-provider"
    );
    assert_eq!(shown["platforms"]["telegram"]["token"], "canary-platform");
    assert!(!stderr.contains("***"), "{stderr}");
}

#[tokio::test]
async fn config_says_nothing_about_masking_when_it_masks_nothing() {
    let sandbox = sandbox_with("model: openai:gpt-5.5\n");
    let (stdout, stderr) = config(sandbox.path(), &["config"], None).await;
    assert!(!stdout.contains("***"), "{stdout}");
    assert!(!stderr.contains("***"), "{stderr}");
}
