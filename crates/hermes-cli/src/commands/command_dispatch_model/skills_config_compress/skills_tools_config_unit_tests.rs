use super::*;
use clap::Parser;
use std::pin::Pin;
use std::task::{Context, Poll};

struct FailingAsyncReader;

impl tokio::io::AsyncRead for FailingAsyncReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Ready(Err(std::io::Error::other("pipe failure")))
    }
}

#[test]
fn format_skills_cli_output_covers_failure_without_output() {
    let out = format_skills_cli_output(false, "exit status: 1", b"", b"");
    assert_eq!(
        out,
        "(exit: exit status: 1)\nCommand failed with status exit status: 1."
    );
}

#[tokio::test]
async fn handle_skills_command_dispatches_invalid_and_cli_subcommands() {
    let dir = tempfile::tempdir().expect("create tempdir");
    let cfg = dir.path().join("config");
    tokio::fs::create_dir_all(&cfg)
        .await
        .expect("create config dir");
    let cli = crate::cli::Cli::try_parse_from([
        "hermes",
        "-C",
        &cfg.display().to_string(),
        "--ignore-user-config",
        "--ignore-rules",
    ])
    .expect("parse cli flags");
    let mut app = App::new(cli).await.expect("initialize app");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(tx.into()));

    assert!(matches!(
        handle_skills_command(&mut app, &["bogus"]).await,
        Ok(CommandResult::Handled)
    ));
    assert!(matches!(
        handle_skills_command(
            &mut app,
            &["opt-out", "--exact", "nonexistent_zzz_skill_test"]
        )
        .await,
        Ok(CommandResult::Handled)
    ));
}

#[tokio::test]
async fn read_capped_stream_handles_none_exact_truncation_and_error() {
    let empty = read_capped_stream(None::<&[u8]>, 32)
        .await
        .expect("none stream returns empty vec");
    assert!(empty.is_empty());

    let exact = read_capped_stream(Some(&b"hello"[..]), 5)
        .await
        .expect("exact-cap stream succeeds");
    assert_eq!(exact, b"hello");

    let oversized = [b'z'; 128];
    let capped = read_capped_stream(Some(&oversized[..]), 16)
        .await
        .expect("oversized stream truncates and drains");
    assert!(capped.starts_with(&[b'z'; 16]));
    assert!(capped.ends_with(b"\n...[output truncated]"));

    let err = read_capped_stream(Some(FailingAsyncReader), 16)
        .await
        .expect_err("failing reader must return error");
    assert!(err.to_string().contains("pipe failure"), "{err}");
}

#[tokio::test]
async fn bounded_skills_command_enforces_timeout_and_truncation() {
    const MODE_ENV: &str = "HERMES_TEST_SKILLS_BOUNDED_MODE";
    if let Ok(mode) = std::env::var(MODE_ENV) {
        if mode == "sleep" {
            tokio::time::sleep(Duration::from_secs(10)).await;
        } else if mode == "flood" {
            let chunk = "a".repeat(256);
            println!("{chunk}");
            eprintln!("{chunk}");
        }
        return;
    }

    let (_, test_name) = concat!(
        module_path!(),
        "::bounded_skills_command_enforces_timeout_and_truncation"
    )
    .split_once("::")
    .expect("test is in child module");
    let exe = std::env::current_exe().expect("current test binary"); // nosemgrep: rust.lang.security.current-exe.current-exe

    let mut sleep_cmd = tokio::process::Command::new(&exe);
    sleep_cmd
        .args(["--exact", test_name, "--nocapture"])
        .env(MODE_ENV, "sleep");
    let timeout_err = run_bounded_skills_command(sleep_cmd, Duration::from_millis(500), 1024)
        .await
        .expect_err("sleeping child should time out");
    assert!(
        timeout_err.to_string().contains("timed out"),
        "{timeout_err}"
    );

    let mut flood_cmd = tokio::process::Command::new(&exe);
    flood_cmd
        .args(["--exact", test_name, "--nocapture"])
        .env(MODE_ENV, "flood");
    let output = run_bounded_skills_command(flood_cmd, Duration::from_secs(15), 64)
        .await
        .expect("flood child should succeed with truncated streams");
    assert!(output.contains("...[output truncated]"), "{output}");
    assert!(output.contains("stderr:\n"), "{output}");
}

#[tokio::test]
async fn bounded_skills_command_reports_spawn_error() {
    let missing_dir = tempfile::tempdir().expect("create tempdir");
    let bad_cmd = tokio::process::Command::new(missing_dir.path().join("no-such-skills-bin"));
    let spawn_err = run_bounded_skills_command(bad_cmd, Duration::from_secs(5), 64)
        .await
        .expect_err("missing binary should fail to spawn");
    assert!(
        spawn_err
            .to_string()
            .contains("Failed to execute skills command"),
        "{spawn_err}"
    );
}
