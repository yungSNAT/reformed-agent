//! Result mapping and output formatting for bounded quick-command execution.

use std::time::Duration;

use hermes_core::errors::GatewayError;
use tokio::process::Command;

use crate::hooks::exec_guard::{run_bounded_command, BoundedCommandError, BoundedCommandOutput};

pub(super) async fn execute_quick_command(
    command: &mut Command,
    name: &str,
    timeout: Duration,
) -> Result<String, GatewayError> {
    let result = run_bounded_command(command, None, timeout).await;
    map_quick_exec_result(name, timeout.as_secs(), result)
}

pub(super) fn format_quick_exec_output(output: &BoundedCommandOutput) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout)
        .trim_end()
        .to_string();
    if !stdout.trim().is_empty() {
        return stdout;
    }
    let stderr = String::from_utf8_lossy(&output.stderr)
        .trim_end()
        .to_string();
    if !stderr.trim().is_empty() {
        return stderr;
    }
    "Quick command completed with no output.".to_string()
}

pub(super) fn map_quick_exec_result(
    name: &str,
    timeout_secs: u64,
    result: Result<BoundedCommandOutput, BoundedCommandError>,
) -> Result<String, GatewayError> {
    match result {
        Ok(output) => Ok(format_quick_exec_output(&output)),
        Err(BoundedCommandError::TimedOut) => Ok(format!(
            "Quick command `{name}` timed out after {timeout_secs}s."
        )),
        Err(BoundedCommandError::Spawn(error) | BoundedCommandError::Wait(error)) => Err(
            GatewayError::Platform(format!("quick command `{name}` failed: {error}")),
        ),
    }
}
