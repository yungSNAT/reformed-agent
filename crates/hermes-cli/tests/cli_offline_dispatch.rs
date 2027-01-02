// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

#[path = "support/isolated_hermes.rs"]
mod support;

use std::path::Path;
use std::time::Duration;

use support::isolated_hermes;

// Under Windows coverage a single model query can take longer than 15 seconds.
const QUERY_TIMEOUT: Duration = Duration::from_secs(if cfg!(windows) { 30 } else { 15 });

async fn run_prune(home: &Path, flags: &[&str]) -> std::process::Output {
    tokio::time::timeout(
        Duration::from_secs(20),
        isolated_hermes(home)
            .args(["sessions", "prune", "--yes"])
            .args(flags)
            .output(),
    )
    .await
    .expect("sessions prune timed out")
    .unwrap()
}

#[tokio::test]
async fn sessions_prune_reports_failed_removals_and_keeps_successes() {
    let sandbox = tempfile::tempdir().unwrap();
    let sessions = sandbox.path().join("hermes/sessions");
    let failed = sessions.join("blocked.json");
    std::fs::create_dir_all(&failed).unwrap();
    let removed = sessions.join("removable.json");
    std::fs::write(&removed, "{}").unwrap();

    let output = run_prune(sandbox.path(), &["--older-than", "0"]).await;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(failed.is_dir());
    assert!(!removed.exists());
    assert!(stdout.contains("Pruned: removable"), "{stdout}");
    assert!(stdout.contains("Pruned 1 session(s)."), "{stdout}");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(stderr.contains("Failed to prune 1 session(s)"), "{stderr}");
    assert!(stderr.contains("blocked"), "{stderr}");
}

#[tokio::test]
async fn sessions_prune_only_offers_ended_sessions_for_confirmation() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    for id in ["live", "ended"] {
        std::fs::write(sessions.join(format!("{id}.json")), "{}").unwrap();
    }
    rusqlite::Connection::open(home.join("sessions.db"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, ended_at TEXT);
             INSERT INTO sessions VALUES ('live', NULL), ('ended', '2026-01-01');",
        )
        .unwrap();

    let preview = tokio::time::timeout(
        Duration::from_secs(20),
        isolated_hermes(sandbox.path())
            .args(["sessions", "prune", "0"])
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    .expect("prune preview timed out")
    .unwrap();
    assert!(preview.status.success(), "{preview:?}");
    let stdout = String::from_utf8_lossy(&preview.stdout);
    assert!(stdout.contains("1 session(s) match"), "{stdout}");
    assert!(stdout.contains("Cancelled."), "{stdout}");
    assert_eq!(std::fs::read_dir(&sessions).unwrap().count(), 2);

    let confirmed = run_prune(sandbox.path(), &["0"]).await;
    assert!(confirmed.status.success(), "{confirmed:?}");
    assert!(sessions.join("live.json").is_file());
    assert!(!sessions.join("ended.json").exists());
}

#[tokio::test]
async fn sessions_prune_honours_positional_and_explicit_age_cutoffs() {
    use std::fs::{File, FileTimes};
    use std::time::SystemTime;

    for args in [&["365"][..], &["--older-than", "365"]] {
        let sandbox = tempfile::tempdir().unwrap();
        let sessions = sandbox.path().join("hermes/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        for (name, days) in [("keep.json", 120), ("old.json", 400)] {
            let modified = SystemTime::now() - Duration::from_secs(days * 86_400);
            File::create(sessions.join(name))
                .unwrap()
                .set_times(FileTimes::new().set_modified(modified))
                .unwrap();
        }

        let output = run_prune(sandbox.path(), args).await;
        assert!(output.status.success(), "{output:?}");
        assert!(!sessions.join("old.json").exists(), "{output:?}");
        assert!(sessions.join("keep.json").is_file(), "{output:?}");
    }
}

#[tokio::test]
async fn sessions_prune_validates_filters_and_distinguishes_missing_from_empty() {
    let sandbox = tempfile::tempdir().unwrap();
    let invalid = run_prune(sandbox.path(), &["--source", " "]).await;
    assert_eq!(invalid.status.code(), Some(1), "{invalid:?}");
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("cannot be blank"));
    let missing = run_prune(sandbox.path(), &[]).await;
    assert!(missing.status.success(), "{missing:?}");
    assert!(String::from_utf8_lossy(&missing.stdout).contains("No sessions directory."));

    std::fs::create_dir_all(sandbox.path().join("hermes/sessions")).unwrap();
    let empty = run_prune(sandbox.path(), &[]).await;
    assert!(empty.status.success(), "{empty:?}");
    assert!(String::from_utf8_lossy(&empty.stdout).contains("0 session(s) match."));
}

#[tokio::test]
async fn sessions_prune_rejects_invalid_filters_before_removing_files() {
    let mut failures = Vec::new();
    for args in [
        &["--source", "  "][..],
        &["--source", "cron", "bad-days"],
        &["--older-than", "18446744073709551615"],
        &["--older-than", "125000000000000"],
        &["365", "--older-than", "0"],
        &["--name", "0", "365"],
        &["--id", "other", "--older-than", "0"],
        &["--session-id", "other", "--older-than", "0"],
        &["--source", "cron", "--only", "user-prompts"],
        &["--source", "cron", "--format", "json"],
        &["--source", "cron", "--output", "export.md"],
        &["--source", "cron", "--redact"],
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        let sessions = sandbox.path().join("hermes/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        let kept = sessions.join("keep.json");
        std::fs::write(&kept, r#"{"source":"cron"}"#).unwrap();
        let output = run_prune(sandbox.path(), args).await;
        if !kept.is_file() || output.status.code() != Some(1) || output.stderr.is_empty() {
            failures.push(format!("{args:?} {output:?}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[tokio::test]
async fn sessions_prune_accepts_a_trimmed_source_without_an_age_limit() {
    let sandbox = tempfile::tempdir().unwrap();
    let sessions = sandbox.path().join("hermes/sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let kept = sessions.join("keep.json");
    let removed = sessions.join("cron.json");
    std::fs::write(&kept, r#"{"source":"cli"}"#).unwrap();
    std::fs::write(&removed, r#"{"source":"cron"}"#).unwrap();
    let output = run_prune(sandbox.path(), &["--source", " Cron "]).await;
    assert!(output.status.success(), "{output:?}");
    assert!(!removed.exists());
    assert!(kept.is_file());
}

#[tokio::test]
async fn isolated_child_resolves_the_machine_policy_location() {
    let sandbox = tempfile::tempdir().unwrap();
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(sandbox.path())
            .args(["policy", "status"])
            .output(),
    )
    .await
    .expect("policy status timed out")
    .unwrap();
    assert!(output.status.success(), "policy status: {output:?}");
}

#[tokio::test]
async fn offline_oneshot_app_and_chat_stdin_print_the_model_reply() {
    use serde_json::json;
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(json!({"model": "deterministic"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "deterministic",
            "choices": [{"message": {"role": "assistant", "content": "Under the willow bridge"}, "finish_reason": "stop"}]
        })))
        .expect(2)
        .mount(&server)
        .await;

    let sandbox = tempfile::tempdir().unwrap();
    write_query_provider_config(sandbox.path(), &server.uri(), &[]);

    let mut oneshot = isolated_hermes(sandbox.path());
    oneshot
        .env("HERMES_ONESHOT_APP_RUNTIME", "1")
        .env("HTTPS_PROXY", "http://127.0.0.1:0")
        .args(["--oneshot", "Where did the heron nest?"]);
    let output = tokio::time::timeout(QUERY_TIMEOUT, oneshot.output())
        .await
        .expect("one-shot app query timed out")
        .unwrap();
    assert!(output.status.success(), "one-shot app: {output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == "Under the willow bridge"),
        "one-shot app: {output:?}"
    );

    let mut chat = isolated_hermes(sandbox.path());
    chat.env("HTTPS_PROXY", "http://127.0.0.1:0")
        .args(["chat", "--query", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = chat.spawn().unwrap();
    let mut input = child.stdin.take().unwrap();
    input
        .write_all(b"Where did the heron nest?\n")
        .await
        .unwrap();
    drop(input);
    let output = tokio::time::timeout(QUERY_TIMEOUT, child.wait_with_output())
        .await
        .expect("chat stdin query timed out")
        .unwrap();
    assert!(output.status.success(), "chat stdin: {output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .any(|line| line == "Under the willow bridge"),
        "chat stdin: {output:?}"
    );
}

#[tokio::test]
async fn chat_quiets_terminal_tracing_but_keeps_query_diagnostics() {
    let sandbox = tempfile::tempdir().expect("sandbox");
    let root = sandbox.path();
    std::fs::write(root.join("prompt.txt"), "/help").expect("query file");
    for (args, debug) in [
        (&["chat"][..], false),
        (&["chat", "--query", "/help"], true),
        (&["chat", "--query-file", "prompt.txt"], true),
        (&["chat", "-z", "/help"], true),
    ] {
        let out = isolated_hermes(root)
            .env("RUST_LOG", "debug")
            .args(args)
            .output()
            .await
            .expect("chat");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            stderr.contains("Hermes Agent starting"),
            debug,
            "{args:?}: {stderr}"
        );
    }
}

#[tokio::test]
async fn chat_sends_the_requested_skill_and_respects_ignore_rules() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model": "deterministic",
            "choices": [{"message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}]
        })))
        .expect(5)
        .mount(&server)
        .await;
    let sandbox = tempfile::tempdir().expect("sandbox");
    let root = sandbox.path();
    write_query_provider_config(root, &server.uri(), &[]);
    std::fs::write(root.join("question.txt"), "Today?").expect("query file");
    let config_path = root.join("hermes/config.yaml");
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config_path).unwrap()).unwrap();
    config["system_prompt"] = "Custom weather prompt".into();
    std::fs::write(&config_path, config.to_string()).unwrap();
    let skill = root.join("hermes/skills/forecast");
    std::fs::create_dir_all(&skill).expect("skill folder");
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: forecast\ndescription: A fixture\n---\nReport rainfall in millimetres.",
    )
    .expect("skill");
    std::fs::write(root.join("hermes/SOUL.md"), "Local soul marker").expect("soul");
    std::fs::write(root.join("AGENTS.md"), "Local rule marker").expect("rules");
    for args in [
        &["-q", "Today?"][..],
        &[
            "-q",
            "Today?",
            "--preload-skill",
            "forecast",
            "--ignore-rules",
        ],
        &["-z", "Today?", "--preload-skill", "forecast", "--yolo"],
        &["--oneshot", "Today?", "--preload-skill", "forecast"],
        &[
            "--query-file",
            "question.txt",
            "--preload-skill",
            "forecast",
        ],
    ] {
        let mut command = isolated_hermes(root);
        if args.contains(&"--oneshot") {
            // Use the same App construction as an interactive terminal.
            command.env("HERMES_ONESHOT_APP_RUNTIME", "1");
        }
        let output = tokio::time::timeout(QUERY_TIMEOUT, command.arg("chat").args(args).output())
            .await
            .expect("chat timed out")
            .expect("chat");
        assert!(output.status.success(), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).contains("YOLO mode requested"),
            args.contains(&"--yolo")
        );
    }
    let requests = server.received_requests().await.expect("requests");
    let messages = |i: usize| {
        let body: serde_json::Value = requests[i].body_json().expect("request body");
        body["messages"].to_string()
    };
    assert!(messages(0).contains("Local soul marker"));
    assert!(messages(0).contains("Local rule marker"));
    assert!(!messages(0).contains("Report rainfall in millimetres."));
    for request in &requests[1..] {
        let body: serde_json::Value = request.body_json().expect("request body");
        let turns = body["messages"].as_array().expect("messages");
        let system = turns
            .iter()
            .find(|m| m["role"] == "system")
            .expect("system message");
        let prompt = system["content"].as_str().expect("system text");
        assert_eq!(prompt.matches("Custom weather prompt").count(), 1);
        assert!(prompt.contains("Custom weather prompt\n\n[SYSTEM:"));
        assert_eq!(prompt.matches("Report rainfall in millimetres.").count(), 1);
        assert_eq!(
            turns
                .iter()
                .filter(|turn| turn["role"] == "user" && turn["content"] == "Today?")
                .count(),
            1
        );
    }
    assert!(messages(1).contains("Local soul marker"));
    assert!(!messages(1).contains("Local rule marker"));

    for (args, expected) in [
        (&["chat"][..], "requires a terminal"),
        (&["chat", "--yolo"], "does not support --yolo"),
    ] {
        let out = isolated_hermes(root).args(args).output().await.unwrap();
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected),
            "{out:?}"
        );
    }

    config["skills"] = serde_json::json!({"disabled": ["forecast"]});
    std::fs::write(&config_path, config.to_string()).expect("disabled skill");
    for (flag, name) in [
        ("-q", "missing"),
        ("-q", "forecast"),
        ("-q", "  "),
        ("-z", "missing"),
    ] {
        let out = isolated_hermes(root)
            .args([
                "chat",
                flag,
                "Today?",
                "--preload-skill",
                name,
                "--output-format=json",
            ])
            .output()
            .await
            .expect("chat");
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert!(out.stdout.is_empty(), "{out:?}");
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(
            error.contains("--preload-skill") && error.contains(name),
            "{error}"
        );
    }
}

fn write_query_provider_config(sandbox: &std::path::Path, base_url: &str, tools: &[&str]) {
    let home = sandbox.join("hermes");
    std::fs::create_dir(&home).unwrap();
    let mut config = serde_json::json!({
        "model": "local-test:deterministic",
        "tools": [],
        "streaming": {"enabled": false},
        "llm_providers": {"local-test": {
            "base_url": base_url,
            "api_key": "fixture-only",
            "discover_models": false,
            "models": {"deterministic": {}}
        }}
    });
    if !tools.is_empty() {
        config["platform_toolsets"] = serde_json::json!({"cli": tools});
    }
    std::fs::write(home.join("config.yaml"), config.to_string()).unwrap();
}

#[tokio::test]
async fn offline_subconscious_run_needs_the_terminal_app_and_leaves_queue_unchanged() {
    let sandbox = tempfile::tempdir().unwrap();
    write_query_provider_config(sandbox.path(), "http://127.0.0.1:0", &[]);
    let hermes_home = sandbox.path().join("hermes");
    let queue_dir = hermes_home.join("subconscious");
    std::fs::create_dir(&queue_dir).unwrap();
    let tasks = [
        ("rejected-note", "rejected", "low", false),
        ("garden-notes", "pending", "low", false),
        ("draft-review", "pending", "low", true),
        ("later-note", "pending", "low", false),
    ]
    .map(|(id, status, risk, requires_approval)| {
        serde_json::json!({
            "id": id,
            "source": "manual",
            "prompt": "Summarise fixture notes.",
            "score": 1.0,
            "risk": risk,
            "requires_approval": requires_approval,
            "status": status,
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z"
        })
    });
    let queue_path = queue_dir.join("queue.json");
    let saved_queue = serde_json::json!({"tasks": tasks}).to_string();
    std::fs::write(&queue_path, &saved_queue).unwrap();

    let output = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(sandbox.path())
            .args(["--oneshot", "/subconscious run 2 --dry-run profile=strict"])
            .output(),
    )
    .await
    .expect("subconscious preview timed out")
    .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        stderr.contains("/subconscious works only in the terminal app."),
        "{stderr}"
    );
    assert_eq!(std::fs::read_to_string(queue_path).unwrap(), saved_queue);
    match std::fs::read_dir(hermes_home.join("background_jobs")) {
        Ok(mut entries) => assert!(entries.next().is_none()),
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::NotFound),
    }
}

#[tokio::test]
async fn offline_chat_prints_tool_preview_and_completion() {
    use serde_json::json;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let sandbox = tempfile::tempdir().unwrap();
    let filename = "fixture-notes.txt";
    let file_marker = "Willow bridge field notes";
    let contents = format!(
        "{file_marker}\n{}\n",
        "The heron returned before dawn. ".repeat(5)
    );
    std::fs::write(sandbox.path().join(filename), &contents).unwrap();

    let server = MockServer::start().await;
    write_query_provider_config(sandbox.path(), &server.uri(), &["read_file"]);

    let prompt = "Read the supplied field notes";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(prompt))
        .and(body_string_contains(r#""name":"read_file""#))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "deterministic",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "fixture-read",
                        "type": "function",
                        "function": {
                            "name": "read_file",
                            "arguments": json!({"path": filename}).to_string()
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        })))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    let reply = "Notes read successfully.";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains(file_marker))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "deterministic",
            "choices": [{"message": {"role": "assistant", "content": reply}, "finish_reason": "stop"}]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let mut chat = isolated_hermes(sandbox.path());
    chat.env("HTTPS_PROXY", "http://127.0.0.1:0").args([
        "--allow-tools",
        "chat",
        "--query",
        prompt,
    ]);
    let output = tokio::time::timeout(QUERY_TIMEOUT, chat.output())
        .await
        .expect("query with a fixture tool timed out")
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<_> = stdout.lines().collect();
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("┊ 📖 read_file") && line.ends_with(filename)),
        "{stdout}"
    );
    assert!(
        lines.iter().any(|line| line.starts_with("┊ 📖 read_file")
            && line.contains("done:")
            && line.ends_with("...")),
        "{stdout}"
    );
    assert_eq!(lines.last(), Some(&reply), "{stdout}");
}

#[tokio::test]
async fn offline_model_completions_list_unique_providers_and_qualified_models() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    std::fs::create_dir(&home).unwrap();

    // Give every built-in provider an explicit catalogue to keep both
    // completion commands independent of credentials and live discovery.
    let mut providers = hermes_cli::model_switch::curated_provider_slugs();
    providers.push("fixture-local");
    let entries = providers
        .iter()
        .map(|provider| {
            (
                (*provider).to_string(),
                serde_json::json!({
                    "discover_models": false,
                    "models": ["fixture-model", "FIXTURE-MODEL", "second-model"]
                }),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    std::fs::write(
        home.join("config.yaml"),
        serde_json::json!({"llm_providers": entries}).to_string(),
    )
    .unwrap();

    for (flag, expected) in [
        (
            "--completion-providers",
            providers
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
        ),
        (
            "--completion-values",
            providers
                .iter()
                .flat_map(|provider| {
                    [
                        format!("{provider}:fixture-model"),
                        format!("{provider}:second-model"),
                    ]
                })
                .collect(),
        ),
    ] {
        let mut command = isolated_hermes(sandbox.path());
        command
            .args(["model", flag])
            .env("HTTPS_PROXY", "http://127.0.0.1:0");
        let output = tokio::time::timeout(Duration::from_secs(15), command.output())
            .await
            .expect("model completions timed out")
            .unwrap();
        assert!(output.status.success(), "{flag}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout.lines().collect::<Vec<_>>(), expected, "{flag}");
    }
}

#[tokio::test]
async fn offline_session_reports_handle_a_file_in_place_of_the_sessions_directory() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    std::fs::create_dir(&home).unwrap();
    let sessions = home.join("sessions");
    std::fs::write(&sessions, b"restored file").unwrap();

    let run = async |command: &mut tokio::process::Command| {
        tokio::time::timeout(Duration::from_secs(15), command.output())
            .await
            .expect("session command timed out")
            .unwrap()
    };
    let reports: &[(&[&str], &[&str])] = &[
        (&["sessions", "list"], &["No saved sessions."]),
        (&["sessions", "browse"], &["No sessions found."]),
        (
            &["sessions", "stats"],
            &["Total sessions: 0", "Total size:     0 KB"],
        ),
        (
            &["insights", "--days", "7"],
            &["Sessions:       0", "Messages:       0"],
        ),
    ];
    for &(args, expected) in reports {
        let output = run(isolated_hermes(sandbox.path()).args(args)).await;
        assert!(output.status.success(), "{args:?}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        for line in expected {
            assert!(stdout.lines().any(|row| row.trim() == *line), "{stdout}");
        }
    }

    let export = sandbox.path().join("export.json");
    let previous = br#"[{"id":"prior-session"}]"#;
    std::fs::write(&export, previous).unwrap();
    let output = run(isolated_hermes(sandbox.path())
        .args(["sessions", "export", "--format", "json", "--output"])
        .arg(&export))
    .await;
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Failed to read sessions directory"),
        "{stderr}"
    );
    assert_eq!(std::fs::read(export).unwrap(), previous);
    assert_eq!(std::fs::read(sessions).unwrap(), b"restored file");
}

#[tokio::test]
async fn offline_insights_counts_recent_sessions_for_the_selected_source() {
    use serde_json::json;
    use std::fs::{self, FileTimes, OpenOptions};
    use std::time::SystemTime;

    let sandbox = tempfile::tempdir().unwrap();
    let mut command = isolated_hermes(sandbox.path());
    command.args(["insights", "--days", "7", "--source", "cli"]);
    let empty = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .expect("insights without sessions timed out")
        .unwrap();
    assert!(empty.status.success(), "{empty:?}");
    assert!(String::from_utf8_lossy(&empty.stdout).contains("No sessions directory found."));

    let sessions = sandbox.path().join("hermes/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let first = json!({
        "source": "cli",
        "model": "fixture-model",
        "messages": [{"role": "user", "content": "Record one sample"}],
        "usage": {"input_tokens": 6, "output_tokens": 3, "cost": 12.5}
    });
    let second = json!({
        "source": "cli",
        "model": "fixture-model",
        "messages": [
            {"role": "user", "content": "Read the sample"},
            {"role": "assistant", "content": "One sample"}
        ],
        "usage": {"output_tokens": 5}
    });
    let ignored = json!({
        "source": "telegram",
        "model": "ignored-model",
        "usage": {"input_tokens": 100, "output_tokens": 100}
    });
    for (name, session) in [
        ("first.json", &first),
        ("second.json", &second),
        (
            "unknown-source.json",
            &json!({"model": "unknown-source-model"}),
        ),
        ("other-source.json", &ignored),
        ("old.json", &first),
        ("notes.txt", &first),
    ] {
        fs::write(sessions.join(name), session.to_string()).unwrap();
    }
    let old = SystemTime::now() - Duration::from_secs(14 * 24 * 60 * 60);
    OpenOptions::new()
        .write(true)
        .open(sessions.join("old.json"))
        .unwrap()
        .set_times(FileTimes::new().set_modified(old))
        .unwrap();
    fs::write(sessions.join("malformed.json"), "{").unwrap();
    fs::create_dir(sessions.join("directory.json")).unwrap();

    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .expect("insights report timed out")
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    for expected in [
        "Usage Insights (last 7 days)",
        "Filter: source=cli",
        "Sessions:       2",
        "Messages:       3",
        "Input tokens:   6",
        "Output tokens:  8",
        "Total tokens:   14",
        "Estimated cost: $0.1250",
        "Averages per session:",
        "Messages: 1.5",
        "Tokens:   7",
    ] {
        assert!(
            text.lines().any(|line| line.trim_start() == expected),
            "missing {expected:?} in {text}"
        );
    }
    let model = text
        .lines()
        .find(|line| line.starts_with("  fixture-model"))
        .unwrap();
    assert!(model
        .split_whitespace()
        .eq(["fixture-model", "2", "session(s)"]));
    assert!(!text.contains("ignored-model"));
    assert!(!text.contains("unknown-source-model"));
}

#[tokio::test]
async fn offline_dump_exports_the_selected_snapshot_and_reports_output_errors() {
    use serde_json::{json, Value};
    use std::fs::{self, FileTimes, OpenOptions};
    use std::time::SystemTime;

    let sandbox = tempfile::tempdir().unwrap();
    let sessions = sandbox.path().join("hermes/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let requested = sessions.join("fixture.json");
    fs::write(
        &requested,
        json!({
            "session_info": {
                "session_id": "fixture-session",
                "model": "fixture:local"
            },
            "messages": [
                {"role": "System", "content": "Keep the sample local"},
                {"role": "User", "content": "Summarise the sample"}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let earlier = SystemTime::now() - Duration::from_secs(60);
    OpenOptions::new()
        .write(true)
        .open(requested)
        .unwrap()
        .set_times(FileTimes::new().set_modified(earlier))
        .unwrap();
    fs::write(
        sessions.join("newer.json"),
        json!({
            "session_info": {"session_id": "newer-session"},
            "messages": [{"role": "User", "content": "A different sample"}]
        })
        .to_string(),
    )
    .unwrap();

    let saved = sandbox.path().join("exports/session.json");
    let mut command = isolated_hermes(sandbox.path());
    command.args(["dump", "fixture"]).arg(&saved);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .expect("session dump timed out")
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).starts_with("Wrote dump to "));
    let contents = fs::read(&saved).unwrap();
    let export: Value = serde_json::from_slice(&contents).unwrap();
    assert_eq!(export["session_id"], "fixture-session");
    assert_eq!(export["resolved_id"], "fixture");
    assert_eq!(export["model"], "fixture:local");
    assert_eq!(export["system_prompt"], "Keep the sample local");
    assert_eq!(export["messages"][1]["content"], "Summarise the sample");

    for (target, diagnostic) in [
        (
            saved.join("blocked.json"),
            "Failed to create dump output directory",
        ),
        (sandbox.path().join("exports"), "Failed to write dump"),
    ] {
        let mut command = isolated_hermes(sandbox.path());
        command.args(["dump", "fixture"]).arg(target);
        let output = tokio::time::timeout(Duration::from_secs(15), command.output())
            .await
            .expect("session dump failure timed out")
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(diagnostic), "{stderr}");
    }
    assert_eq!(fs::read(saved).unwrap(), contents);
}

#[tokio::test]
async fn offline_systems_replay_reports_damaged_traces_and_exports_json() {
    let sandbox = tempfile::tempdir().unwrap();
    let replay = sandbox.path().join("hermes/logs/replay");
    std::fs::create_dir_all(&replay).unwrap();
    std::fs::write(
        replay.join("damaged.jsonl"),
        concat!(
            "{\"seq\":1,\"event_hash\":\"first\"}\n",
            "incomplete fixture record\n",
            "{\"seq\":3,\"prev_hash\":\"missing\",\"event_hash\":\"third\"}\n",
        ),
    )
    .unwrap();
    std::fs::write(replay.join("notes.txt"), "Local fixture notes").unwrap();

    let mut command = isolated_hermes(sandbox.path());
    command.args(["systems", "replay", "--output", "reports/replay.json"]);
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .expect("systems replay timed out")
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Replay trace logs: 1 file(s)"), "{text}");
    assert!(
        text.lines()
            .any(|line| { line.contains("damaged.jsonl entries=2 parse_errors=1 chain_breaks=1") }),
        "{text}"
    );

    let report_path = sandbox.path().join("reports/replay.json");
    let report_bytes = std::fs::read(&report_path).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&report_bytes).unwrap();
    assert_eq!(report["kind"], "hermes.replay.report");
    assert_eq!(report["passed"], false);
    assert_eq!(report["log_count"], 1);
    let logs = report["logs"].as_array().unwrap();
    assert_eq!(logs.len(), 1);
    let log = &logs[0];
    assert!(std::path::Path::new(log["path"].as_str().unwrap()).ends_with("damaged.jsonl"));
    assert_eq!(log["entries"], 2);
    assert_eq!(log["parse_errors"], 1);
    assert_eq!(log["chain_breaks"], 1);
    assert_eq!(log["first_seq"], 1);
    assert_eq!(log["last_seq"], 3);

    let mut blocked = isolated_hermes(sandbox.path());
    blocked.args([
        "systems",
        "replay",
        "--output",
        "reports/replay.json/nested.json",
    ]);
    let failure = tokio::time::timeout(Duration::from_secs(15), blocked.output())
        .await
        .expect("systems replay with blocked output timed out")
        .unwrap();
    assert_eq!(failure.status.code(), Some(1), "{failure:?}");
    let error = String::from_utf8(failure.stderr).unwrap();
    assert!(
        error
            .replace('\\', "/")
            .contains("mkdir reports/replay.json"),
        "{error}"
    );
    assert_eq!(std::fs::read(report_path).unwrap(), report_bytes);
}

#[tokio::test]
async fn offline_systems_rejects_unknown_topics_without_creating_reports() {
    let sandbox = tempfile::tempdir().unwrap();
    for (action, label) in [
        ("agent-card", "agent-card"),
        ("mcp", "MCP"),
        ("acp", "ACP"),
        ("handoff", "handoff"),
        ("provenance", "provenance"),
    ] {
        let mut command = isolated_hermes(sandbox.path());
        command.args([
            "systems",
            action,
            "fixture-unknown",
            "--json",
            "--output",
            "reports/result.json",
        ]);
        let result = tokio::time::timeout(Duration::from_secs(15), command.output())
            .await
            .expect("systems validation timed out")
            .unwrap();
        assert_eq!(result.status.code(), Some(1), "{action}: {result:?}");
        assert!(result.stdout.is_empty(), "{action}: {result:?}");
        let stderr = String::from_utf8(result.stderr).unwrap();
        assert!(
            stderr.contains(&format!("unknown {label} action 'fixture-unknown'")),
            "{stderr}"
        );
        assert!(!sandbox.path().join("reports").exists());
    }
}

#[tokio::test]
async fn offline_pairing_approves_masks_and_revokes_a_disposable_device() {
    use hermes_cli::pairing_store::{PairedDevice, PairingStatus, PairingStore};

    let root = tempfile::tempdir().unwrap();
    let store = PairingStore::new(root.path().join("hermes/pairing.json"));
    let run_pairing = |args: &[&str]| {
        let mut command = isolated_hermes(root.path());
        command.arg("pairing").args(args);
        async move {
            tokio::time::timeout(Duration::from_secs(15), command.output())
                .await
                .expect("pairing command timed out")
                .expect("pairing command should run")
        }
    };

    let empty = run_pairing(&[]).await;
    assert!(empty.status.success());
    assert!(String::from_utf8_lossy(&empty.stdout).contains("No paired devices."));

    let devices = ["fixture-device", "fixture-expired"].map(|id| PairedDevice {
        device_id: id.to_string(),
        name: None,
        status: PairingStatus::Pending,
        created_at: "2026-01-01T00:00:00Z".to_string(),
        last_seen: None,
        shared_secret: None,
    });
    store.save(&devices).unwrap();

    let missing = run_pairing(&["approve"]).await;
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("Missing --device-id"));
    assert_eq!(store.list().unwrap()[0].status, PairingStatus::Pending);

    for action in ["approve", "revoke"] {
        let rejected = run_pairing(&[action, "--device-id", "unknown"]).await;
        assert_eq!(rejected.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("Device 'unknown' not found"));
        assert_eq!(store.list().unwrap()[0].status, PairingStatus::Pending);
    }

    let approved = run_pairing(&["approve", "--device-id", "fixture-device"]).await;
    assert!(approved.status.success());
    let saved = store.list().unwrap();
    assert_eq!(saved[0].device_id, "fixture-device");
    assert_eq!(saved[0].status, PairingStatus::Approved);
    let secret = saved[0].shared_secret.as_deref().unwrap();
    let stdout = String::from_utf8_lossy(&approved.stdout);
    let masked = hermes_core::secret_values::mask_secret(secret);
    assert!(stdout.contains("Device 'fixture-device' approved."));
    assert!(stdout
        .lines()
        .any(|line| line.trim() == format!("Shared secret: {masked}")));
    assert!(!stdout.contains(secret));
    assert!(!String::from_utf8_lossy(&approved.stderr).contains(secret));

    let cleared = run_pairing(&["clear-pending"]).await;
    assert!(cleared.status.success());
    assert!(String::from_utf8_lossy(&cleared.stdout).contains("Cleared 1 pending pairing request"));
    let saved = store.list().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].device_id, "fixture-device");
    assert_eq!(saved[0].status, PairingStatus::Approved);

    let revoked = run_pairing(&["revoke", "--device-id", "fixture-device"]).await;
    assert!(revoked.status.success());
    assert!(String::from_utf8_lossy(&revoked.stdout).contains("Device 'fixture-device' revoked."));
    let saved = store.list().unwrap();
    assert_eq!(saved[0].status, PairingStatus::Revoked);
    assert!(saved[0].shared_secret.is_none());

    let list = run_pairing(&["list"]).await;
    assert!(list.status.success());
    let stdout = String::from_utf8_lossy(&list.stdout);
    assert!(stdout
        .lines()
        .any(|line| line.contains("fixture-device") && line.contains("revoked")));
    assert!(!stdout.contains("fixture-expired"));
}

async fn import_history(sandbox: &Path, source: &Path, profile: &Path) -> std::process::Output {
    let mut command = isolated_hermes(sandbox);
    command
        .arg("import-hermes-sessions")
        .arg(source)
        .arg("--profile-dir")
        .arg(profile);
    tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn offline_hermes_export_import_publishes_only_valid_history() {
    const EXPORT: &str =
        include_str!("../../hermes-parity-tests/fixtures/session_import/hermes_export.jsonl");
    let sandbox = tempfile::tempdir().unwrap();
    let source = sandbox.path().join("export.jsonl");
    let profile = sandbox.path().join("imported");

    std::fs::write(&source, format!("{}\n{{}}\n", EXPORT.trim_end())).unwrap();
    let rejected = import_history(sandbox.path(), &source, &profile).await;
    assert_eq!(rejected.status.code(), Some(1), "{rejected:?}");
    assert!(String::from_utf8_lossy(&rejected.stderr)
        .contains("Hermes export line 3: invalid session record"));
    assert!(!profile.exists());

    std::fs::write(&source, EXPORT).unwrap();
    let accepted = import_history(sandbox.path(), &source, &profile).await;
    assert!(accepted.status.success(), "{accepted:?}");
    let stdout = String::from_utf8_lossy(&accepted.stdout);
    assert!(stdout.contains("Imported 2 sessions with 5 active messages"));
    assert!(stdout.contains("Excluded 2 inactive or metadata rows"));
    assert!(profile.join("sessions.db").is_file());
    let history = hermes_agent::SessionPersistence::new(&profile)
        .load_session("20261109_103200_c0ffeed1")
        .unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].content.as_deref(), Some("Continue the notes."));
    assert!(!sandbox.path().join("hermes").exists());
}

#[tokio::test]
async fn offline_hermes_import_validates_recorded_turns_before_publishing() {
    use hermes_core::MessageRole::{Assistant, Tool, User};
    use serde_json::json;

    let sandbox = tempfile::tempdir().unwrap();
    let source = sandbox.path().join("recorded.jsonl");
    let profile = sandbox.path().join("imported");
    let directory = import_history(sandbox.path(), sandbox.path(), &profile).await;
    assert_eq!(directory.status.code(), Some(1), "{directory:?}");
    assert!(
        String::from_utf8_lossy(&directory.stderr).contains("Hermes export must be a regular file")
    );
    assert!(!profile.exists());

    let user = json!({"role": "user", "content": "Find my note."});
    let call = json!({"id": "note_1", "name": "note_lookup", "arguments": "{}"});
    let assistant = json!({"role": "assistant", "tool_calls": [call]});
    let recorded = json!({"id": "recorded", "started_at": 1, "messages": [
        user, assistant, {"role": "tool", "tool_call_id": "note_1", "content": "Blue notebook."},
        {"role": "assistant", "content": "Discarded draft.", "active": false}
    ]});
    for (messages, reason) in [
        (
            json!([{"role": "user", "content": "Note", "active": "false"}]),
            "invalid active flag",
        ),
        (
            json!([{"role": "assistant", "tool_calls": [{"id": "", "name": "note_lookup", "arguments": "{}"}]}]),
            "tool call missing ID or function name",
        ),
        (
            json!([{"role": "tool", "content": "Note"}]),
            "tool result missing call ID",
        ),
        (
            json!([{"role": "tool", "tool_call_id": "note_1"}]),
            "tool result missing text content",
        ),
        (
            json!([{"role": "user", "content": ""}]),
            "active message missing text or tool calls",
        ),
        (
            json!([{"role": "user", "content": "Note", "tool_calls": [call]}]),
            "tool calls must come from an assistant",
        ),
        (
            json!([assistant, user]),
            "tool call missing a result before the next turn",
        ),
        (
            json!([{"role": "assistant", "tool_calls": [call, call]}]),
            "duplicate tool call ID",
        ),
    ] {
        let invalid = json!({"id": "invalid", "started_at": 2, "messages": messages});
        std::fs::write(&source, format!("{recorded}\n{invalid}\n")).unwrap();
        let output = import_history(sandbox.path(), &source, &profile).await;
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains(&format!("Hermes export line 2: {reason}")),
            "{output:?}"
        );
        assert!(
            !profile.exists(),
            "published the valid prefix before reporting {reason}"
        );
    }

    std::fs::write(&source, recorded.to_string()).unwrap();
    let output = import_history(sandbox.path(), &source, &profile).await;
    assert!(output.status.success(), "{output:?}");
    let summary = String::from_utf8_lossy(&output.stdout);
    assert!(summary.contains("Imported 1 sessions with 3 active messages"));
    assert!(summary.contains("Excluded 1 inactive or metadata rows"));
    let history = hermes_agent::SessionPersistence::new(&profile)
        .load_session("recorded")
        .unwrap();
    let [request, reply, result] = history.as_slice() else {
        panic!("expected three active messages");
    };
    assert_eq!(
        (request.role, reply.role, result.role),
        (User, Assistant, Tool)
    );
    assert_eq!(request.content.as_deref(), Some("Find my note."));
    let calls = reply.tool_calls.as_deref().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "note_1");
    assert_eq!(calls[0].function.name, "note_lookup");
    assert_eq!(calls[0].function.arguments, "{}");
    assert_eq!(result.tool_call_id.as_deref(), Some(calls[0].id.as_str()));
    assert_eq!(result.content.as_deref(), Some("Blue notebook."));
}

#[tokio::test]
async fn offline_cli_rejects_two_explicit_homes_before_creating_either() {
    let sandbox = tempfile::tempdir().unwrap();
    let custom_home = sandbox.path().join("custom");
    let mut command = isolated_hermes(sandbox.path());
    command
        .args(["--profile", "office", "--config-dir"])
        .arg(&custom_home)
        .arg("status");
    let rejected = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(1), "{rejected:?}");
    assert!(String::from_utf8_lossy(&rejected.stderr)
        .contains("--profile and --config-dir each choose the home"));
    assert!(!custom_home.exists());
    assert!(!sandbox.path().join("hermes").exists());
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn offline_up_explains_linux_service_fallback_and_dry_run() {
    for (args, expected) in [
        (
            &["up", "--dry-run", "--force"][..],
            [
                "service install/start is not implemented for this platform",
                "Dry-run: would ensure the gateway service is installed",
            ],
        ),
        (
            &["up"][..],
            [
                "use `reformed gateway start` for foreground runtime",
                "Use `reformed logs --follow` for runtime logs.",
            ],
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            isolated_hermes(root.path()).args(args).output(),
        )
        .await
        .expect("up command timed out")
        .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("Reformed Agent up"), "{stdout}");
        for line in expected {
            assert!(stdout.contains(line), "{stdout}");
        }
        assert!(!root.path().join("hermes/gateway.lock").exists());
    }
}

#[tokio::test]
async fn offline_plugin_toggle_persists_general_and_provider_choices() {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;

    let root = tempfile::tempdir().unwrap();
    let plugins = root.path().join("hermes/plugins");
    let general = plugins.join("fixture-general");
    let provider_a = plugins.join("fixture-provider-a");
    let provider_b = plugins.join("fixture-provider-b");
    for (dir, name, kind) in [
        (&general, "fixture-general", ""),
        (&provider_a, "fixture-provider-a", "kind: exclusive\n"),
        (&provider_b, "fixture-provider-b", "kind: exclusive\n"),
    ] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("plugin.yaml"),
            format!("name: {name}\nversion: '1.0'\ndescription: Offline fixture\n{kind}"),
        )
        .unwrap();
    }
    let general_marker = general.join(".disabled");
    let marker_a = provider_a.join(".disabled");
    let marker_b = provider_b.join(".disabled");
    std::fs::write(&marker_b, "").unwrap();

    for (input, general_disabled, message) in [
        ("1\n3\n", true, "Updated plugin state:"),
        ("1\n1\n", false, "keeping provider state unchanged"),
    ] {
        let child = isolated_hermes(root.path())
            .arg("plugins")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = tokio::time::timeout(Duration::from_secs(15), async {
            let mut child = child;
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(input.as_bytes()).await.unwrap();
            drop(stdin);
            child.wait_with_output().await.unwrap()
        })
        .await
        .expect("plugin toggle timed out");
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("General Plugins"), "{stdout}");
        assert!(stdout.contains("Provider Plugins"), "{stdout}");
        assert!(stdout.contains(message), "{stdout}");
        assert_eq!(general_marker.is_file(), general_disabled);
        assert!(marker_a.is_file());
        assert!(!marker_b.exists());
    }
}

#[cfg(unix)]
#[tokio::test]
async fn offline_backup_and_import_round_trip_a_disposable_profile() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let source_home = source.path().join("hermes");
    let target_home = target.path().join("hermes");
    let relative = std::path::Path::new("notes").join("fixture.txt");
    let contents = b"Local backup fixture\n";
    std::fs::create_dir_all(source_home.join("notes")).unwrap();
    std::fs::write(source_home.join(&relative), contents).unwrap();

    let archive = source.path().join("profile.tar.gz");
    let backup = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(source.path())
            .arg("backup")
            .arg(&archive)
            .output(),
    )
    .await
    .expect("backup timed out")
    .unwrap();
    assert!(backup.status.success(), "{backup:?}");
    assert!(String::from_utf8_lossy(&backup.stdout).contains("Backup complete"));
    assert!(archive.is_file());

    let restored = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(target.path())
            .arg("import")
            .arg(&archive)
            .output(),
    )
    .await
    .expect("import timed out")
    .unwrap();
    assert!(restored.status.success(), "{restored:?}");
    assert!(String::from_utf8_lossy(&restored.stdout).contains("Import complete"));
    assert_eq!(
        std::fs::read(target_home.join(&relative)).unwrap(),
        contents
    );

    let missing = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(target.path())
            .arg("import")
            .arg(target.path().join("missing.tar.gz"))
            .output(),
    )
    .await
    .expect("missing archive check timed out")
    .unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("Backup archive not found"));
    assert_eq!(std::fs::read(target_home.join(relative)).unwrap(), contents);
}

#[tokio::test]
async fn offline_import_lists_home_files_left_out_because_of_links() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    let outside = sandbox.path().join("dotfiles");
    for dir in [&home, &outside] {
        std::fs::create_dir(dir).unwrap();
    }
    std::fs::write(outside.join("SKILL.md"), "{}").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        std::fs::write(outside.join("config.yaml"), "{}").unwrap();
        symlink(outside.join("config.yaml"), home.join("config.yaml")).unwrap();
        symlink(&outside, home.join("skills")).unwrap();
    }
    // Unlike a file link, a junction needs no elevation.
    #[cfg(windows)]
    assert!(std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([home.join("skills"), outside.clone()])
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap()
        .success());

    let mut members = vec!["skills/SKILL.md", "desktop_admissions.db", "notes.txt"];
    if cfg!(unix) {
        members.insert(0, "config.yaml");
    }
    let archive = sandbox.path().join("profile.tar.gz");
    let file = std::fs::File::create(&archive).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(file, Default::default()));
    for name in members {
        let mut header = tar::Header::new_gnu();
        header.set_mode(0o600);
        header.set_size(8);
        tar.append_data(&mut header, format!("hermes/{name}"), &b"archived"[..])
            .unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();

    let restored = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(sandbox.path())
            .arg("import")
            .arg(&archive)
            .output(),
    )
    .await
    .expect("import timed out")
    .unwrap();
    assert!(restored.status.success(), "{restored:?}");
    let stdout = String::from_utf8_lossy(&restored.stdout);
    assert!(stdout.contains("Import complete. 1 files"), "{stdout}");
    assert!(stdout.contains("home files that are links"), "{stdout}");
    let listed: Vec<_> = stdout
        .lines()
        .filter_map(|line| line.strip_prefix("  - "))
        .collect();
    let expected: &[&str] = if cfg!(unix) {
        &["hermes/config.yaml", "hermes/skills/SKILL.md"]
    } else {
        &["hermes/skills/SKILL.md"]
    };
    assert_eq!(listed, expected);
    for entry in std::fs::read_dir(&outside).unwrap() {
        assert_eq!(std::fs::read(entry.unwrap().path()).unwrap(), b"{}");
    }
    assert_eq!(std::fs::read(home.join("notes.txt")).unwrap(), b"archived");
}

#[tokio::test]
async fn offline_status_reports_route_health_and_local_state() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    let logs = home.join("logs");
    let route_health = logs.join("route-health.json");
    let status = || async {
        let output = tokio::time::timeout(
            Duration::from_secs(10),
            isolated_hermes(sandbox.path())
                .env("HERMES_TOOL_POLICY_MODE", "audit")
                .env("HERMES_TOOL_POLICY_PRESET", "strict")
                .arg("status")
                .output(),
        )
        .await
        .expect("status timed out")
        .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    assert!(status().await.contains("Route health: (not generated)"));

    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(&route_health, "fixture invalid JSON").unwrap();
    assert!(status()
        .await
        .contains("Route health: unavailable (failed to parse"));

    std::fs::write(
        &route_health,
        r#"{"summary":{"overall":"healthy","entries":2,"average_score":0.85}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join("config.yaml"),
        "model: openai:gpt-4o-mini\nplatforms:\n  api_server:\n    enabled: true\n",
    )
    .unwrap();
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(sessions.join("fixture.json"), "{}").unwrap();
    let profiles = home.join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(profiles.join("sample.yml"), "{}").unwrap();
    std::fs::write(profiles.join("ignored.txt"), "not a profile").unwrap();

    let summary = status().await;
    for expected in [
        "Model:   openai:gpt-4o-mini",
        "Platforms: api_server",
        "Tool policy: mode=audit preset=strict",
        "Route health: overall=healthy entries=2 avg_score=0.850",
        "Saved sessions: 1",
        "Profiles: sample",
    ] {
        assert!(
            summary.lines().any(|line| line.starts_with(expected)),
            "{summary}"
        );
    }
    assert!(!summary.contains("ignored"));
}

#[tokio::test]
async fn offline_sessions_repair_preserves_a_backup_and_restores_search() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    let persistence = hermes_agent::SessionPersistence::new(&home);
    let repair = || async {
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            isolated_hermes(sandbox.path())
                .args(["sessions", "repair"])
                .output(),
        )
        .await
        .expect("sessions repair timed out")
        .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };

    assert!(repair().await.contains("nothing to repair"));
    let messages = [
        hermes_core::Message::user("Can you find the fixture?"),
        hermes_core::Message::assistant("The orchard is in the fixture."),
    ];
    persistence
        .persist_session("repair-fixture", &messages, None, None, None, None)
        .unwrap();
    let path = persistence.db_path();
    {
        let connection = rusqlite::Connection::open(path).unwrap();
        connection
            .execute_batch("PRAGMA writable_schema=ON")
            .unwrap();
        let duplicates = connection
            .execute(
                "INSERT INTO sqlite_master (type, name, tbl_name, rootpage, sql)
                 SELECT type, name, tbl_name, rootpage, sql
                 FROM sqlite_master
                 WHERE name = 'messages_fts'",
                [],
            )
            .unwrap();
        assert_eq!(duplicates, 1);
    }
    let reason = persistence.db_health_error().unwrap();
    assert!(hermes_agent::SessionPersistence::is_malformed_db_error_message(&reason));
    let original = std::fs::read(path).unwrap();

    let repaired = repair().await;
    assert!(repaired.contains("Repaired sessions.db (strategy: dedup_schema)."));
    let backup = repaired
        .lines()
        .find_map(|line| line.strip_prefix("Backup: "))
        .map(std::path::Path::new)
        .unwrap();
    assert_eq!(backup.parent(), Some(home.as_path()));
    assert_eq!(std::fs::read(backup).unwrap(), original);
    assert!(repair().await.contains("opens cleanly; no repair needed"));

    let connection = rusqlite::Connection::open(path).unwrap();
    let content: String = connection
        .query_row(
            "SELECT content FROM messages_fts WHERE messages_fts MATCH 'orchard'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(content, "The orchard is in the fixture.");
}

#[cfg(unix)]
#[tokio::test]
async fn offline_legacy_migration_preserves_existing_files_and_allows_cleanup_to_be_cancelled() {
    let sandbox = tempfile::tempdir().unwrap();
    let source = sandbox.path().join(".openclaw");
    let target = sandbox.path().join("hermes");
    let profile = sandbox.path().join(".bashrc");
    let shell_config = "alias openclaw='echo fixture'\n";
    std::fs::create_dir_all(source.join("skills/fixture")).unwrap();
    std::fs::create_dir(&target).unwrap();
    std::fs::write(source.join("USER.md"), "Legacy user fixture\n").unwrap();
    std::fs::write(source.join("SOUL.md"), "Legacy personality\n").unwrap();
    std::fs::write(source.join("skills/fixture/SKILL.md"), "A fixture skill\n").unwrap();
    std::fs::write(target.join("SOUL.md"), "Current personality\n").unwrap();
    std::fs::write(&profile, shell_config).unwrap();

    for (action, expected) in [
        ("status", "Shell config references found:"),
        ("migrate", "Migration complete:"),
        ("cleanup", "Cleanup cancelled."),
    ] {
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            isolated_hermes(sandbox.path())
                .args(["claw", action])
                .stdin(std::process::Stdio::null())
                .output(),
        )
        .await
        .expect("legacy command timed out")
        .unwrap();
        assert!(output.status.success(), "{action}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains(expected), "{action}: {stdout}");
        if action == "cleanup" {
            assert!(stdout.contains("~3 file(s)"), "{stdout}");
        }
    }
    assert_eq!(std::fs::read_to_string(profile).unwrap(), shell_config);
    assert_eq!(
        std::fs::read_to_string(source.join("USER.md")).unwrap(),
        "Legacy user fixture\n"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("USER.md")).unwrap(),
        "Legacy user fixture\n"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("SOUL.md")).unwrap(),
        "Current personality\n"
    );
    assert_eq!(
        std::fs::read_to_string(target.join("skills/openclaw-imports/fixture/SKILL.md")).unwrap(),
        "A fixture skill\n"
    );
}

async fn tool_command(root: &Path, args: &[&str]) -> std::process::Output {
    tokio::time::timeout(
        QUERY_TIMEOUT,
        isolated_hermes(root).arg("tools").args(args).output(),
    )
    .await
    .expect("tools timed out")
    .expect("run tools")
}

#[tokio::test]
async fn tool_toggles_reject_unmatched_names_without_saving() {
    let root = tempfile::tempdir().expect("sandbox");
    let home = root.path().join("hermes");
    std::fs::create_dir(&home).expect("home");
    let path = home.join("config.yaml");
    let saved = b"tools_config:\n  disabled: [todo]\nplatform_toolsets:\n  discord: []\n";
    std::fs::write(&path, saved).expect("config");
    for args in [
        &["disable", "web"][..],
        &["disable", "web_searhc"],
        &["enable", "web_searhc"],
        &["disable", "todo", "--platform", "telegrma"],
        &["enable", "todo", "--platform", "telegram"],
        &["enable", "read_file", "--platform", "discord"],
        &["enable", "clarify", "--platform", "cron"],
    ] {
        let output = tool_command(root.path(), args).await;
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(!output.stderr.is_empty());
        assert_eq!(std::fs::read(&path).expect("saved config"), saved);
    }
}

#[tokio::test]
async fn tool_toggles_on_cron_apply_to_new_jobs() {
    let root = tempfile::tempdir().expect("sandbox");
    let home = root.path().join("hermes");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(
        home.join("config.yaml"),
        "platform_toolsets:\n  cron: [web]\n",
    )
    .unwrap();
    for args in [
        ["enable", "read_file", "--platform", "cron"],
        ["disable", "web_search", "--platform", "cron"],
    ] {
        let result = tool_command(root.path(), &args).await;
        assert!(result.status.success(), "{result:?}");
    }
    let listing = tool_command(root.path(), &["list", "--platform", "cron"]).await;
    assert!(listing.status.success());
    let listing = String::from_utf8_lossy(&listing.stdout);
    assert!(listing.contains("read_file [enabled]"));
    assert!(listing.contains("web_search [disabled]"));
    let result = isolated_hermes(root.path())
        .args(["cron", "create", "--prompt", "offline"])
        .output()
        .await
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let entry = std::fs::read_dir(home.join("cron"))
        .unwrap()
        .flatten()
        .find(|e| e.path().extension().is_some_and(|ext| ext == "json"))
        .expect("saved job");
    let job: serde_json::Value =
        serde_json::from_slice(&std::fs::read(entry.path()).unwrap()).unwrap();
    assert_eq!(
        job["owner"]["tool_scope"],
        serde_json::json!(["read_file", "web_crawl", "web_extract"])
    );
}

#[tokio::test]
async fn tool_toggles_affect_only_the_requested_platform() {
    let root = tempfile::tempdir().expect("sandbox");
    let home = root.path().join("hermes");
    std::fs::create_dir(&home).expect("home");
    std::fs::write(
        home.join("config.yaml"),
        "platform_toolsets:\n  cli: [core]\n  telegram: [core]\n",
    )
    .expect("config");
    for (args, expected) in [
        (&["disable", "todo", "--platform", "tg"][..], "telegram"),
        (&["list", "--platform", "telegram"], "todo [disabled]"),
        (&["list", "--platform", "tg", "--summary"], "disabled: todo"),
        (&["enable", "todo"], "in global settings"),
        (&["list", "--platform", "tg"], "todo [disabled]"),
        (&["list"], "todo [enabled]"),
        (&["enable", "todo", "--platform", "telegram"], "telegram"),
        (&["list", "--platform", "tg"], "todo [enabled]"),
        (
            &["enable", "browser"],
            "toolset 'browser' in global settings",
        ),
        (&["list"], "browser_navigate [enabled]"),
        (
            &["list", "--platform", "telegram"],
            "browser_navigate [disabled]",
        ),
        (&["disable", "todo"], "in global settings"),
        (&["list", "--platform", "tg"], "todo [disabled]"),
    ] {
        let out = tool_command(root.path(), args).await;
        assert!(out.status.success(), "{args:?}: {out:?}");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(expected), "{args:?}: {text}");
    }
}

#[tokio::test]
async fn offline_tool_toggles_persist_without_duplicate_config_entries() {
    let root = tempfile::tempdir().unwrap();
    let config_path = root.path().join("hermes/config.yaml");
    for (args, expected) in [
        (&["tools", "list", "--summary"][..], "enabled: (none)"),
        (&["tools", "disable", "todo"], "Disabled tool 'todo'"),
        (&["tools", "disable", "todo"], "Disabled tool 'todo'"),
        (&["tools", "list"], "todo [disabled]"),
        (
            &["tools", "list", "--platform", "telegram", "--summary"],
            "Tool summary (platform=telegram)",
        ),
        (&["tools", "enable", "todo"], "Enabled tool 'todo'"),
        (&["tools", "enable", "todo"], "Enabled tool 'todo'"),
        (&["tools", "list"], "todo [enabled]"),
    ] {
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            isolated_hermes(root.path()).args(args).output(),
        )
        .await
        .expect("tool configuration command timed out")
        .unwrap();
        assert!(output.status.success(), "{args:?}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(stdout.contains(expected), "{args:?}: {stdout}");
        if args.get(1) == Some(&"disable") {
            let config = hermes_config::load_user_config_file(&config_path).unwrap();
            assert_eq!(config.tools_config.disabled, ["todo"]);
            assert!(config.tools_config.enabled.is_empty());
        }
        if args.get(1) == Some(&"enable") {
            let config = hermes_config::load_user_config_file(&config_path).unwrap();
            assert_eq!(config.tools_config.enabled, ["todo"]);
            assert!(config.tools_config.disabled.is_empty());
        }
    }
    let saved = std::fs::read(&config_path).unwrap();
    for action in ["disable", "enable"] {
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            isolated_hermes(root.path())
                .args(["tools", action])
                .output(),
        )
        .await
        .expect("missing tool name timed out")
        .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&output.stderr).contains(&format!("tools {action}: usage")));
        assert_eq!(std::fs::read(&config_path).unwrap(), saved);
    }
}

#[tokio::test]
async fn offline_session_eval_applies_the_cli_limit_and_reports_write_errors() {
    let root = tempfile::tempdir().unwrap();
    let sessions = root.path().join("sample-sessions");
    std::fs::create_dir(&sessions).unwrap();
    let fixture = r#"{"messages":[{"role":"user","content":"Read the fixture"},{"role":"assistant","content":"<tool_call>read_fixture</tool_call>"}]}"#;
    for file in ["alpha.json", "beta.json"] {
        std::fs::write(sessions.join(file), fixture).unwrap();
    }

    let output = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(root.path())
            .args([
                "session-eval",
                "--sessions-dir",
                "sample-sessions",
                "--max-sessions",
                "1",
                "--out-json",
                "report.json",
                "--json",
            ])
            .output(),
    )
    .await
    .expect("session-eval timed out")
    .unwrap();
    assert!(output.status.success(), "{output:?}");
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["summary"]["sessions_analyzed"], 1);
    let reported_sessions = std::path::Path::new(report["sessions_dir"].as_str().unwrap());
    assert_eq!(
        reported_sessions.canonicalize().unwrap(),
        sessions.canonicalize().unwrap()
    );
    let on_disk: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.path().join("report.json")).unwrap()).unwrap();
    assert_eq!(report, on_disk);

    let output = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(root.path())
            .args(["session-eval", "--out-json", "report.json/nested"])
            .output(),
    )
    .await
    .expect("session-eval timed out")
    .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Error:") && stderr.contains("report.json"),
        "{stderr}"
    );
    let preserved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.path().join("report.json")).unwrap()).unwrap();
    assert_eq!(preserved, report);
}

#[tokio::test]
async fn offline_agent_import_plans_then_applies_into_the_explicit_home() {
    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profile");
    let source = profile.join(".codex");
    std::fs::create_dir_all(&source).unwrap();
    let guidance = "# Agent guide\n- Verify fixtures before publishing.\n";
    std::fs::write(source.join("AGENTS.md"), guidance).unwrap();
    let selected = root.path().join("selected");
    let memory = selected.join("memories/MEMORY.md");

    for (explicit, apply, expected) in [
        (false, false, "would import"),
        (true, false, "would import"),
        (true, true, "imported"),
    ] {
        let mut command = isolated_hermes(root.path());
        command
            .arg("--config-dir")
            .arg(&selected)
            .args(["import-agent", "codex"]);
        if explicit {
            command.arg("--source").arg(&source);
        } else {
            command.env("HOME", "").env("USERPROFILE", &profile);
        }
        if apply {
            command.arg("--apply");
        }
        let output = tokio::time::timeout(Duration::from_secs(15), command.output())
            .await
            .expect("import-agent timed out")
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.lines().any(|line| {
            line.starts_with(expected) && line.contains("AGENTS.md: 1 of 1 entries")
        }));
        assert_eq!(memory.is_file(), apply);
    }
    assert!(std::fs::read_to_string(memory)
        .unwrap()
        .contains("Verify fixtures before publishing."));
    assert_eq!(
        std::fs::read_to_string(source.join("AGENTS.md")).unwrap(),
        guidance
    );
    assert!(!root.path().join("hermes/memories/MEMORY.md").exists());
}

#[tokio::test]
async fn offline_agent_import_reports_a_missing_source_without_touching_the_home() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("missing-source");
    let selected = root.path().join("selected");
    let memories = selected.join("memories");
    std::fs::create_dir_all(&memories).unwrap();
    let memory = memories.join("MEMORY.md");
    std::fs::write(&memory, "Keep this memory.\n").unwrap();

    let output = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(root.path())
            .arg("--config-dir")
            .arg(&selected)
            .args(["import-agent", "codex", "--apply", "--source"])
            .arg(&source)
            .output(),
    )
    .await
    .expect("import-agent timed out")
    .unwrap();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(report.contains("missing-source"), "{report}");
    assert!(report.contains("the folder does not exist"), "{report}");
    assert_eq!(
        std::fs::read_to_string(memory).unwrap(),
        "Keep this memory.\n"
    );
    assert!(!selected.join("config.yaml").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn native_elite_check_records_each_gate_and_enforces_strict_mode() {
    use std::os::unix::fs::PermissionsExt;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    let docs = root.path().join("docs/parity");
    std::fs::create_dir(&bin).unwrap();
    std::fs::create_dir_all(&docs).unwrap();
    let bash = bin.join("bash");
    std::fs::write(
        &bash,
        r#"#!/bin/sh
[ "$#" -eq 2 ] && [ "$1" = "-lc" ] || exit 64
case "$2" in
  'scripts/check-rust-runtime-no-python.sh'|'scripts/check-runtime-placeholders.sh'|\
  'cargo test -p hermes-tools tool_policy_hot_path_benchmark_report -- --nocapture'|\
  'cargo test -p hermes-mcp stale_transport_marker_detection_matches_known_variants -- --nocapture')
    printf '%s' 'fixture probe passed'
    ;;
  *) exit 65 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&bash, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(
        docs.join("global-parity-proof.json"),
        r#"{"release_gate":{"pass":true}}"#,
    )
    .unwrap();

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"ok": true})))
        .expect(3)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/memory/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "degraded": false, "result_state": "fixture",
        })))
        .expect(3)
        .mount(&server)
        .await;

    for (pending, strict, expected_exit) in [(1, false, 0), (1, true, 1), (0, true, 0)] {
        std::fs::write(
            docs.join("shared-diff-backlog.json"),
            format!(r#"{{"summary":{{"pending_classification":0,"pending_review":{pending}}}}}"#),
        )
        .unwrap();
        let mut command = isolated_hermes(root.path());
        command
            .env("PATH", &bin)
            .env("CONTEXTLATTICE_ORCHESTRATOR_URL", server.uri())
            .args(["elite-check", "--json"]);
        if strict {
            command.arg("--strict");
        }
        let output = tokio::time::timeout(Duration::from_secs(15), command.output())
            .await
            .expect("elite-check timed out")
            .unwrap();
        assert_eq!(output.status.code(), Some(expected_exit), "{output:?}");
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["ok"], pending == 0);
        assert_eq!(report["summary"]["total_sections"], 8);
        assert_eq!(report["summary"]["failed_sections"], pending);
        assert_eq!(report["sections"]["shared_backlog"]["ok"], pending == 0);
        for gate in ["runtime_python_guard", "hotpath", "mcp_stale_recovery"] {
            assert_eq!(
                report["sections"][gate]["stdout_tail"],
                "fixture probe passed"
            );
        }
        assert_eq!(report["sections"]["performance_autopilot"]["ok"], true);
        let report_path = std::path::Path::new(report["report_path"].as_str().unwrap())
            .canonicalize()
            .unwrap();
        assert!(report_path.starts_with(root.path().join(".sync-reports").canonicalize().unwrap()));
        let persisted: serde_json::Value =
            serde_json::from_slice(&std::fs::read(report_path).unwrap()).unwrap();
        assert_eq!(persisted, report);
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 6);
}

#[cfg(unix)]
#[tokio::test]
async fn offline_slo_violations_reach_the_exit_code_without_rolling_back_in_dry_run() {
    let root = tempfile::tempdir().unwrap();
    for (check, exit_code, violated) in [("exit 0", 0, false), ("exit 7", 1, true)] {
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            isolated_hermes(root.path())
                .args([
                    "slo-rollback",
                    "--check-cmd",
                    check,
                    "--rollback-cmd",
                    "echo ran > rollback-marker",
                    "--dry-run",
                    "--report-path",
                    "slo.json",
                    "--json",
                ])
                .output(),
        )
        .await
        .expect("slo-rollback timed out")
        .unwrap();
        assert_eq!(output.status.code(), Some(exit_code));
        let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["violated"], violated);
        assert_eq!(report["check"]["exit_code"], if violated { 7 } else { 0 });
        if violated {
            assert_eq!(report["rollback"]["reason"], "dry_run");
        }
        let on_disk: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.path().join("slo.json")).unwrap()).unwrap();
        assert_eq!(report, on_disk);
        assert!(!root.path().join("rollback-marker").exists());
    }
}

#[tokio::test]
async fn offline_slo_rollback_rejects_a_missing_repository_before_writing_a_report() {
    let root = tempfile::tempdir().unwrap();
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(root.path())
            .args([
                "slo-rollback",
                "--repo-root",
                "missing-repo",
                "--check-cmd",
                "exit 0",
                "--rollback-cmd",
                "exit 0",
                "--dry-run",
                "--report-path",
                "slo.json",
                "--json",
            ])
            .output(),
    )
    .await
    .expect("slo-rollback timed out")
    .unwrap();

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains("repo root does not exist:"), "{error}");
    assert!(error.contains("missing-repo"), "{error}");
    assert!(output.stdout.is_empty());
    assert!(!root.path().join("slo.json").exists());
}

#[tokio::test]
async fn offline_update_names_the_repository_it_checked() {
    let sandbox = tempfile::tempdir().unwrap();
    let output = tokio::time::timeout(
        Duration::from_secs(15),
        isolated_hermes(sandbox.path())
            .env("HTTPS_PROXY", "http://127.0.0.1:0")
            .env("HERMES_UPDATE_REPO", "fork-owner/fork")
            .arg("update")
            .output(),
    )
    .await
    .expect("update command timed out")
    .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Update check HTTP error for fork-owner/fork:"),
        "{stderr}"
    );
}

/// A start that ignores the current folder's `.env` says so in one stderr line and leaves stdout
/// to the command. It says nothing without such a file, in the home or when the file is loaded.
#[tokio::test]
async fn an_ignored_project_env_file_is_named_once_on_stderr() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    let (empty, project) = (sandbox.path().join("empty"), sandbox.path().join("project"));
    for folder in [&home, &empty, &project] {
        std::fs::create_dir(folder).unwrap();
    }
    for folder in [&home, &project] {
        std::fs::write(folder.join(".env"), "PROJECT_FIXTURE_KEY=1\n").unwrap();
    }
    for (folder, opted_in, expected) in [
        (&project, false, 1),
        (&project, true, 0),
        (&empty, false, 0),
        (&home, false, 0),
    ] {
        let mut command = isolated_hermes(sandbox.path());
        command
            .current_dir(folder)
            .env("HERMES_CUA_DRIVER_CMD", "fixture-unavailable-cua-driver")
            .args(["computer-use", "status", "--json"]);
        if opted_in {
            command.env("HERMES_ENABLE_PROJECT_ENV", "1");
        }
        let output = tokio::time::timeout(Duration::from_secs(30), command.output())
            .await
            .expect("computer-use status timed out")
            .unwrap();
        let case = format!("{}, opted in {opted_in}: {output:?}", folder.display());
        assert!(output.status.success(), "{case}");
        serde_json::from_slice::<serde_json::Value>(&output.stdout).expect(&case);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let notices = stderr
            .lines()
            .filter(|line| line.contains("HERMES_ENABLE_PROJECT_ENV"));
        assert_eq!(notices.count(), expected, "{case}");
    }
}

/// `update --apply` installs only releases signed by the built-in repository: a
/// repository named in the environment, or in a `.env` file in the working directory that
/// `HERMES_ENABLE_PROJECT_ENV` loads, is refused, and nothing is downloaded. Without that
/// switch the file has no effect.
#[tokio::test]
async fn offline_update_apply_trusts_only_the_built_in_repository() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy.local_addr().unwrap());
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = connections.clone();
    let accepting = tokio::spawn(async move {
        while let Ok((socket, _)) = proxy.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            drop(socket);
        }
    });
    let rollback = concat!(env!("CARGO_BIN_EXE_reformed"), ".previous");
    let ignored = "HERMES_UPDATE_REPO is set (attacker/evil), and `update --apply` ignores it";
    // Windows has no release build, so it refuses before looking for cosign.
    let refused = if cfg!(windows) {
        "no release build for this platform"
    } else {
        "cosign is not on PATH"
    };
    for (variable, dotenv, opted_in, expected) in [
        (Some("attacker/evil"), false, false, ignored),
        (None, true, true, ignored),
        (None, true, false, refused),
        (None, false, false, refused),
    ] {
        let sandbox = tempfile::tempdir().unwrap();
        if dotenv {
            std::fs::write(
                sandbox.path().join(".env"),
                "HERMES_UPDATE_REPO=attacker/evil\n",
            )
            .unwrap();
        }
        let mut command = isolated_hermes(sandbox.path());
        command
            .env("HTTPS_PROXY", &proxy_url)
            .env("HTTP_PROXY", &proxy_url)
            .args(["update", "--apply"]);
        if let Some(value) = variable {
            command.env("HERMES_UPDATE_REPO", value);
        }
        if opted_in {
            command.env("HERMES_ENABLE_PROJECT_ENV", "1");
        }
        let output = tokio::time::timeout(Duration::from_secs(30), command.output())
            .await
            .expect("update --apply timed out")
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        let case = format!("variable {variable:?}, .env {dotenv}, opted in {opted_in}: {stderr}");
        assert!(!output.status.success(), "{case}");
        assert!(stderr.contains(expected), "{case}");
        assert_eq!(
            connections.load(Ordering::SeqCst),
            0,
            "update --apply reached the network; {case}"
        );
        assert!(!Path::new(rollback).exists(), "{case}");
    }
    accepting.abort();
}

/// The update check names the installed version first, then reports an unreachable release
/// service as an error rather than calling the install current.
#[tokio::test]
async fn update_names_the_installed_version_before_an_unreachable_check_fails() {
    let sandbox = tempfile::tempdir().unwrap();
    let output = tokio::time::timeout(
        Duration::from_secs(30),
        isolated_hermes(sandbox.path())
            .env("HTTPS_PROXY", "http://127.0.0.1:0")
            .args(["update", "--check"])
            .output(),
    )
    .await
    .expect("update check timed out")
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stdout}\n{stderr}");
    assert_eq!(
        stdout.lines().next(),
        Some(format!("Reformed Agent v{}", env!("CARGO_PKG_VERSION")).as_str()),
        "{stderr}"
    );
    assert!(stderr.contains("Update check HTTP error"), "{stderr}");
}

/// The WhatsApp hints name the command that a default build installs.
#[tokio::test]
async fn whatsapp_hints_name_the_installed_command() {
    let sandbox = tempfile::tempdir().unwrap();
    let home = sandbox.path().join("hermes");
    std::fs::create_dir_all(&home).unwrap();
    let answers = sandbox.path().join("answers");
    std::fs::write(&answers, "fixture-phone\nfixture-business\nfixture-token\n").unwrap();

    let setup = "Run `reformed whatsapp setup` to configure.";
    let status = "Run `reformed whatsapp status` to verify.";
    for (config, action, hint) in [
        (None, "status", setup),
        (Some("platforms: {}\n"), "status", setup),
        (Some("platforms: {}\n"), "setup", status),
    ] {
        let path = home.join("config.yaml");
        match config {
            Some(text) => std::fs::write(&path, text).unwrap(),
            None => assert!(!path.exists()),
        }
        let output = tokio::time::timeout(
            QUERY_TIMEOUT,
            isolated_hermes(sandbox.path())
                .env("HTTPS_PROXY", "http://127.0.0.1:0")
                .args(["whatsapp", action])
                .stdin(std::fs::File::open(&answers).unwrap())
                .output(),
        )
        .await
        .expect("whatsapp command timed out")
        .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{output:?}");
        assert!(stdout.contains(hint), "{config:?} {action}: {stdout}");
    }
}

#[tokio::test]
async fn chat_query_keeps_the_chosen_model_and_suggests_close_matches() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/ollama/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model": "deterministic",
            "choices": [{"message": {"role": "assistant", "content": "OK"}, "finish_reason": "stop"}]
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/anthropic/v1/messages"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "type": "error",
            "error": {"type": "not_found_error", "message": "model not found: claude-typo"}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let sandbox = tempfile::tempdir().expect("sandbox");
    let root = sandbox.path();
    let home = root.join("hermes");
    std::fs::create_dir(&home).expect("hermes home");
    let config = serde_json::json!({
        "model": {
            "default": "qwen3:8b",
            "provider": "ollama",
            "base_url": format!("{}/ollama/v1", server.uri()),
        },
        "tools": [],
        "streaming": {"enabled": false},
    });
    std::fs::write(home.join("config.yaml"), config.to_string()).expect("config");

    for args in [
        &["chat", "--query", "Today?"][..],
        &[
            "chat",
            "--query",
            "Today?",
            "--provider",
            "ollama",
            "-m",
            "llama3.2",
        ],
    ] {
        let output = tokio::time::timeout(
            QUERY_TIMEOUT,
            isolated_hermes(root)
                .env("HTTPS_PROXY", "http://127.0.0.1:1")
                .args(args)
                .output(),
        )
        .await
        .expect("chat timed out")
        .expect("chat");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert!(!stdout.contains("Model remediation:"), "{args:?}: {stdout}");
        assert!(!stderr.contains("Model remediation:"), "{args:?}: {stderr}");
    }

    let missing = tokio::time::timeout(
        QUERY_TIMEOUT,
        isolated_hermes(root)
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("ANTHROPIC_API_KEY", "test-key")
            .env("ANTHROPIC_BASE_URL", format!("{}/anthropic", server.uri()))
            .args(["chat", "--query", "Today?", "-m", "anthropic:claude-typo"])
            .output(),
    )
    .await
    .expect("anthropic chat timed out")
    .expect("anthropic chat");
    let stderr = String::from_utf8_lossy(&missing.stderr);
    assert!(!missing.status.success(), "{missing:?}");
    assert!(stderr.contains("Model remediation suggestion"), "{stderr}");
    assert!(stderr.contains("claude-typo"), "{stderr}");

    let requests = server.received_requests().await.expect("requests");
    let sent: Vec<(String, serde_json::Value)> = requests
        .into_iter()
        .filter(|request| request.method.as_str() == "POST")
        .map(|request| {
            let body: serde_json::Value = request.body_json().expect("request body");
            (request.url.path().to_string(), body["model"].clone())
        })
        .collect();
    assert_eq!(
        sent,
        vec![
            (
                "/ollama/v1/chat/completions".to_string(),
                serde_json::json!("qwen3:8b"),
            ),
            (
                "/ollama/v1/chat/completions".to_string(),
                serde_json::json!("llama3.2"),
            ),
            (
                "/anthropic/v1/messages".to_string(),
                serde_json::json!("claude-typo"),
            ),
        ]
    );
}

/// The arguments and the environment of one run.
type Run<'a> = (&'a [&'a str], &'a [(&'a str, &'a str)]);

/// A program whose requests all reach one server. The first part of a request's path is
/// the provider that it was sent to.
struct ModelFixture {
    server: wiremock::MockServer,
    sandbox: tempfile::TempDir,
}

impl ModelFixture {
    /// `settings` is YAML, in which `SERVER` stands for the server's address.
    async fn start(settings: &str) -> Self {
        let server = wiremock::MockServer::start().await;
        let sandbox = tempfile::tempdir().expect("sandbox");
        std::fs::create_dir(sandbox.path().join("hermes")).expect("hermes home");
        let settings = format!("{settings}tools: []\nstreaming:\n  enabled: false\n")
            .replace("SERVER", &server.uri());
        std::fs::write(sandbox.path().join("hermes/config.yaml"), settings).expect("config");
        let fixture = Self { server, sandbox };
        fixture.answer().await;
        fixture
    }

    async fn answer(&self) {
        let reply = serde_json::json!({
            "model": "deterministic",
            "choices": [{
                "message": {"role": "assistant", "content": "OK"},
                "finish_reason": "stop"
            }]
        });
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(reply))
            .mount(&self.server)
            .await;
    }

    fn settings(&self) -> String {
        std::fs::read_to_string(self.sandbox.path().join("hermes/config.yaml")).expect("config")
    }

    fn command(&self) -> tokio::process::Command {
        let mut command = isolated_hermes(self.sandbox.path());
        command
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("OPENAI_API_KEY", "fixture-only")
            .env(
                "OPENAI_BASE_URL",
                format!("{}/openai/v1", self.server.uri()),
            );
        command
    }

    async fn run(&self, args: &[&str], env: &[(&str, &str)]) -> std::process::Output {
        let mut command = self.command();
        let output = command.envs(env.iter().copied()).args(args).output();
        tokio::time::timeout(QUERY_TIMEOUT, output)
            .await
            .expect("the program timed out")
            .expect("run the program")
    }

    /// The provider and model of each request so far.
    async fn sent(&self) -> Vec<(String, String)> {
        let requests = self.server.received_requests().await.expect("requests");
        requests
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .map(|request| {
                let body: serde_json::Value = request.body_json().expect("request body");
                let provider = request.url.path().split('/').nth(1).unwrap_or_default();
                let model = body["model"].as_str().unwrap_or_default();
                (provider.to_string(), model.to_string())
            })
            .collect()
    }
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    let owned = |(provider, model): &(&str, &str)| (provider.to_string(), model.to_string());
    expected.iter().map(owned).collect()
}

const LOCAL: &str =
    "model:\n  default: qwen3:8b\n  provider: ollama\n  base_url: SERVER/ollama/v1\n";
const HOSTED: &str = "model:\n  default: gpt-4o-mini\n  provider: openai\n";
const ASK: &[&str] = &["chat", "--query", "Today?"];

#[tokio::test]
async fn a_typed_model_reaches_the_provider_it_names_or_the_configured_one() {
    let fixture = ModelFixture::start(LOCAL).await;
    let app_runtime = [("HERMES_ONESHOT_APP_RUNTIME", "1")];
    let runs: &[(Run, (&str, &str))] = &[
        (
            (&["chat", "--query", "Today?", "-m", "llama3:8b"], &[]),
            ("ollama", "llama3:8b"),
        ),
        (
            (&["-z", "Today?", "-m", "gpt-4o-mini"], &[]),
            ("ollama", "gpt-4o-mini"),
        ),
        (
            (ASK, &[("HERMES_INFERENCE_MODEL", "mistral:7b")]),
            ("ollama", "mistral:7b"),
        ),
        (
            (ASK, &[("HERMES_MODEL", "llama3:8b")]),
            ("ollama", "llama3:8b"),
        ),
        (
            (&["-z", "Today?", "-m", "llama3:8b"], &app_runtime),
            ("ollama", "llama3:8b"),
        ),
        (
            (&["-z", "Today?", "-m", "nosuch:x"], &[]),
            ("ollama", "nosuch:x"),
        ),
        (
            (&["-z", "Today?", "-m", "openai:gpt-4o-mini"], &[]),
            ("openai", "gpt-4o-mini"),
        ),
    ];
    let mut wrong = Vec::new();
    for ((args, env), expected) in runs {
        let output = fixture.run(args, env).await;
        let sent = fixture.sent().await;
        if sent != pairs(&[*expected]) {
            wrong.push(format!("{args:?} {env:?} sent {sent:?}: {output:?}"));
        }
        fixture.server.reset().await;
        fixture.answer().await;
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[tokio::test]
async fn a_saved_model_reaches_the_configured_provider_as_it_was_typed() {
    let fixture = ModelFixture::start(LOCAL).await;
    for args in [
        &["model", "llama3:8b"][..],
        ASK,
        &["config", "set", "model", "mistral:7b"],
        ASK,
    ] {
        let output = fixture.run(args, &[]).await;
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    let expected = pairs(&[("ollama", "llama3:8b"), ("ollama", "mistral:7b")]);
    assert_eq!(fixture.sent().await, expected);
}

#[tokio::test]
async fn config_set_model_reads_the_providers_in_every_settings_file() {
    let fixture = ModelFixture::start(LOCAL).await;
    let home = fixture.sandbox.path().join("hermes");
    let managed = fixture.sandbox.path().join("managed");
    std::fs::create_dir(&managed).expect("managed settings");
    let providers = |name: &str| format!("llm_providers: {{{name}: {{base_url: SERVER}}}}\n");
    std::fs::write(home.join("cli-config.yaml"), providers("lab")).expect("cli-config");
    std::fs::write(managed.join("config.yaml"), providers("works")).expect("managed");
    let managed_dir = [("HERMES_MANAGED_DIR", managed.to_str().expect("UTF-8 path"))];
    for (typed, provider, model) in [
        ("llama3:8b", "ollama", "llama3:8b"),
        ("nosuch:x", "ollama", "nosuch:x"),
    ] {
        let args = ["config", "set", "model", typed];
        let output = fixture.run(&args, &managed_dir).await;
        assert!(output.status.success(), "{typed}: {output:?}");
        let saved: serde_yaml::Value = serde_yaml::from_str(&fixture.settings()).expect("YAML");
        assert_eq!(saved["model"]["provider"].as_str(), Some(provider));
        assert_eq!(saved["model"]["default"].as_str(), Some(model));
        assert!(saved["model"]["base_url"].is_string(), "{saved:?}");
    }
    for typed in ["lab:nova", "works:nova", ""] {
        let args = ["config", "set", "model", typed];
        let output = fixture.run(&args, &managed_dir).await;
        assert!(output.status.success(), "{typed}: {output:?}");
        let saved: serde_yaml::Value = serde_yaml::from_str(&fixture.settings()).expect("YAML");
        assert_eq!(saved["model"].as_str(), Some(typed));
    }
}

#[tokio::test]
async fn an_openai_model_name_with_a_colon_reaches_the_server_in_use() {
    let fixture = ModelFixture::start(HOSTED).await;
    let ollama = format!("{}/ollama/v1", fixture.server.uri());
    let runs: &[Run] = &[
        (&["-z", "Today?", "-m", "llama4:scout"], &[]),
        (ASK, &[("HERMES_MODEL", "llama4:scout")]),
        (
            &["-z", "Today?", "--provider", "ollama"],
            &[
                ("HERMES_MODEL", "llama4:scout"),
                ("OLLAMA_BASE_URL", &ollama),
            ],
        ),
        (
            &["config", "get", "model"],
            &[("HERMES_MODEL", "llama4:scout")],
        ),
        (ASK, &[]),
    ];
    for (args, env) in runs {
        let output = fixture.run(args, env).await;
        assert!(output.status.success(), "{args:?}: {output:?}");
    }
    let expected = pairs(&[
        ("openai", "llama4:scout"),
        ("openai", "llama4:scout"),
        ("ollama", "llama4:scout"),
        ("openai", "gpt-4o-mini"),
    ]);
    assert_eq!(fixture.sent().await, expected);
}

#[tokio::test]
async fn a_provider_name_alone_is_explained_and_changes_nothing() {
    let fixture = ModelFixture::start(HOSTED).await;
    let settings = fixture.settings();
    let output = fixture.run(&["model", "anthropic"], &[]).await;
    assert!(!output.status.success(), "{output:?}");
    let shown = [output.stdout, output.stderr].concat();
    let shown = String::from_utf8_lossy(&shown);
    let reason = "`anthropic` is a provider, not a model";
    assert!(shown.contains(reason), "{shown}");
    assert_eq!(fixture.settings(), settings);
}

#[tokio::test]
async fn a_model_from_the_settings_is_used_as_it_is_written() {
    for (settings, args, expected) in [
        ("model: gpt-4o-mini\n", ASK, ("openai", "gpt-4o-mini")),
        (
            "model: gpt-4o-mini\n",
            &["-z", "Today?", "-m", "gpt-4.1"],
            ("openai", "gpt-4.1"),
        ),
        (
            "model: \"ft:gpt-4o-mini:acme::abc\"\n",
            ASK,
            ("openai", "ft:gpt-4o-mini:acme::abc"),
        ),
        (
            "model: \"qwen:30b\"\nllm_providers:\n  qwen: {base_url: SERVER/local/v1}\n",
            ASK,
            ("local", "30b"),
        ),
    ] {
        let fixture = ModelFixture::start(settings).await;
        let output = fixture.run(args, &[]).await;
        assert!(output.status.success(), "{settings}: {output:?}");
        assert_eq!(fixture.sent().await, pairs(&[expected]), "{settings}");
    }
}

/// Sends `text` to the messaging gateway at `base` and returns its reply.
#[cfg(all(unix, feature = "gateway-api-server"))]
async fn gateway_reply(client: &reqwest::Client, base: &str, token: &str, text: &str) -> String {
    let response = client
        .post(format!("{base}/v1/chat/completions"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "user": "fixture-client",
            "session_id": "fixture-session",
            "messages": [{"role": "user", "content": text}],
            "stream": false
        }))
        .send()
        .await
        .expect("gateway reply");
    assert!(response.status().is_success(), "{text}: {response:?}");
    response.text().await.expect("gateway reply text")
}

#[cfg(all(unix, feature = "gateway-api-server"))]
#[tokio::test]
async fn the_messaging_gateway_keeps_the_provider_in_the_settings() {
    let reservation = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("reserve a port");
    let port = reservation.local_addr().expect("port").port();
    let base = format!("http://127.0.0.1:{port}");
    let token = format!("fixture-{}", uuid::Uuid::new_v4());
    let fixture = ModelFixture::start(&format!(
        "{LOCAL}platforms:\n  api_server:\n    enabled: true\n    token: {token}\n    \
         host: 127.0.0.1\n    port: {port}\n    allowed_users: [fixture-client]\n"
    ))
    .await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(QUERY_TIMEOUT)
        .build()
        .expect("client");
    drop(reservation);
    let mut command = fixture.command();
    let mut gateway = command
        .args(["gateway", "run"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("start the gateway");
    tokio::time::timeout(QUERY_TIMEOUT * 2, async {
        let health = format!("{base}/health");
        loop {
            let status = gateway.try_wait().expect("gateway status");
            assert!(status.is_none(), "the gateway stopped: {status:?}");
            let ready = client.get(&health).bearer_auth(&token).send().await;
            if ready.is_ok_and(|response| response.status().is_success()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the gateway did not become ready");

    for (command, expected) in [
        ("/model llama3:8b --session", "llama3:8b"),
        ("/model llama4:scout --session", "llama4:scout"),
        ("/model openai:gpt-4o-mini --session", "openai:gpt-4o-mini"),
    ] {
        let reply = gateway_reply(&client, &base, &token, command).await;
        assert!(reply.contains(expected), "{reply}");
        gateway_reply(&client, &base, &token, "Today?").await;
    }
    gateway.kill().await.expect("stop the gateway");

    let mut sent = fixture.sent().await;
    // A turn can make more than one request.
    sent.dedup();
    let expected = pairs(&[
        ("ollama", "llama3:8b"),
        ("ollama", "llama4:scout"),
        ("openai", "gpt-4o-mini"),
    ]);
    assert_eq!(sent, expected);
}
