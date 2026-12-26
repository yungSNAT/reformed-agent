// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Subprocess execution, environment scrubbing, and bounded output reading
//! for `security.tool_guard` hooks.

use std::ffi::OsString;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use hermes_core::subprocess_env::should_strip_subprocess_env_key;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::process::{Child, Command};

use crate::config::ToolGuardConfig;

use super::undecided;

/// Maximum stdout accepted from a tool guard hook before failing closed.
pub(super) const MAX_GUARD_STDOUT_BYTES: usize = 64 * 1024;

/// Exact non-secret environment variables safe to forward to a tool guard hook.
const ALLOWED_GUARD_ENV_EXACT: &[&str] = &[
    "APPDATA",
    "COLORTERM",
    "COMMONPROGRAMFILES",
    "COMSPEC",
    "HERMES_AGENT_ULTRA_HOME",
    "HERMES_HOME",
    "HERMES_PROFILE",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "LANG",
    "LC_ALL",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    "LOCALAPPDATA",
    "LOGNAME",
    "NO_COLOR",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATH",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "REFORMED_AGENT_HOME",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TERM",
    "TMP",
    "TMPDIR",
    "TZ",
    "USER",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_DIRS",
    "XDG_CONFIG_HOME",
    "XDG_DATA_DIRS",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_STATE_HOME",
];

/// Secret-name markers forbidden even if a matching key is later added to the allowlist.
const SECRET_ENV_NAME_MARKERS: &[&str] = &[
    "API_KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASSWD",
    "CREDENTIAL",
    "PRIVATE_KEY",
];

#[derive(Debug)]
pub(super) enum GuardExecError {
    TimedOut,
    OutputTooLarge,
    Io(io::Error),
}

impl From<io::Error> for GuardExecError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

fn env_key_eq(key: &str, expected: &str) -> bool {
    #[cfg(windows)]
    {
        key.eq_ignore_ascii_case(expected)
    }
    #[cfg(not(windows))]
    {
        key == expected
    }
}

pub(super) fn forbidden_guard_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SECRET_ENV_NAME_MARKERS
        .iter()
        .any(|marker| upper.contains(marker))
        || should_strip_subprocess_env_key(key, false)
}

/// Whether `key` is on the safe allowlist for tool guard subprocesses.
pub(super) fn is_allowed_guard_env_key(key: &str) -> bool {
    if forbidden_guard_env_key(key) {
        return false;
    }
    ALLOWED_GUARD_ENV_EXACT
        .iter()
        .any(|allowed| env_key_eq(key, allowed))
}

/// Builds a scrubbed child environment from `vars`, keeping only allowlisted
/// non-secret variables.
pub(super) fn scrubbed_guard_env_from<I>(vars: I) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    vars.into_iter()
        .filter(|(key, _)| key.to_str().is_some_and(is_allowed_guard_env_key))
        .collect()
}

fn scrubbed_guard_env() -> Vec<(OsString, OsString)> {
    scrubbed_guard_env_from(std::env::vars_os())
}

pub(super) fn take_pipe<T>(pipe: Option<T>, name: &str) -> io::Result<T> {
    pipe.ok_or_else(|| io::Error::other(format!("guard {name} pipe unavailable")))
}

pub(super) async fn write_event_stdin<W: AsyncWrite + Unpin>(
    mut writer: W,
    payload: &[u8],
) -> Result<(), GuardExecError> {
    use tokio::io::AsyncWriteExt;

    writer.write_all(payload).await?;
    drop(writer);
    Ok(())
}

pub(super) async fn read_bounded_stdout<R: AsyncRead + Unpin>(
    reader: R,
    max_bytes: usize,
) -> Result<Vec<u8>, GuardExecError> {
    use tokio::io::AsyncReadExt;

    let cap = max_bytes.saturating_add(1);
    let mut buf = Vec::new();
    reader.take(cap as u64).read_to_end(&mut buf).await?;
    if buf.len() > max_bytes {
        return Err(GuardExecError::OutputTooLarge);
    }
    Ok(buf)
}

fn build_guard_command(guard: &ToolGuardConfig, codex: bool) -> Command {
    use hermes_core::subprocess::CommandNoWindowExt;

    let mut command = Command::new(&guard.command);
    command.env_clear().envs(scrubbed_guard_env());
    command.args(&guard.args);
    if codex {
        command.arg("--codex");
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .suppress_windows_console();
    command
}

async fn exchange_with_child(
    child: &mut Child,
    event: &[u8],
) -> Result<(ExitStatus, Vec<u8>), GuardExecError> {
    let stdin = take_pipe(child.stdin.take(), "stdin")?;
    let stdout = take_pipe(child.stdout.take(), "stdout")?;
    let ((), output) = tokio::try_join!(
        write_event_stdin(stdin, event),
        read_bounded_stdout(stdout, MAX_GUARD_STDOUT_BYTES),
    )?;
    let status = child.wait().await?;
    Ok((status, output))
}

async fn run_guard_command(
    mut command: Command,
    timeout: Duration,
    event: &[u8],
) -> Result<(ExitStatus, Vec<u8>), GuardExecError> {
    // Dropping the child kills it without waiting, so a stuck guard cannot outlast the timeout.
    let mut child = command.spawn()?;
    tokio::time::timeout(timeout, exchange_with_child(&mut child, event))
        .await
        .unwrap_or(Err(GuardExecError::TimedOut))
}

pub(super) async fn ask(guard: &ToolGuardConfig, codex: bool, event: &str) -> Result<(), String> {
    let command = build_guard_command(guard, codex);
    let timeout = Duration::from_secs(guard.timeout_secs);
    match run_guard_command(command, timeout, event.as_bytes()).await {
        Ok((status, stdout)) => read_answer(status.code(), &stdout),
        Err(GuardExecError::TimedOut) => Err(undecided("the guard did not answer in time")),
        Err(GuardExecError::OutputTooLarge) => {
            Err(undecided("the guard output exceeded the limit"))
        }
        Err(GuardExecError::Io(e)) => Err(undecided(format!("the guard could not be run ({e})"))),
    }
}

/// Exit 0 with no output allows and a deny carries its reason. Everything
/// else, from another format to a crash, is undecided.
pub(super) fn read_answer(exit: Option<i32>, stdout: &[u8]) -> Result<(), String> {
    if exit != Some(0) {
        return Err(undecided("the guard failed"));
    }
    if stdout.is_empty() {
        return Ok(());
    }
    let answer: Value = serde_json::from_slice(stdout).unwrap_or(Value::Null);
    let output = &answer["hookSpecificOutput"];
    match (
        output["permissionDecision"].as_str(),
        output["permissionDecisionReason"].as_str(),
    ) {
        (Some("deny"), Some(reason)) if !reason.is_empty() => Err(reason.to_string()),
        _ => Err(undecided("the guard's answer could not be read")),
    }
}
