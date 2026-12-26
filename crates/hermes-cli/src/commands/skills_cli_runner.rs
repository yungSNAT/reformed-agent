// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Runs a `/skills` subcommand through the CLI binary with capped output.
//!
//! Read-only actions get a time limit; actions that install, update or sync
//! skills run to completion so a slow network never stops them part-way.

use std::process::Stdio;
use std::time::Duration;

use hermes_core::subprocess::CommandNoWindowExt;
use hermes_core::AgentError;

const MAX_SKILLS_CLI_OUTPUT_BYTES: usize = 512 * 1024;
const SKILLS_CLI_READ_ONLY_TIMEOUT: Duration = Duration::from_secs(60);

/// The time limit for a `/skills` action, or `None` for an action that changes state.
fn skills_cli_timeout(action: Option<&str>) -> Option<Duration> {
    matches!(
        action,
        Some("list" | "browse" | "search" | "inspect" | "check" | "audit" | "quality")
    )
    .then_some(SKILLS_CLI_READ_ONLY_TIMEOUT)
}

/// Run `cmd` for the `/skills` `action` and format its exit status and output.
pub(super) async fn run_skills_cli(
    cmd: tokio::process::Command,
    action: Option<&str>,
) -> Result<String, AgentError> {
    run_bounded_skills_command(cmd, skills_cli_timeout(action), MAX_SKILLS_CLI_OUTPUT_BYTES).await
}

async fn read_capped_stream<R: tokio::io::AsyncRead + Unpin>(
    stream: Option<R>,
    max_bytes: usize,
) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let Some(mut reader) = stream else {
        return Ok(Vec::new());
    };
    let limit = (max_bytes as u64).saturating_add(1);
    let mut buf = Vec::new();
    (&mut reader).take(limit).read_to_end(&mut buf).await?;
    if buf.len() > max_bytes {
        buf.truncate(max_bytes);
        let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
        buf.extend_from_slice(b"\n...[output truncated]");
    }
    Ok(buf)
}

async fn run_bounded_skills_command(
    mut cmd: tokio::process::Command,
    timeout: Option<Duration>,
    max_bytes: usize,
) -> Result<String, AgentError> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd.suppress_windows_console();
    let mut child = cmd
        .spawn()
        .map_err(|e| AgentError::Io(format!("Failed to execute skills command: {}", e)))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let finished = async {
        tokio::try_join!(
            child.wait(),
            read_capped_stream(stdout, max_bytes),
            read_capped_stream(stderr, max_bytes),
        )
    };
    let outcome = match timeout {
        Some(limit) => tokio::time::timeout(limit, finished).await.ok(),
        None => Some(finished.await),
    };
    let Some(result) = outcome else {
        let _ = child.kill().await;
        let _ = child.wait().await;
        return Err(AgentError::Io(format!(
            "Skills command timed out after {}ms",
            timeout.unwrap_or_default().as_millis()
        )));
    };
    let (status, out_bytes, err_bytes) = result?;
    Ok(super::format_skills_cli_output(
        status.success(),
        &status.to_string(),
        &out_bytes,
        &err_bytes,
    ))
}

#[cfg(test)]
#[path = "skills_cli_runner_tests.rs"]
mod tests;
