//! SSH terminal backend – executes commands on a remote host via SSH.

use async_trait::async_trait;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::process::Command as TokioCommand;

use crate::file_sync::{FileSync, SyncOutcome};
use crate::shell::{bounded, output_with_stdin, quote, quote_path, read_command, write_command};
use hermes_core::subprocess_env::SUBPROCESS_ENV_PASSTHROUGH_VAR;
use hermes_core::{subprocess::CommandNoWindowExt, AgentError, CommandOutput, TerminalBackend};

mod env_forward;
mod options;
mod sync;

#[cfg(test)]
mod optout_tests;
#[cfg(test)]
mod sync_optout_tests;
#[cfg(test)]
mod tests;
#[cfg(all(test, unix))]
mod unix_fixture_tests;

pub use env_forward::{parse_ssh_env_names, validate_ssh_env_name};
pub use options::{
    SshOptions, HERMES_SSH_PASSTHROUGH_ENV_VAR, HERMES_SSH_SYNC_FILES_ENV,
    TERMINAL_SSH_PASSTHROUGH_ENV_VAR, TERMINAL_SSH_SYNC_FILES_ENV,
};
pub use sync::SshAutoSyncSpec;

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
    /// Opt-out controls for automatic file synchronization and env passthrough.
    options: SshOptions,
    /// Optional automatic pre/post-command file synchronization specification.
    auto_sync: Option<SshAutoSyncSpec>,
    /// Validated host environment variable names forwarded via OpenSSH `SendEnv`.
    passthrough_env_names: BTreeSet<String>,
    /// Validated caller environment pairs exported before remote command execution.
    passthrough_env_vars: BTreeMap<String, String>,
    /// Executable invoked for SSH commands (defaults to `"ssh"`).
    ssh_program: String,
}

impl SshBackend {
    /// Create a new SSH backend with opt-out defaults resolved from environment
    /// variables (both `ssh_sync_files` and `ssh_passthrough_env` default to `true`).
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
            options: SshOptions::from_env(),
            auto_sync: None,
            passthrough_env_names: BTreeSet::new(),
            passthrough_env_vars: BTreeMap::new(),
            ssh_program: "ssh".to_string(),
        }
    }

    /// Replace the SSH opt-out controls on this backend.
    #[must_use]
    pub fn with_options(mut self, options: SshOptions) -> Self {
        self.options = options;
        self
    }

    /// Return the active SSH opt-out controls.
    #[must_use]
    pub fn options(&self) -> SshOptions {
        self.options
    }

    /// Configure whether automatic SSH file synchronization (`ssh_sync_files`) is enabled.
    #[must_use]
    pub fn with_sync_files(mut self, enabled: bool) -> Self {
        self.options.set_sync_files(enabled);
        self
    }

    /// Enable or disable automatic SSH file synchronization in place.
    pub fn set_sync_files(&mut self, enabled: bool) {
        self.options.set_sync_files(enabled);
    }

    /// Whether automatic SSH file synchronization (`ssh_sync_files`) is enabled.
    #[must_use]
    pub fn sync_files_enabled(&self) -> bool {
        self.options.sync_files_enabled()
    }

    /// Configure whether SSH passthrough environment forwarding (`ssh_passthrough_env`)
    /// is enabled.
    #[must_use]
    pub fn with_passthrough_env(mut self, enabled: bool) -> Self {
        self.options.set_passthrough_env(enabled);
        self
    }

    /// Enable or disable SSH passthrough environment forwarding in place.
    pub fn set_passthrough_env(&mut self, enabled: bool) {
        self.options.set_passthrough_env(enabled);
    }

    /// Whether SSH passthrough environment forwarding (`ssh_passthrough_env`) is enabled.
    #[must_use]
    pub fn passthrough_env_enabled(&self) -> bool {
        self.options.passthrough_env_enabled()
    }

    /// Attach an automatic pre/post-command file sync specification.
    ///
    /// Automatic sync runs only while `sync_files_enabled()` is `true`.
    #[must_use]
    pub fn with_auto_sync(mut self, spec: SshAutoSyncSpec) -> Self {
        self.auto_sync = Some(spec);
        self
    }

    /// Configure validated host environment variable names forwarded via `-o SendEnv=...`
    /// when `passthrough_env_enabled()` is `true`.
    #[must_use]
    pub fn with_passthrough_env_names<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.passthrough_env_names = env_forward::sanitize_env_names(names);
        self
    }

    /// Merge validated environment variable names from a delimited string (such as
    /// `HERMES_SUBPROCESS_ENV_PASSTHROUGH`) into the `SendEnv` allowlist.
    #[must_use]
    pub fn with_passthrough_env_list(mut self, raw: &str) -> Self {
        self.passthrough_env_names
            .extend(env_forward::parse_ssh_env_names(raw));
        self
    }

    /// Merge validated variable names from `HERMES_SUBPROCESS_ENV_PASSTHROUGH`
    /// into the `SendEnv` allowlist.
    #[must_use]
    pub fn with_process_passthrough_env(self) -> Self {
        let raw = std::env::var(SUBPROCESS_ENV_PASSTHROUGH_VAR).unwrap_or_default();
        self.with_passthrough_env_list(&raw)
    }

    /// Configure validated caller `(name, value)` environment pairs exported into
    /// remote commands when `passthrough_env_enabled()` is `true`.
    #[must_use]
    pub fn with_passthrough_env_vars<I, K, V>(mut self, vars: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        self.passthrough_env_vars = env_forward::sanitize_env_vars(vars);
        self
    }

    /// Return the validated `SendEnv` variable names configured on this backend.
    #[must_use]
    pub fn passthrough_env_names(&self) -> &BTreeSet<String> {
        &self.passthrough_env_names
    }

    /// Return the validated caller environment pairs configured on this backend.
    #[must_use]
    pub fn passthrough_env_vars(&self) -> &BTreeMap<String, String> {
        &self.passthrough_env_vars
    }

    /// Create a [`FileSync`] bound to this SSH backend that inherits its
    /// `ssh_sync_files` opt-out setting.
    #[must_use]
    pub fn file_sync(self: &Arc<Self>, local_root: PathBuf) -> FileSync {
        let cloned = Arc::clone(self);
        let remote: Arc<dyn TerminalBackend> = cloned;
        FileSync::new(local_root, remote).with_sync_enabled(self.sync_files_enabled())
    }

    /// Upload relative `paths` from `local_root` to the remote host, or return
    /// [`SyncOutcome::SkippedDisabled`] when `ssh_sync_files` is `false`.
    pub async fn sync_files_to_remote(
        &self,
        local_root: &Path,
        paths: &[PathBuf],
    ) -> Result<SyncOutcome, AgentError> {
        sync::sync_files_to_remote_with(self.options.ssh_sync_files, local_root, self, paths).await
    }

    /// Download relative `paths` from the remote host into `local_root`, or
    /// return [`SyncOutcome::SkippedDisabled`] when `ssh_sync_files` is `false`.
    pub async fn sync_files_from_remote(
        &self,
        local_root: &Path,
        paths: &[PathBuf],
    ) -> Result<SyncOutcome, AgentError> {
        sync::sync_files_from_remote_with(self.options.ssh_sync_files, local_root, self, paths)
            .await
    }

    #[cfg(test)]
    pub(crate) fn with_ssh_program(mut self, program: impl Into<String>) -> Self {
        self.ssh_program = program.into();
        self
    }

    /// Build the base SSH command arguments (host, port, identity, etc.).
    pub(crate) fn build_ssh_args(&self) -> Vec<String> {
        let mut args = vec![
            "-o".to_string(),
            // Trust a new host on first contact; refuse a changed key of a type already recorded.
            "StrictHostKeyChecking=accept-new".to_string(),
            "-o".to_string(),
            "BatchMode=yes".to_string(), // Non-interactive
            "-o".to_string(),
            "ConnectTimeout=10".to_string(),
        ];

        env_forward::append_send_env_args(
            &mut args,
            self.options.ssh_passthrough_env,
            &self.passthrough_env_names,
        );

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

    pub(crate) fn build_remote_command(
        &self,
        command: &str,
        workdir: Option<&str>,
        background: bool,
    ) -> String {
        let export_prefix = env_forward::build_export_prefix(
            self.options.ssh_passthrough_env,
            &self.passthrough_env_vars,
        );
        env_forward::build_remote_command(
            command,
            workdir,
            background,
            BACKGROUND_SHELL_CHECK,
            export_prefix.as_deref(),
        )
    }

    pub(crate) fn build_execute_args(
        &self,
        command: &str,
        workdir: Option<&str>,
        background: bool,
        pty: bool,
    ) -> Vec<String> {
        let mut ssh_args = self.build_ssh_args();
        ssh_args.push(self.build_remote_command(command, workdir, background));
        if pty {
            // Insert -t flag for PTY allocation
            ssh_args.insert(0, "-t".to_string());
        }
        ssh_args
    }

    async fn sync_before_command(&self) -> Result<SyncOutcome, AgentError> {
        sync::sync_before_command_with(self.options.ssh_sync_files, self.auto_sync.as_ref(), self)
            .await
    }

    async fn sync_after_command(&self) -> Result<SyncOutcome, AgentError> {
        sync::sync_after_command_with(self.options.ssh_sync_files, self.auto_sync.as_ref(), self)
            .await
    }

    fn truncate_output(&self, s: String) -> String {
        if s.len() > self.max_output_size {
            s[..s.floor_char_boundary(self.max_output_size)].to_string()
        } else {
            s
        }
    }

    fn ssh_command(&self, args: &[String]) -> TokioCommand {
        let mut command = TokioCommand::new(&self.ssh_program);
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
        let ssh_args = self.build_execute_args(command, workdir, background, pty);
        self.sync_before_command().await?;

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
            Ok(Ok(output)) => {
                self.sync_after_command().await?;
                Ok(output)
            }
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
