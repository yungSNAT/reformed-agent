// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! SSH terminal backend – executes commands on a remote host via SSH.

use async_trait::async_trait;
use std::process::Stdio;
use tokio::process::Command as TokioCommand;

use crate::shell::{bounded, output_with_stdin, quote, quote_path, read_command, write_command};
use hermes_core::{subprocess::CommandNoWindowExt, AgentError, CommandOutput, TerminalBackend};

/// Exit status of a background launch whose `$SHELL` cannot run `-c`.
const BACKGROUND_SHELL_MISSING: i32 = 127;

/// Runs before a background launch. The job is not waited for, so a `$SHELL`
/// that is unset, missing or not a shell would otherwise leave nothing running
/// and the call would still exit 0.
const BACKGROUND_SHELL_CHECK: &str = "\"$SHELL\" -c : >/dev/null 2>&1 || { echo \"remote \\$SHELL is unset or cannot run commands with -c\" >&2; exit 127; }; ";

/// A [`TerminalBackend`] that runs commands on a remote machine via SSH.
pub struct SshBackend {
    /// Remote hostname or IP address.
    host: String,
    /// SSH port (default: 22).
    port: u16,
    /// Username for SSH authentication.
    username: Option<String>,
    /// Path to the private key file.
    key_path: Option<String>,
    /// Default timeout in seconds.
    default_timeout: u64,
    /// Maximum output size in bytes.
    max_output_size: usize,
}

impl SshBackend {
    /// Create a new SSH backend.
    pub fn new(
        host: String,
        port: u16,
        username: Option<String>,
        key_path: Option<String>,
        default_timeout: u64,
        max_output_size: usize,
    ) -> Self {
        Self {
            host,
            port,
            username,
            key_path,
            default_timeout,
            max_output_size,
        }
    }

    /// Build the base SSH command arguments (host, port, identity, etc.).
    fn build_ssh_args(&self) -> Vec<String> {
        let mut args = vec![
            "-o".to_string(),
            // Trust a new host on first contact; refuse a changed key of a type already recorded.
            "StrictHostKeyChecking=accept-new".to_string(),
            "-o".to_string(),
            "BatchMode=yes".to_string(), // Non-interactive
            "-o".to_string(),
            "ConnectTimeout=10".to_string(),
        ];

        if self.port != 22 {
            args.push("-p".to_string());
            args.push(self.port.to_string());
        }

        if let Some(ref key) = self.key_path {
            args.push("-i".to_string());
            args.push(key.clone());
        }

        // Build the destination string
        let destination = if let Some(ref user) = self.username {
            format!("{}@{}", user, self.host)
        } else {
            self.host.clone()
        };
        args.push("--".to_string());
        args.push(destination);

        args
    }

    fn truncate_output(&self, s: String) -> String {
        if s.len() > self.max_output_size {
            s[..s.floor_char_boundary(self.max_output_size)].to_string()
        } else {
            s
        }
    }

    fn ssh_command(&self, args: &[String]) -> TokioCommand {
        let mut command = TokioCommand::new("ssh");
        // A timeout drops the future; the local `ssh` must not outlive it.
        command.args(args).stdin(Stdio::null()).kill_on_drop(true);
        command.suppress_windows_console();
        command
    }
}

#[async_trait]
impl TerminalBackend for SshBackend {
    async fn execute_command(
        &self,
        command: &str,
        timeout: Option<u64>,
        workdir: Option<&str>,
        background: bool,
        pty: bool,
    ) -> Result<CommandOutput, AgentError> {
        let timeout_secs = timeout.unwrap_or(self.default_timeout);

        let mut ssh_args = self.build_ssh_args();

        // Build the remote command
        let mut remote_command = String::new();
        if let Some(dir) = workdir {
            remote_command.push_str(&format!("cd {} && ", quote_path(dir)));
        }

        if background {
            // `-c` makes the whole command, not only its last part, the background
            // job; `$SHELL`, which sshd sets, keeps the login shell's syntax.
            remote_command.insert_str(0, BACKGROUND_SHELL_CHECK);
            remote_command.push_str(&format!(
                "nohup \"$SHELL\" -c {} >/dev/null 2>&1 &",
                quote(command)
            ));
        } else {
            remote_command.push_str(command);
        }

        ssh_args.push(remote_command);

        if pty {
            // Insert -t flag for PTY allocation
            ssh_args.insert(0, "-t".to_string());
        }

        let result = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), async {
            let output = self
                .ssh_command(&ssh_args)
                .output()
                .await
                .map_err(|e| AgentError::Io(format!("Failed to execute SSH command: {}", e)))?;

            let stdout = self.truncate_output(String::from_utf8_lossy(&output.stdout).to_string());
            let stderr = self.truncate_output(String::from_utf8_lossy(&output.stderr).to_string());

            if background && output.status.code() == Some(BACKGROUND_SHELL_MISSING) {
                return Err(AgentError::Io(format!(
                    "SSH background launch failed: {}",
                    stderr.trim()
                )));
            }

            Ok(CommandOutput {
                exit_code: output.status.code().unwrap_or(-1),
                stdout,
                stderr,
            })
        })
        .await;

        match result {
            Ok(Ok(output)) => Ok(output),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(AgentError::Timeout(format!(
                "SSH command timed out after {} seconds",
                timeout_secs
            ))),
        }
    }

    async fn read_file(
        &self,
        path: &str,
        offset: Option<u64>,
        limit: Option<u64>,
    ) -> Result<String, AgentError> {
        let mut ssh_args = self.build_ssh_args();
        ssh_args.push(read_command(path, offset, limit));

        let timeout_secs = self.default_timeout;
        let result = tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), async {
            let output = self
                .ssh_command(&ssh_args)
                .output()
                .await
                .map_err(|e| AgentError::Io(format!("Failed to read file via SSH: {}", e)))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(AgentError::Io(format!(
                    "Failed to read file '{}': {}",
                    path, stderr
                )));
            }

            Ok(String::from_utf8_lossy(&output.stdout).to_string())
        })
        .await;

        match result {
            Ok(Ok(content)) => Ok(content),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(AgentError::Timeout(format!(
                "SSH read_file timed out after {} seconds",
                timeout_secs
            ))),
        }
    }

    async fn write_file(&self, path: &str, content: &str) -> Result<(), AgentError> {
        bounded(self.default_timeout, "SSH write_file", async {
            // Ensure parent directory exists
            let parent_dir = std::path::Path::new(path)
                .parent()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();

            if !parent_dir.is_empty() {
                let mkdir_cmd = format!("mkdir -p {}", quote_path(&parent_dir));
                let mut ssh_args = self.build_ssh_args();
                ssh_args.push(mkdir_cmd);

                let mkdir_output = self.ssh_command(&ssh_args).output().await.map_err(|e| {
                    AgentError::Io(format!("Failed to create parent dir via SSH: {}", e))
                })?;

                if !mkdir_output.status.success() {
                    let stderr = String::from_utf8_lossy(&mkdir_output.stderr);
                    return Err(AgentError::Io(format!(
                        "Failed to create parent directory '{}': {}",
                        parent_dir, stderr
                    )));
                }
            }

            // Send the content on stdin, so the remote shell never parses it;
            // `sh` runs the script whatever the login shell is.
            let mut ssh_args = self.build_ssh_args();
            ssh_args.push(format!(
                "sh -c {}",
                quote(&write_command(path, content.len()))
            ));

            let output = output_with_stdin(&mut self.ssh_command(&ssh_args), content.as_bytes())
                .await
                .map_err(|e| AgentError::Io(format!("Failed to write file via SSH: {e}")))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                let stderr = stderr.trim_end();
                return Err(AgentError::Io(format!(
                    "Failed to write file '{path}': {stderr}"
                )));
            }

            Ok(())
        })
        .await
    }

    async fn file_exists(&self, path: &str) -> Result<bool, AgentError> {
        let test_cmd = format!("test -e {}", quote_path(path));
        let mut ssh_args = self.build_ssh_args();
        ssh_args.push(test_cmd);

        bounded(self.default_timeout, "SSH file_exists", async {
            let output = self
                .ssh_command(&ssh_args)
                .output()
                .await
                .map_err(|e| AgentError::Io(format!("Failed to check file via SSH: {}", e)))?;
            Ok(output.status.success())
        })
        .await
    }
}

#[cfg(test)]
#[path = "ssh/ssh_tests.rs"]
mod tests;
