// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;
use serde_json::{json, Value};
use std::process::Stdio;

#[tokio::test(flavor = "multi_thread")]
async fn json_is_one_result_even_after_tools() {
    let (_dir, output) = run_oneshot_with(
        home_with_notes(),
        &[],
        &["--output-format", "json"],
        "",
        vec![(200, read_again_reply()), (200, oneshot_reply())],
        Stdio::piped(),
    )
    .await;
    assert!(output.status.success(), "{output:?}");
    let record: Value = serde_json::from_slice(&output.stdout).expect("one JSON object");
    assert_eq!(record["type"], "result");
    assert_eq!(record["reply"], "under the willow bridge");
    assert_eq!(record["turns"], 2);
    assert_eq!(record["finished_naturally"], true);
    assert_eq!(record["interrupted"], false);
    assert_eq!(record["exit_code"], 0);
    assert_eq!(record["usage"]["total_tokens"], 400_003);
    assert!(record["model"].as_str().unwrap().contains("deterministic"));
    assert!(record.get("session_cost_usd").is_some());
    assert!(!record.to_string().contains("notes.txt"));
    assert!(!record.to_string().contains("the weir"));
}

#[tokio::test(flavor = "multi_thread")]
async fn ndjson_emits_only_tool_names_and_reports_the_actual_exit_code() {
    let (_dir, output) = run_oneshot_with(
        home_with_notes(),
        &[],
        &["--output-format", "ndjson", "--max-turns", "1"],
        "",
        vec![(200, read_again_reply())],
        Stdio::piped(),
    )
    .await;
    assert_eq!(output.status.code(), Some(3), "{output:?}");
    assert_eq!(last_stderr_line(&output), "Stopped: --max-turns 1 reached.");
    let records: Vec<Value> = std::str::from_utf8(&output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).expect("one JSON record per line"))
        .collect();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0], json!({"type":"tool_start", "name":"read_file"}));
    assert_eq!(
        records[1],
        json!({"type":"tool_complete", "name":"read_file"})
    );
    assert_eq!(records[2]["type"], "result");
    assert_eq!(records[2]["exit_code"], 3);
    assert_eq!(records[2]["finished_naturally"], false);
    assert_eq!(records[2]["turns"], 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn chat_query_file_escapes_newlines_and_keeps_notices_on_stderr() {
    let dir = home_with_notes();
    let mut body = oneshot_reply();
    let reply = "é\n{\"type\":\"tool_complete\"}";
    body["choices"][0]["message"]["content"] = json!(reply);
    let _server = mock_provider(&dir, "", vec![(200, body)]).await;
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_reformed"));
    command
        .current_dir(dir.path())
        .env("HERMES_HOME", dir.path())
        .env("HERMES_QUERY_DISABLE_TOOLS", "1")
        .env_remove("HERMES_QUORUM_AUTO_ARM")
        .env_remove("HERMES_ONESHOT_APP_RUNTIME")
        .env_remove("HERMES_YOLO_MODE")
        .env_remove("HERMES_SESSION_KEY")
        .env_remove("HERMES_INTERACTIVE")
        .args([
            "chat",
            "--query-file",
            "notes.txt",
            "--yolo",
            "--output-format",
            "jsonl",
        ]);
    let output = run_query_command(command).await;
    assert!(output.status.success(), "{output:?}");
    let stdout = std::str::from_utf8(&output.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1);
    let record: Value = serde_json::from_str(stdout).unwrap();
    assert_eq!(record["reply"], reply);
    let notices = String::from_utf8_lossy(&output.stderr);
    assert!(notices.contains("YOLO mode requested"));
    assert!(
        notices.contains("dangerous commands need approval"),
        "{notices}"
    );
    assert!(!notices.contains("confirmations disabled"));
    assert!(notices.contains("HERMES_QUERY_DISABLE_TOOLS=1"));
}

#[tokio::test(flavor = "multi_thread")]
async fn query_errors_keep_the_status_without_the_provider_body() {
    for (args, app) in [
        (&["-z", "hello"][..], "0"),
        (&["chat", "--query", "hello"][..], "0"),
        (&["-z", "hello"][..], "1"),
        (&["-z", "/init"][..], "0"),
    ] {
        let dir = home_with_notes();
        let body = json!({"error": {"message": "<html>upstream diagnostic</html>"}});
        let server = mock_provider(&dir, "", vec![(520, body)]).await;
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_reformed"));
        command
            .current_dir(dir.path())
            .env("HERMES_HOME", dir.path())
            .env("HERMES_ONESHOT_APP_RUNTIME", app)
            .env_remove("HERMES_QUORUM_AUTO_ARM")
            .args(args);
        let output = run_query_command(command).await;
        assert_eq!(output.status.code(), Some(1), "{args:?} app={app}");
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains("upstream diagnostic"));
        }
        assert_eq!(
            last_stderr_line(&output),
            "Error: Model provider returned HTTP 520. Try again shortly."
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn provider_failure_does_not_emit_a_result() {
    let (_dir, output) = run_oneshot_with(
        home_with_notes(),
        &[],
        &["--output-format", "json"],
        "",
        vec![(
            400,
            json!({"error":{"message":"bad request","type":"invalid_request_error"}}),
        )],
        Stdio::piped(),
    )
    .await;
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    assert_eq!(
        last_stderr_line(&output),
        "Error: Model provider returned HTTP 400. Check the model name and provider settings."
    );
}

#[test]
fn structured_output_requires_a_supported_query() {
    let dir = home_with_notes();
    for args in [
        &["chat"][..],
        &["status"],
        &["-z", "/help"],
        &["chat", "--query", "/help"],
    ] {
        let output = Command::cargo_bin("reformed")
            .unwrap()
            .current_dir(dir.path())
            .env("HERMES_HOME", dir.path())
            .env_remove("HERMES_ONESHOT_APP_RUNTIME")
            .env_remove("HERMES_QUORUM_AUTO_ARM")
            .args(["--output-format", "json"])
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("--output-format"));
    }
    let output = oneshot_command(
        dir.path(),
        &[("HERMES_ONESHOT_APP_RUNTIME", "1")],
        &["--output-format", "ndjson"],
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--output-format"));
}

#[tokio::test(flavor = "multi_thread")]
async fn structured_queries_do_not_start_interactive_sign_in_or_retry_a_401() {
    for format in ["json", "ndjson"] {
        let dir = home_with_notes();
        let error = json!({"error":{"message":"401 Unauthorized: auth.openai.com"}});
        let server = mock_provider(&dir, "", vec![(401, error), (200, oneshot_reply())]).await;
        let mut command = oneshot_command(dir.path(), &[], &["--output-format", format]);
        command
            .env("HOME", dir.path())
            .env("USERPROFILE", dir.path())
            .stdin(Stdio::null());
        let output = run_query_command(command).await;
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("401"), "{stderr}");
        assert!(!stderr.contains("Detected OAuth auth failure"), "{stderr}");
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn failing_stdout_does_not_report_success_or_lose_the_session() {
    for format in ["json", "ndjson"] {
        let dir = home_with_notes();
        let _server = mock_provider(
            &dir,
            "",
            vec![(200, read_again_reply()), (200, oneshot_reply())],
        )
        .await;
        let mut command = oneshot_command(dir.path(), &[], &["--output-format", format]);
        command.stdout(fs::File::create("/dev/full").unwrap());
        let output = run_query_command(command).await;
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(fs::read_dir(dir.path().join("sessions"))
            .unwrap()
            .next()
            .is_some());
    }
}
