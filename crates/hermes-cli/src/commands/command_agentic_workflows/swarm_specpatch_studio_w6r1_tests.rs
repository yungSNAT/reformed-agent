use super::*;

#[tokio::test]
async fn studio_prints_usage_for_other_sections_and_unknown_replay_actions() {
    if !crate::isolated_test_profile::enter(
        "commands::w6r1_swarm_specpatch_studio_tests::studio_prints_usage_for_other_sections_and_unknown_replay_actions",
    ) {
        return;
    }

    let cli = <crate::cli::Cli as clap::Parser>::try_parse_from(["hermes"]).expect("CLI arguments");
    let mut app = App::new(cli).await.expect("isolated studio app");
    let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
    app.set_stream_handle(Some(crate::tui::StreamHandle::from(events)));

    let cases: [&[&str]; 3] = [&[], &["export"], &["Replay", "purge"]];
    for args in cases {
        app.ui_messages.clear();
        let result = handle_studio_command(&mut app, args)
            .await
            .expect("studio command");
        assert!(matches!(result, CommandResult::Handled));
        let output = app
            .ui_messages
            .last()
            .and_then(|row| row.message.content.as_deref());
        assert_eq!(output, Some(STUDIO_USAGE), "{args:?}");
    }
}
