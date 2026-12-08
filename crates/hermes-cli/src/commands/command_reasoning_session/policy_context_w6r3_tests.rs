use super::*;
use clap::Parser;

fn isolated_test_name(test: &str) -> String {
    let (_, module) = module_path!()
        .split_once("::")
        .expect("the test module has a crate prefix");
    format!("{module}::{test}")
}

async fn app_with_transcript() -> App {
    let cli = crate::cli::Cli::try_parse_from(["hermes", "--ignore-user-config", "--ignore-rules"])
        .expect("parse cli");
    let mut app = App::new(cli).await.expect("build app");
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<crate::tui::Event>();
    app.set_stream_handle(Some(tx.into()));
    app
}

async fn auth_output(app: &mut App, action: &str) -> String {
    let result = handle_auth_command(app, &[action])
        .await
        .expect("auth command");
    assert_eq!(result, CommandResult::Handled);
    app.ui_messages
        .iter()
        .rev()
        .find(|row| row.message.role == hermes_core::MessageRole::Assistant)
        .and_then(|row| row.message.content.clone())
        .expect("auth command output")
}

#[tokio::test]
async fn auth_verify_and_refresh_report_their_mode_or_the_runtime_gate() {
    if !crate::isolated_test_profile::enter(&isolated_test_name(
        "auth_verify_and_refresh_report_their_mode_or_the_runtime_gate",
    )) {
        return;
    }

    let mut app = app_with_transcript().await;
    app.current_model = "openai:fixture".into();
    let provider = app.current_runtime_provider();
    let summary = |mode: &str| {
        format!(
            "Auth verify\nprovider: {provider}\nmode: {mode}\ncredential: missing\nstate: unchanged\nmodel: openai:fixture"
        )
    };
    assert_eq!(
        auth_output(&mut app, "VERIFY").await,
        format!(
            "{}\nnext: if provider rejects again, run `/auth refresh` then retry.",
            summary("passive")
        )
    );
    for action in ["refresh", "force"] {
        assert_eq!(
            auth_output(&mut app, action).await,
            format!(
                "{}\nforced refresh complete; retry your request now.",
                summary("forced")
            )
        );
    }

    tokio::fs::write(
        hermes_config::hermes_home().join("oauth-gate-manifest.json"),
        r#"{"default_min_version":"999.0.0"}"#,
    )
    .await
    .expect("write the gate manifest");
    app.current_model = "anthropic:fixture".into();
    let provider = app.current_runtime_provider();
    for (action, label) in [
        ("verify", "verify"),
        ("refresh", "refresh"),
        ("force", "refresh"),
    ] {
        let output = auth_output(&mut app, action).await;
        assert!(
            output.starts_with(&format!(
                "Auth {label} blocked by OAuth runtime gate for `{provider}`.\n"
            )),
            "{output}"
        );
        assert!(output.contains("required>=999.0.0"), "{output}");
        assert!(output.ends_with("\nUpgrade runtime and retry."), "{output}");
    }
}
