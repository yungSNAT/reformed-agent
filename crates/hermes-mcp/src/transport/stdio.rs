// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashMap;
use std::process::Stdio;

use async_trait::async_trait;
use hermes_core::subprocess::CommandNoWindowExt;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tracing::{error, info, trace};

use super::sandbox_policy::{
    child_env_with_inherited, command_allowed_by_profile, default_allowlist,
    max_message_bytes_from_env, mcp_stderr_log, program_for, sandbox_cwd, sandbox_profile_from_env,
    sanitize_child_env, McpSandboxProfile,
};
use super::{enforce_message_size, McpTransport};
use crate::McpError;

// ---------------------------------------------------------------------------
// StdioTransport
// ---------------------------------------------------------------------------

/// Transport that communicates via stdin/stdout with a child process.
///
/// Frames one JSON message per line, as the MCP specification's stdio
/// transport does, unless built for Hermes' older Content-Length framing.
pub struct StdioTransport {
    /// The command to execute.
    pub(super) command: String,
    /// Arguments for the command.
    pub(super) args: Vec<String>,
    /// Environment variables for the child process.
    env: HashMap<String, String>,
    /// The child process.
    pub(super) child: Option<Child>,
    pub(super) standard_framing: bool,
    pub(super) stdout: Option<BufReader<ChildStdout>>,
    pending_line: Vec<u8>,
    /// Whether a read or write failed, which ends the session even while the
    /// process, or a launcher such as `npx`, is still exiting.
    pub(super) pipe_failed: bool,
    /// Background discovery should not let OAuth helpers prompt on stdin.
    pub(super) suppress_interactive_oauth: bool,
    /// Whether the transport has been started.
    pub(super) started: bool,
}

impl StdioTransport {
    /// Create a new stdio transport for the given command.
    pub fn new(
        command: impl Into<String>,
        args: &[String],
        env: &HashMap<String, String>,
        suppress_interactive_oauth: bool,
    ) -> Self {
        Self {
            command: command.into(),
            args: args.to_vec(),
            env: env.clone(),
            child: None,
            standard_framing: false,
            stdout: None,
            pending_line: Vec::new(),
            pipe_failed: false,
            suppress_interactive_oauth,
            started: false,
        }
    }

    pub(crate) fn with_standard_framing(mut self) -> Self {
        self.standard_framing = true;
        self
    }

    pub(super) fn effective_child_env(
        &self,
        profile: McpSandboxProfile,
    ) -> HashMap<String, String> {
        let mut env = sanitize_child_env(&child_env_with_inherited(&self.env), profile);
        if self.suppress_interactive_oauth {
            env.insert(
                "HERMES_MCP_BACKGROUND_DISCOVERY".to_string(),
                "1".to_string(),
            );
            env.insert(
                "HERMES_MCP_SUPPRESS_INTERACTIVE_OAUTH".to_string(),
                "1".to_string(),
            );
            env.insert("MCP_NONINTERACTIVE".to_string(), "1".to_string());
        }
        env
    }

    fn build_child_command(
        &self,
        sandbox_profile: McpSandboxProfile,
        sanitized_env: &HashMap<String, String>,
    ) -> std::io::Result<Command> {
        let program = program_for(&self.command, sanitized_env)?;
        let mut cmd = Command::new(program);
        cmd.args(&self.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(mcp_stderr_log(&self.command))
            // A server dropped mid-handshake (startup timeout, failed
            // reconnect) may never read stdin to see EOF.
            .kill_on_drop(true);

        if let Some(cwd) = sandbox_cwd(sandbox_profile) {
            cmd.current_dir(cwd);
        }

        cmd.env_clear();
        // Set environment variables
        for (key, value) in sanitized_env {
            cmd.env(key, value);
        }
        cmd.suppress_windows_console();

        Ok(cmd)
    }

    fn spawn_child(
        &self,
        sandbox_profile: McpSandboxProfile,
        sanitized_env: &HashMap<String, String>,
    ) -> std::io::Result<Child> {
        self.build_child_command(sandbox_profile, sanitized_env)?
            .spawn()
    }
}

#[async_trait]
impl McpTransport for StdioTransport {
    async fn start(&mut self) -> Result<(), McpError> {
        if self.started {
            return Err(McpError::ConnectionError(
                "Transport already started".to_string(),
            ));
        }

        let sandbox_profile = sandbox_profile_from_env();
        let allowlist = default_allowlist();
        if !command_allowed_by_profile(sandbox_profile, &self.command, &allowlist) {
            return Err(McpError::Forbidden(format!(
                "MCP command '{}' blocked by sandbox profile '{}' (allowlist: {})",
                self.command,
                sandbox_profile.as_str(),
                if allowlist.is_empty() {
                    "(none)".to_string()
                } else {
                    allowlist.join(",")
                }
            )));
        }
        let sanitized_env = self.effective_child_env(sandbox_profile);

        info!(
            "Starting MCP stdio transport: {} {:?}",
            self.command, self.args
        );

        let mut child = self
            .spawn_child(sandbox_profile, &sanitized_env)
            .map_err(|e| {
                McpError::ConnectionError(format!(
                    "Failed to spawn process '{}': {}",
                    self.command, e
                ))
            })?;

        self.stdout = child.stdout.take().map(BufReader::new);
        self.child = Some(child);
        self.started = true;

        Ok(())
    }

    async fn send(&mut self, message: Value) -> Result<(), McpError> {
        let child = self
            .child
            .as_mut()
            .ok_or(McpError::ConnectionError("Process not started".to_string()))?;

        let stdin = child
            .stdin
            .as_mut()
            .ok_or(McpError::ConnectionError("stdin not available".to_string()))?;

        let body = message.to_string();
        let max_message_bytes = max_message_bytes_from_env();
        enforce_message_size(body.len(), max_message_bytes)?;
        trace!("Sending MCP message: {} bytes", body.len());

        // A failed write or flush leaves the frame without its final byte, so the server cannot
        // have read the request; the client may then resend it.
        let frame = if self.standard_framing {
            format!("{body}\n")
        } else {
            format!("Content-Length: {}\r\n\r\n{body}", body.len())
        };
        let written = write_framed_message(stdin, frame.as_bytes()).await;
        if written.is_err() {
            self.pipe_failed = true;
        }
        written
    }

    async fn receive(&mut self) -> Result<Value, McpError> {
        let limit = max_message_bytes_from_env();
        let stdout = self
            .stdout
            .as_mut()
            .ok_or(McpError::ConnectionError("Process not started".to_string()))?;
        let received = if self.standard_framing {
            read_stdio_line(stdout, &mut self.pending_line, limit).await
        } else {
            read_content_length_message(stdout, limit).await
        };
        if matches!(
            received,
            Err(McpError::ConnectionClosed | McpError::ConnectionError(_))
        ) {
            self.pipe_failed = true;
        }
        received
    }

    fn server_gone(&mut self) -> bool {
        self.pipe_failed
            || self
                .child
                .as_mut()
                .is_some_and(|child| matches!(child.try_wait(), Ok(Some(_))))
    }

    async fn close(&mut self) -> Result<(), McpError> {
        if let Some(mut child) = self.child.take() {
            info!("Shutting down MCP stdio process");
            // Try graceful shutdown first
            match child.kill().await {
                Ok(()) => {
                    // Wait for the process to exit
                    let _ = child.wait().await;
                }
                Err(e) => {
                    error!("Failed to kill MCP process: {}", e);
                }
            }
        }
        self.stdout = None;
        self.pending_line.clear();
        self.started = false;
        Ok(())
    }
}

/// Longest header line, and most header lines, a Content-Length message
/// may carry.
const MAX_HEADER_LINE_BYTES: u64 = 1024;
const MAX_HEADER_LINES: usize = 32;

async fn read_content_length_header_line(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
) -> Result<String, McpError> {
    let mut line = Vec::new();
    (&mut *reader)
        .take(MAX_HEADER_LINE_BYTES)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|e| McpError::ConnectionError(format!("Read header failed: {}", e)))?;
    if !line.ends_with(b"\n") {
        if line.len() as u64 >= MAX_HEADER_LINE_BYTES {
            return Err(McpError::Protocol {
                code: -32700,
                message: format!("MCP header line longer than {MAX_HEADER_LINE_BYTES} bytes"),
            });
        }
        return Err(McpError::ConnectionClosed);
    }
    Ok(String::from_utf8_lossy(&line).into_owned())
}

async fn read_content_length_header(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
) -> Result<usize, McpError> {
    // Read header lines up to the empty line that ends them.
    let mut content_length: usize = 0;
    let mut header_lines = 0;
    loop {
        let line = read_content_length_header_line(reader).await?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if trimmed.starts_with('{') || trimmed.starts_with('[') {
            return Err(McpError::Protocol {
                code: -32700,
                message: "the server sent newline-delimited JSON, not Content-Length headers; remove stdio_mode: legacy_framed for it".to_string(),
            });
        }
        header_lines += 1;
        if header_lines > MAX_HEADER_LINES {
            return Err(McpError::Protocol {
                code: -32700,
                message: format!("more than {MAX_HEADER_LINES} MCP header lines"),
            });
        }
        if let Some((_, value)) = trimmed
            .split_once(':')
            .filter(|(name, _)| name.trim().eq_ignore_ascii_case("Content-Length"))
        {
            content_length = value
                .trim()
                .parse::<usize>()
                .map_err(|e| McpError::Protocol {
                    code: -32700,
                    message: format!("Invalid Content-Length: {}", e),
                })?;
        }
    }
    if content_length == 0 {
        return Err(McpError::Protocol {
            code: -32700,
            message: "Missing Content-Length header".to_string(),
        });
    }
    Ok(content_length)
}

/// Reads one Content-Length framed message from a reader kept across calls,
/// so bytes read past this message stay for the next.
pub(super) async fn read_content_length_message(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    limit: usize,
) -> Result<Value, McpError> {
    let content_length = read_content_length_header(reader).await?;
    enforce_message_size(content_length, limit)?;

    // Read the JSON body
    let mut body_buf = vec![0u8; content_length];
    reader
        .read_exact(&mut body_buf)
        .await
        .map_err(|e| McpError::ConnectionError(format!("Read body failed: {}", e)))?;

    trace!("Received MCP message: {} bytes", body_buf.len());

    serde_json::from_slice(&body_buf).map_err(|e| McpError::Protocol {
        code: -32700,
        message: format!("JSON parse error: {}", e),
    })
}

pub(super) async fn read_stdio_line(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
    pending: &mut Vec<u8>,
    limit: usize,
) -> Result<Value, McpError> {
    loop {
        // Keep partial bytes across an interrupted discovery read. The extra two
        // bytes accommodate CRLF without counting the delimiter against the limit.
        let remaining = limit.saturating_add(2).saturating_sub(pending.len());
        (&mut *reader)
            .take(remaining as u64)
            .read_until(b'\n', pending)
            .await
            .map_err(|e| McpError::ConnectionError(format!("Read message failed: {e}")))?;
        let bytes = std::mem::take(pending);
        let Some(body) = bytes.strip_suffix(b"\n") else {
            enforce_message_size(bytes.len(), limit)?;
            return Err(McpError::ConnectionClosed);
        };
        let body = body.strip_suffix(b"\r").unwrap_or(body);
        // A blank line carries no message; Content-Length framing skipped them.
        if body.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        enforce_message_size(body.len(), limit)?;
        if body
            .get(..15)
            .is_some_and(|start| start.eq_ignore_ascii_case(b"Content-Length:"))
        {
            return Err(McpError::Protocol {
                code: -32700,
                message: "the server sent a Content-Length header, not one JSON message per line; set stdio_mode: legacy_framed for it".to_string(),
            });
        }
        return serde_json::from_slice(body).map_err(|e| McpError::Protocol {
            code: -32700,
            message: format!("JSON parse error: {e}"),
        });
    }
}

/// Skips leading whitespace and reports whether the next message is
/// Content-Length framed (it does not open with a JSON brace or bracket).
/// `None` at end of input. Consumes nothing past the whitespace.
pub(super) async fn sniff_content_length_framing(
    reader: &mut (impl tokio::io::AsyncBufRead + Unpin),
) -> Result<Option<bool>, McpError> {
    loop {
        let buf = reader
            .fill_buf()
            .await
            .map_err(|e| McpError::ConnectionError(format!("Read message failed: {e}")))?;
        if buf.is_empty() {
            return Ok(None);
        }
        if buf.starts_with(&[0xEF, 0xBB, 0xBF]) {
            reader.consume(3);
            continue;
        }
        let blank = buf.iter().take_while(|b| b.is_ascii_whitespace()).count();
        if let Some(&first) = buf.get(blank) {
            reader.consume(blank);
            return Ok(Some(!matches!(first, b'{' | b'[')));
        }
        reader.consume(blank);
    }
}

pub(super) async fn write_framed_message(
    writer: &mut (impl AsyncWriteExt + Unpin),
    frame: &[u8],
) -> Result<(), McpError> {
    writer
        .write_all(frame)
        .await
        .map_err(|e| McpError::ConnectionError(format!("Write message failed: {}", e)))?;
    writer
        .flush()
        .await
        .map_err(|e| McpError::ConnectionError(format!("Flush failed: {}", e)))
}

#[cfg(test)]
mod spawn_tests {
    use super::*;

    #[tokio::test]
    async fn spawn_child_strict_profile_applies_sandbox_cwd_before_spawning() {
        let transport = StdioTransport::new(
            "/__hermes_nonexistent_mcp_stdio_binary__",
            &[],
            &HashMap::new(),
            false,
        );
        let strict_cmd = transport
            .build_child_command(McpSandboxProfile::Strict, &HashMap::new())
            .expect("strict child command should build");
        assert_eq!(
            strict_cmd.as_std().get_current_dir(),
            sandbox_cwd(McpSandboxProfile::Strict).as_deref()
        );
        assert!(strict_cmd.as_std().get_current_dir().is_some());

        let balanced_cmd = transport
            .build_child_command(McpSandboxProfile::Balanced, &HashMap::new())
            .expect("balanced child command should build");
        assert_eq!(
            balanced_cmd.as_std().get_current_dir(),
            sandbox_cwd(McpSandboxProfile::Balanced).as_deref()
        );

        let err = transport
            .spawn_child(McpSandboxProfile::Strict, &HashMap::new())
            .expect_err("nonexistent binary should fail to spawn");
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    }

    #[tokio::test]
    async fn overlong_header_line_reports_json_rpc_parse_error_code() {
        let mut reader = BufReader::new(&[b'X'; 2048][..]);
        let err = read_content_length_message(&mut reader, 64)
            .await
            .expect_err("overlong header line must fail");
        assert!(matches!(
            err,
            McpError::Protocol { code: -32700, ref message } if message.contains("longer than")
        ));
    }
}
