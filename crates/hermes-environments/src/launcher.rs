// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! One launcher for every program a tool starts.
//!
//! `ProgramLauncher` applies the same settings to foreground commands,
//! background processes, scripts and cron jobs: a process group or job object,
//! no console window on Windows, kill-on-drop and captured output. Callers keep
//! their policy choices (environment allowlists, working folder and limits)
//! explicit.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::process::{ExitStatus, Output, Stdio};

use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command as TokioCommand};

use hermes_core::subprocess::CommandNoWindowExt;

use crate::local::process_tree::{self, ProcessTree};

/// Builds and starts one program with the runtime's standard child settings.
#[derive(Debug)]
pub struct ProgramLauncher {
    command: TokioCommand,
}

struct TreeGuard {
    tree: ProcessTree,
    armed: bool,
}

impl TreeGuard {
    fn new(tree: ProcessTree) -> Self {
        Self { tree, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TreeGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.tree.kill();
        }
    }
}

impl ProgramLauncher {
    /// Creates a launcher for `program` with no-window and kill-on-drop set.
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        let mut launcher = Self {
            command: TokioCommand::new(program),
        };
        launcher.command.kill_on_drop(true);
        launcher.suppress_windows_console();
        launcher
    }

    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.command.arg(arg);
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command.args(args);
        self
    }

    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.command.current_dir(dir);
        self
    }

    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.command.env(key, value);
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.command.envs(vars);
        self
    }

    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        self.command.env_remove(key);
        self
    }

    pub fn env_clear(&mut self) -> &mut Self {
        self.command.env_clear();
        self
    }

    pub fn stdin(&mut self, cfg: Stdio) -> &mut Self {
        self.command.stdin(cfg);
        self
    }

    pub fn stdout(&mut self, cfg: Stdio) -> &mut Self {
        self.command.stdout(cfg);
        self
    }

    pub fn stderr(&mut self, cfg: Stdio) -> &mut Self {
        self.command.stderr(cfg);
        self
    }

    pub fn kill_on_drop(&mut self, kill: bool) -> &mut Self {
        self.command.kill_on_drop(kill);
        self
    }

    /// Access to the wrapped command for environment policies that configure
    /// the platform command directly.
    pub fn command_mut(&mut self) -> &mut TokioCommand {
        &mut self.command
    }

    /// Read-only standard command view, for tests and diagnostics.
    pub fn as_std(&self) -> &std::process::Command {
        self.command.as_std()
    }

    /// Converts to a standard command for synchronous callers.
    pub fn into_std_command(self) -> std::process::Command {
        self.command.into_std()
    }

    /// Starts the program in its own process group or Windows job.
    pub fn spawn(&mut self) -> io::Result<(Child, ProcessTree)> {
        process_tree::spawn(&mut self.command)
    }

    /// Starts a macOS PTY child in its own session.
    #[cfg(target_os = "macos")]
    pub fn spawn_in_own_session(&mut self) -> io::Result<(Child, ProcessTree)> {
        process_tree::spawn_in_own_session(&mut self.command)
    }

    /// Runs the program and captures its output, killing its process tree if
    /// the returned future is dropped before the child exits.
    pub async fn output(&mut self) -> io::Result<Output> {
        self.command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let (child, tree) = self.spawn()?;
        let mut guard = TreeGuard::new(tree);
        let output = child.wait_with_output().await;
        guard.disarm();
        output
    }

    /// Runs the program to completion without capturing its output, killing
    /// its process tree if the returned future is dropped before exit.
    pub async fn status(&mut self) -> io::Result<ExitStatus> {
        let (mut child, tree) = self.spawn()?;
        let mut guard = TreeGuard::new(tree);
        child.stdin.take();
        child.stdout.take();
        child.stderr.take();
        let status = child.wait().await;
        guard.disarm();
        status
    }

    /// Runs the program with `content` on standard input and captures output.
    pub async fn output_with_stdin(&mut self, content: &[u8]) -> io::Result<Output> {
        self.command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, tree) = self.spawn()?;
        let mut guard = TreeGuard::new(tree);
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("stdin pipe unavailable"))?;
        let (written, output) = tokio::join!(
            async move { stdin.write_all(content).await },
            child.wait_with_output()
        );
        let output = output?;
        guard.disarm();
        if output.status.success() {
            written?;
        }
        Ok(output)
    }
}

impl CommandNoWindowExt for ProgramLauncher {
    fn suppress_windows_console(&mut self) -> &mut Self {
        self.command.suppress_windows_console();
        self
    }
}
