// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Attach the terminal backend to an existing ChronoVM Edge v1 microVM sandbox.
//!
//! Connects to ChronoVM Edge v1 (`https://chronovm.com` by default, overridable
//! via `CHRONOVM_BASE_URL` for HTTPS or loopback HTTP test fixtures) using
//! `CHRONOVM_API_KEY` and an explicit `CHRONOVM_SANDBOX_ID`.
//!
//! ## Sandbox ownership
//!
//! This backend attaches to an existing user-managed sandbox rather than
//! creating or deleting sandboxes behind `Arc<dyn TerminalBackend>`. That
//! ensures CLI exit or backend switching never leaves orphaned cloud sandboxes
//! running and never deletes a sandbox the user created externally.
//!
//! ## Execution modes (`stdin`, `background`, `pty`)
//!
//! ChronoVM Edge `/exec` executes single-shot foreground commands inside the
//! microVM with no interactive terminal channel:
//!
//! - **`stdin`:** [`TerminalBackend::execute_command`] has no stdin parameter;
//!   commands run non-interactively with stdin closed (`/dev/null`).
//! - **`background == true`:** unsupported; returns [`AgentError::Config`]
//!   without contacting the API or running locally.
//! - **`pty == true`:** unsupported; returns [`AgentError::Config`] without
//!   contacting the API or running locally.
//!
//! ## Credential hygiene
//!
//! `CHRONOVM_API_KEY` is transmitted exclusively in the `Authorization: Bearer`
//! HTTP header with HTTP redirects disabled (`reqwest::redirect::Policy::none`).
//! It is never interpolated into shell commands, query strings, logs, `Debug`
//! output, or [`AgentError`] messages.

use std::fmt;
use std::net::IpAddr;
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use reqwest::redirect::Policy;
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};

use hermes_core::{AgentError, CommandOutput, TerminalBackend};

use crate::shell;

const DEFAULT_BASE_URL: &str = "https://chronovm.com";
/// Extra headroom for JSON envelope fields + base64 expansion (~4/3x) on top of
/// `max_output_size`.
const RESPONSE_ENVELOPE_OVERHEAD: usize = 16 * 1024;

/// A terminal backend attached to an explicitly selected ChronoVM sandbox.
pub struct ChronoVmBackend {
    exec_url: Result<Url, &'static str>,
    api_key: Option<String>,
    default_timeout: u64,
    max_output_size: usize,
    client: Result<Client, String>,
}

impl fmt::Debug for ChronoVmBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChronoVmBackend")
            .field("exec_url", &self.exec_url.as_ref().map(Url::as_str))
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("default_timeout", &self.default_timeout)
            .field("max_output_size", &self.max_output_size)
            .finish()
    }
}

impl ChronoVmBackend {
    /// Attach to an existing ChronoVM sandbox.
    ///
    /// Missing arguments fall back to `CHRONOVM_BASE_URL` (default
    /// `https://chronovm.com`), `CHRONOVM_API_KEY`, and `CHRONOVM_SANDBOX_ID`.
    pub fn new(
        base_url: Option<String>,
        api_key: Option<String>,
        sandbox_id: Option<String>,
        default_timeout: u64,
        max_output_size: usize,
    ) -> Self {
        let base_url_raw = explicit_or_env(base_url, "CHRONOVM_BASE_URL")
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
        let sandbox_id_raw = explicit_or_env(sandbox_id, "CHRONOVM_SANDBOX_ID");

        Self {
            exec_url: build_exec_url(&base_url_raw, sandbox_id_raw.as_deref()),
            api_key: explicit_or_env(api_key, "CHRONOVM_API_KEY"),
            default_timeout,
            max_output_size,
            client: build_http_client(Client::builder()),
        }
    }

    fn exec_request(&self, timeout_secs: u64) -> Result<RequestBuilder, AgentError> {
        let client = self
            .client
            .as_ref()
            .map_err(|message| AgentError::Config(message.clone()))?;
        let url = self
            .exec_url
            .as_ref()
            .map_err(|message| AgentError::Config((*message).into()))?
            .clone();
        let api_key = self
            .api_key
            .as_deref()
            .filter(|key| !key.trim().is_empty())
            .ok_or_else(|| AgentError::Config("CHRONOVM_API_KEY is required".into()))?;
        Ok(client
            .request(Method::POST, url)
            .bearer_auth(api_key)
            .timeout(Duration::from_secs(timeout_secs.max(1))))
    }

    fn max_response_bytes(&self) -> usize {
        // Account for worst-case JSON escaping (up to 6x for control/NUL bytes)
        // plus JSON envelope overhead.
        self.max_output_size
            .saturating_mul(6)
            .saturating_add(RESPONSE_ENVELOPE_OVERHEAD)
    }

    async fn exec_raw(
        &self,
        command: &str,
        timeout_secs: u64,
    ) -> Result<CommandOutput, AgentError> {
        let response = self
            .exec_request(timeout_secs)?
            .json(&ExecRequest {
                command,
                timeout_secs,
            })
            .send()
            .await
            .map_err(|error| request_error("execute", error))?;
        let response = checked(response, "execute")?;
        let body = read_bounded_body(response, self.max_response_bytes(), "execute").await?;
        let data: ExecResponse = serde_json::from_slice(&body)
            .map_err(|_| AgentError::Io("ChronoVM execute response is not valid JSON".into()))?;
        parse_exec_response(data)
    }
}

/// Builds the ChronoVM HTTP client with redirects disabled so bearer tokens
/// are never forwarded across redirect hops.
fn build_http_client(builder: reqwest::ClientBuilder) -> Result<Client, String> {
    builder
        .redirect(Policy::none())
        .build()
        .map_err(|_| "Failed to initialise ChronoVM HTTP client".to_owned())
}

/// Uses an explicit value if `Some` (without falling back to the environment
/// when explicitly empty), or reads `env_var` when `None`.
fn explicit_or_env(explicit: Option<String>, env_var: &str) -> Option<String> {
    match explicit {
        Some(v) => (!v.trim().is_empty()).then_some(v),
        None => std::env::var(env_var).ok().filter(|v| !v.trim().is_empty()),
    }
}

fn is_loopback_host(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|address| address.is_loopback())
    })
}

fn has_allowed_scheme(url: &Url) -> bool {
    url.scheme() == "https" || (url.scheme() == "http" && is_loopback_host(url))
}

fn has_clean_url_parts(url: &Url) -> bool {
    url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

fn build_exec_url(base_url: &str, sandbox_id: Option<&str>) -> Result<Url, &'static str> {
    let id = sandbox_id
        .map(str::trim)
        .filter(|id| {
            !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .ok_or(
            "CHRONOVM_SANDBOX_ID must be a valid sandbox ID (ASCII letters, digits, '-' or '_')",
        )?;
    let mut url = Url::parse(base_url.trim()).map_err(|_| "Invalid ChronoVM base URL")?;
    if !has_allowed_scheme(&url) || !has_clean_url_parts(&url) {
        return Err(
            "ChronoVM base URL must be HTTPS, or HTTP on loopback, without user information, query or fragment",
        );
    }
    url.path_segments_mut()
        .map_err(|_| "Invalid ChronoVM base URL path")?
        .pop_if_empty()
        .extend(["edge", "v1", "sandboxes", id, "exec"]);
    Ok(url)
}

fn parent_dir(path: &str) -> &str {
    match path.rfind('/') {
        None => ".",
        Some(0) => "/",
        Some(idx) => &path[..idx],
    }
}

fn truncate_output(stdout: &mut String, stderr: &mut String, max_output_size: usize) {
    let stdout_limit = stdout.floor_char_boundary(max_output_size.min(stdout.len()));
    stdout.truncate(stdout_limit);
    let remaining = max_output_size.saturating_sub(stdout.len());
    let stderr_limit = stderr.floor_char_boundary(remaining.min(stderr.len()));
    stderr.truncate(stderr_limit);
}

/// Builds a POSIX `sh` command that validates readability, selects only the
/// requested 0-based line page inside the sandbox before base64 encoding, and
/// preserves read/stat failures (missing file, directory, permission denied).
fn paged_read_command(path: &str, offset: Option<u64>, limit: Option<u64>) -> String {
    let quoted = shell::quote_path(path);
    if limit == Some(0) {
        return format!("[ ! -d {quoted} ] && head -c 0 {quoted}");
    }
    if offset.is_none() && limit.is_none() {
        return format!("[ ! -d {quoted} ] && base64 < {quoted}");
    }
    let start = offset.unwrap_or(0).saturating_add(1);
    let sed_expr = match limit {
        Some(n) => {
            let end = start.saturating_add(n - 1);
            if end < u64::MAX {
                format!("{start},{end}p;{end}q")
            } else {
                format!("{start},{end}p")
            }
        }
        None => format!("{start},$p"),
    };
    format!(
        "[ ! -d {quoted} ] && tmp=$(mktemp) && trap 'rm -f -- \"$tmp\"' EXIT && \
         sed -n '{sed_expr}' {quoted} > \"$tmp\" && base64 < \"$tmp\""
    )
}

#[derive(Serialize)]
struct ExecRequest<'a> {
    command: &'a str,
    timeout_secs: u64,
}

#[derive(Deserialize)]
struct ExecDaemonPayload {
    exit_code: Option<i32>,
    clean_stdout: Option<String>,
    stdout: Option<String>,
    stderr: Option<String>,
}

#[derive(Deserialize)]
struct ExecResponse {
    daemon: Option<ExecDaemonPayload>,
    exit_code: Option<i32>,
    clean_stdout: Option<String>,
    stdout: Option<String>,
    stderr: Option<String>,
}

fn parse_exec_response(data: ExecResponse) -> Result<CommandOutput, AgentError> {
    let (exit_code, stdout, stderr) = match data.daemon {
        Some(d) => (
            d.exit_code,
            d.clean_stdout.or(d.stdout).unwrap_or_default(),
            d.stderr.unwrap_or_default(),
        ),
        None => (
            data.exit_code,
            data.clean_stdout.or(data.stdout).unwrap_or_default(),
            data.stderr.unwrap_or_default(),
        ),
    };
    let exit_code = exit_code.ok_or_else(|| {
        AgentError::Io("ChronoVM execute response missing required exit_code".into())
    })?;
    Ok(CommandOutput {
        exit_code,
        stdout,
        stderr,
    })
}

fn request_error(operation: &str, error: reqwest::Error) -> AgentError {
    if error.is_timeout() {
        AgentError::Timeout(format!("ChronoVM {operation} timed out"))
    } else {
        AgentError::Io(format!("ChronoVM {operation} request failed"))
    }
}

fn checked(response: Response, operation: &str) -> Result<Response, AgentError> {
    let status = response.status();
    if status == StatusCode::REQUEST_TIMEOUT || status == StatusCode::GATEWAY_TIMEOUT {
        return Err(AgentError::Timeout(format!(
            "ChronoVM {operation} timed out"
        )));
    }
    if !status.is_success() {
        return Err(AgentError::Io(format!(
            "ChronoVM {operation} returned {status}"
        )));
    }
    Ok(response)
}

async fn read_bounded_body(
    mut response: Response,
    max_bytes: usize,
    operation: &str,
) -> Result<Vec<u8>, AgentError> {
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(AgentError::Io(format!(
            "ChronoVM {operation} response exceeds {max_bytes}-byte limit"
        )));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| request_error(operation, error))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(AgentError::Io(format!(
                "ChronoVM {operation} response exceeds {max_bytes}-byte limit"
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

#[async_trait]
impl TerminalBackend for ChronoVmBackend {
    async fn execute_command(
        &self,
        command: &str,
        timeout: Option<u64>,
        workdir: Option<&str>,
        background: bool,
        pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        if background {
            return Err(AgentError::Config(
                "ChronoVM backend does not support background=true commands; Edge /exec is foreground single-shot only"
                    .into(),
            ));
        }
        if pty {
            return Err(AgentError::Config(
                "ChronoVM backend does not support pty=true interactive sessions; Edge /exec is non-interactive with no PTY or stdin channel"
                    .into(),
            ));
        }

        let timeout_secs = timeout.unwrap_or(self.default_timeout).max(1);
        let full_command = match workdir.map(str::trim).filter(|d| !d.is_empty()) {
            Some(dir) => format!("cd {} || exit $?\n{command}", shell::quote_path(dir)),
            None => command.to_owned(),
        };

        let mut output = self.exec_raw(&full_command, timeout_secs).await?;
        truncate_output(&mut output.stdout, &mut output.stderr, self.max_output_size);
        Ok(output)
    }

    async fn read_file(
        &self,
        path: &str,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, AgentError> {
        let cmd = paged_read_command(path, offset, limit);
        let output = self.exec_raw(&cmd, self.default_timeout.max(1)).await?;
        if output.exit_code != 0 {
            return Err(AgentError::Io(format!(
                "ChronoVM read_file failed for '{path}' (exit {})",
                output.exit_code
            )));
        }
        if limit == Some(0) {
            return Ok(String::new());
        }
        let cleaned: String = output
            .stdout
            .chars()
            .filter(|c| !c.is_ascii_whitespace())
            .collect();
        let bytes = BASE64
            .decode(cleaned.as_bytes())
            .map_err(|_| AgentError::Io("ChronoVM read_file returned invalid base64".into()))?;
        let text = String::from_utf8(bytes)
            .map_err(|_| AgentError::Io(format!("ChronoVM file '{path}' is not valid UTF-8")))?;
        if offset.is_none() && limit.is_none() {
            return Ok(text);
        }
        Ok(text.lines().collect::<Vec<_>>().join("\n"))
    }

    async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError> {
        let encoded = BASE64.encode(content.as_bytes());
        let parent_raw = parent_dir(path);
        let mkdir_prefix = if parent_raw == "." || parent_raw == "/" {
            String::new()
        } else {
            format!("mkdir -p {} && ", shell::quote_path(parent_raw))
        };
        let write_script = shell::write_command(path, content.len());
        let cmd = format!(
            "{mkdir_prefix}dec=$(mktemp) && trap 'rm -f -- \"$dec\"' EXIT && \
             printf '%s' {} | base64 -d > \"$dec\" && ({write_script}) < \"$dec\"",
            shell::quote(&encoded),
        );
        let output = self.exec_raw(&cmd, self.default_timeout.max(1)).await?;
        if output.exit_code != 0 {
            return Err(AgentError::Io(format!(
                "ChronoVM write_file failed for '{path}' (exit {})",
                output.exit_code
            )));
        }
        Ok(())
    }

    async fn file_exists(&self, path: &str) -> Result<bool, AgentError> {
        let cmd = format!("test -e {}", shell::quote_path(path));
        let output = self.exec_raw(&cmd, self.default_timeout.max(1)).await?;
        Ok(output.exit_code == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_exec_url_rejects_missing_sandbox_id() {
        let err = build_exec_url("https://chronovm.com", None).unwrap_err();
        assert!(err.contains("CHRONOVM_SANDBOX_ID"));
        let empty = build_exec_url("https://chronovm.com", Some("   ")).unwrap_err();
        assert!(empty.contains("CHRONOVM_SANDBOX_ID"));
    }

    #[test]
    fn parent_dir_distinguishes_relative_root_and_nested_paths() {
        assert_eq!(parent_dir("notes.txt"), ".");
        assert_eq!(parent_dir("/notes.txt"), "/");
        assert_eq!(parent_dir("sub/notes.txt"), "sub");
        assert_eq!(parent_dir("/a/b/notes.txt"), "/a/b");
    }

    #[test]
    fn paged_read_command_quits_early_for_finite_limits_and_uses_stdin_redirection() {
        let cmd = paged_read_command("/workspace/huge.log", Some(10), Some(3));
        assert!(cmd.contains("sed -n '11,13p;13q'"));
        assert!(cmd.contains("base64 < \"$tmp\""));
        let unpaged = paged_read_command("/workspace/plain.txt", None, None);
        assert!(unpaged.contains("base64 < /workspace/plain.txt"));
    }

    #[test]
    fn paged_read_command_handles_saturated_end_without_early_quit() {
        let cmd = paged_read_command("/workspace/huge.log", Some(1), Some(u64::MAX));
        let expected = format!("sed -n '2,{}p'", u64::MAX);
        assert!(cmd.contains(&expected), "{cmd}");
        assert!(!cmd.contains("p;"), "{cmd}");
    }

    #[tokio::test]
    async fn client_setup_error_surfaces_as_config_error() {
        let client = build_http_client(Client::builder().user_agent("\n"));
        assert!(client.is_err(), "invalid user-agent must fail client build");
        let backend = ChronoVmBackend {
            exec_url: build_exec_url("http://127.0.0.1:1", Some("sbx-1")),
            api_key: Some("cvm_test_key".into()),
            default_timeout: 10,
            max_output_size: 1024,
            client,
        };
        let err = backend
            .execute_command("echo hi", None, None, false, false)
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::Config(_)), "{err:?}");
        assert!(err.to_string().contains("HTTP client"), "{err}");
    }
}
