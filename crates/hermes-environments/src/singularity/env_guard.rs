// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Environment scrubbing and bounded subprocess pipe capture for the
//! Singularity/Apptainer backend.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io;
use std::process::{ExitStatus, Stdio};

use hermes_core::{subprocess_env::normalize_env_passthrough_name, AgentError};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command as TokioCommand};

const STREAM_CHUNK_BYTES: usize = 8 * 1024;
pub(super) const OUTPUT_TAIL_MARGIN_BYTES: usize = 4 * 1024;
pub(super) const MAX_READ_FILE_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_DIAG_OUTPUT_BYTES: usize = 64 * 1024;

const ALLOWED_EXACT_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "TMPDIR",
    "TEMP",
    "TMP",
    "TERM",
    "LANG",
    "XDG_RUNTIME_DIR",
    "SYSTEMROOT",
    "WINDIR",
];

/// Allowed in either letter case, as programs read both. Without them the runtime
/// cannot pull an image from behind a proxy. A proxy URL may carry user
/// information, which then reaches the container as well.
const PROXY_AND_CERTIFICATE_ENV_KEYS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

const ALLOWED_ENV_PREFIXES: &[&str] = &["LC_", "SINGULARITY_", "APPTAINER_"];

/// The runtime sets `NAME` in the container from `SINGULARITYENV_NAME`.
const CONTAINER_ENV_PREFIXES: &[&str] = &["SINGULARITYENV_", "APPTAINERENV_"];

pub(super) struct BoundedOutput {
    pub(super) status: ExitStatus,
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: Vec<u8>,
}

fn matches_env_name(candidate: &str, expected: &str, case_insensitive: bool) -> bool {
    if case_insensitive {
        candidate.eq_ignore_ascii_case(expected)
    } else {
        candidate == expected
    }
}

pub(super) fn is_allowed_env_key_for(key: &str, case_insensitive: bool) -> bool {
    if ALLOWED_EXACT_ENV_KEYS
        .iter()
        .any(|allowed| matches_env_name(key, allowed, case_insensitive))
        || PROXY_AND_CERTIFICATE_ENV_KEYS
            .iter()
            .any(|allowed| key.eq_ignore_ascii_case(allowed))
    {
        return true;
    }
    ALLOWED_ENV_PREFIXES.iter().any(|prefix| {
        key.len() > prefix.len()
            && key
                .get(..prefix.len())
                .is_some_and(|head| matches_env_name(head, prefix, case_insensitive))
    })
}

/// The name that `key` sets inside the container, if it is such a variable.
fn container_env_target(key: &str, case_insensitive: bool) -> Option<&str> {
    CONTAINER_ENV_PREFIXES.iter().find_map(|prefix| {
        let (head, target) = key.split_at_checked(prefix.len())?;
        matches_env_name(head, prefix, case_insensitive).then_some(target)
    })
}

/// Whether the runtime inherits `key`. The container name decides first, so that
/// listing `SINGULARITYENV_GH_TOKEN` for passthrough does not forward the token.
pub(super) fn is_inherited_env_key(
    key: &str,
    passthrough: &BTreeSet<String>,
    case_insensitive: bool,
) -> bool {
    match container_env_target(key, case_insensitive) {
        Some(target) => normalize_env_passthrough_name(target).is_some(),
        None => passthrough.contains(key) || is_allowed_env_key_for(key, case_insensitive),
    }
}

pub(super) fn filter_parent_env<I>(
    vars: I,
    passthrough: &BTreeSet<String>,
    case_insensitive: bool,
) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    vars.into_iter()
        .filter(|(key, _)| {
            key.to_str()
                .is_some_and(|name| is_inherited_env_key(name, passthrough, case_insensitive))
        })
        .collect()
}

pub(super) fn apply_scrubbed_env_from<I>(
    cmd: &mut TokioCommand,
    vars: I,
    passthrough: &BTreeSet<String>,
    case_insensitive: bool,
) where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    let allowed = filter_parent_env(vars, passthrough, case_insensitive);
    cmd.env_clear();
    cmd.envs(allowed);
}

pub(super) fn apply_scrubbed_env(cmd: &mut TokioCommand, configured_passthrough: &[String]) {
    let passthrough = crate::local::subprocess_env_passthrough_set(configured_passthrough);
    apply_scrubbed_env_from(cmd, std::env::vars_os(), &passthrough, cfg!(windows));
}

pub(super) async fn read_bounded_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    max_bytes: usize,
) -> io::Result<Vec<u8>> {
    let mut captured = Vec::new();
    let mut scratch = [0u8; STREAM_CHUNK_BYTES];
    loop {
        let read = reader.read(&mut scratch).await?;
        if read == 0 {
            break;
        }
        let remaining = max_bytes.saturating_sub(captured.len());
        let keep = read.min(remaining);
        captured.extend_from_slice(&scratch[..keep]);
    }
    Ok(captured)
}

pub(super) async fn read_optional_pipe<R: AsyncRead + Unpin>(
    pipe: Option<R>,
    max_bytes: usize,
) -> io::Result<Vec<u8>> {
    match pipe {
        Some(reader) => read_bounded_stream(reader, max_bytes).await,
        None => Ok(Vec::new()),
    }
}

fn spawn_child(cmd: &mut TokioCommand) -> io::Result<Child> {
    #[cfg(unix)]
    let _spawn_guard = crate::local::process_tree::read_fd_allocation_guard();
    cmd.spawn()
}

pub(super) async fn run_bounded_output(
    cmd: &mut TokioCommand,
    stdout_limit: usize,
    stderr_limit: usize,
) -> io::Result<BoundedOutput> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = spawn_child(cmd)?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let (stdout_res, stderr_res) = tokio::join!(
        read_optional_pipe(stdout_pipe, stdout_limit),
        read_optional_pipe(stderr_pipe, stderr_limit),
    );
    let stdout = stdout_res?;
    let stderr = stderr_res?;
    let status = child.wait().await?;
    Ok(BoundedOutput {
        status,
        stdout,
        stderr,
    })
}

pub(super) async fn ensure_parent_dir(
    mkdir: &mut TokioCommand,
    parent_dir: &str,
) -> Result<(), AgentError> {
    let mkdir_output = run_bounded_output(mkdir, MAX_DIAG_OUTPUT_BYTES, MAX_DIAG_OUTPUT_BYTES)
        .await
        .map_err(|e| AgentError::Io(format!("Failed to create parent dir via singularity: {e}")))?;
    if !mkdir_output.status.success() {
        let stderr = String::from_utf8_lossy(&mkdir_output.stderr);
        return Err(AgentError::Io(format!(
            "Failed to create parent directory '{parent_dir}': {stderr}"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "env_guard_tests.rs"]
mod tests;
