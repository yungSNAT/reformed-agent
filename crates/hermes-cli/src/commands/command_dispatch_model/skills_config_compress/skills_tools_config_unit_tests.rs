use super::*;
use clap::Parser;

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
