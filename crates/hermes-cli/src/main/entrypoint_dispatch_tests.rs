// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use super::*;

#[tokio::test]
async fn automation_dispatch_returns_unhandled_commands_and_unwrap_fails_closed() {
    let cli = <Cli as clap::Parser>::try_parse_from(["reformed", "status"])
        .expect("parse status command");
    let step = try_dispatch_automation_and_misc(cli, CliCommand::Status).await;
    assert!(matches!(
        step,
        CliDispatchStep::Unhandled(ref pair) if matches!(pair.1, CliCommand::Status)
    ));
    assert_eq!(unwrap_dispatch_outcome(step), ExitCode::FAILURE);
}

#[test]
fn unwrap_dispatch_outcome_returns_success_for_ok_exit() {
    assert_eq!(
        unwrap_dispatch_outcome(CliDispatchStep::Handled(CliDispatchOutcome::Exit(
            ExitCode::SUCCESS
        ))),
        ExitCode::SUCCESS
    );
    assert_eq!(
        unwrap_dispatch_outcome(CliDispatchStep::Handled(CliDispatchOutcome::Result(Ok(())))),
        ExitCode::SUCCESS
    );
}
