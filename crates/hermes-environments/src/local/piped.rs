// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Capture a command's output and kill its process group or job on cancellation.
//! On Unix a descendant that starts its own session (`setsid`) can outlive that.

use std::io;
use std::process::{ExitStatus, Stdio};

use tokio::process::{Child, ChildStderr, ChildStdout, Command};

use super::process_tree::{self, ProcessTree};

#[cfg(unix)]
mod interrupt;
#[cfg(test)]
#[cfg(unix)]
mod tests;

/// Owns the process group on Unix or the job on Windows until the command is reaped.
pub struct PipedChild {
    child: Child,
    tree: ProcessTree,
    #[cfg(unix)]
    interrupt: Option<interrupt::InterruptGuard>,
}

impl PipedChild {
    /// Starts a command with piped output and the caller's stdin policy. On
    /// Unix it has no controlling terminal, so it cannot prompt on `/dev/tty`,
    /// and a signal that ends this process kills its group too.
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let (child, tree) = process_tree::spawn_supervised(command)?;
        Ok(Self {
            #[cfg(unix)]
            interrupt: child
                .id()
                .and_then(|pid| interrupt::InterruptGuard::new(pid as libc::pid_t)),
            child,
            tree,
        })
    }

    /// Take both output streams for concurrent reading before calling [`Self::wait`].
    pub fn take_pipes(&mut self) -> (Option<ChildStdout>, Option<ChildStderr>) {
        (self.child.stdout.take(), self.child.stderr.take())
    }

    /// Reap the group leader only once its descendants have closed the output pipes.
    pub async fn wait(mut self) -> io::Result<ExitStatus> {
        #[cfg(unix)]
        {
            // Only this method reaps the child, and it takes `self`.
            let pid = self.child.id().expect("an unreaped child has an ID");
            // As `Child::wait` does, so a command reading stdin can finish.
            drop(self.child.stdin.take());
            process_tree::wait_unreaped(pid).await;
            // Reaping frees the group ID, which must not be signalled after that.
            drop(self.interrupt.take());
        }
        self.child.wait().await
    }
}

impl Drop for PipedChild {
    fn drop(&mut self) {
        // The unreaped leader reserves the group ID. Never signal it after reaping.
        if self.child.id().is_some() {
            let _ = self.tree.kill();
        }
        // `child` is reaped only after this, when its field is dropped.
        #[cfg(unix)]
        drop(self.interrupt.take());
    }
}
