//! Budgets, path/identifier validation and hardened internal Git runner (`T3C-1`).

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use hermes_core::git::{lazy_fetch_guard, LazyFetchGuard};
use hermes_core::subprocess::CommandNoWindowExt;
use thiserror::Error;

/// Hidden ref namespace for internal turn checkpoints.
/// Note: hidden refs live in the Git object database and are not private storage.
pub const CHECKPOINT_REF_PREFIX: &str = "refs/reformed-checkpoints";

/// Explicit resource caps enforced before inserting objects into Git.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointLimits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_files: usize,
    pub max_retained_turns: usize,
    pub command_timeout: Duration,
}

impl Default for CheckpointLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 2 * 1024 * 1024,
            max_total_bytes: 16 * 1024 * 1024,
            max_files: 256,
            max_retained_turns: 32,
            command_timeout: Duration::from_secs(15),
        }
    }
}

/// Typed failure modes for hardened Git checkpoint operations.
#[derive(Debug, Error)]
pub enum CheckpointError {
    #[error("path is not inside a Git worktree")]
    NotAGitRepo,
    #[error("installed Git version does not support safe checkpointing")]
    UnsupportedGitVersion,
    #[error("invalid checkpoint identifier: {0}")]
    InvalidIdentifier(String),
    #[error("invalid or unsafe relative path: {0}")]
    InvalidPath(String),
    #[error("refusing symlink or non-regular file at path: {0}")]
    SymlinkOrSpecialFile(String),
    #[error("submodules/gitlinks are unsupported in V1 checkpoints: {0}")]
    SubmoduleUnsupported(String),
    #[error("file exceeds per-file checkpoint limit ({bytes} > {limit} bytes): {path}")]
    FileTooLarge {
        path: String,
        bytes: u64,
        limit: u64,
    },
    #[error("checkpoint exceeds total budget ({detail})")]
    BudgetExceeded { detail: String },
    #[error("workspace diverged from expected checkpoint state; refusing destructive restore")]
    WorkspaceDiverged,
    #[error("git checkpoint command timed out")]
    TimedOut,
    #[error("git checkpoint command failed: {0}")]
    GitFailed(String),
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
}

/// Validates a ref component (`session_id` or `turn_id`) strictly as
/// `[A-Za-z0-9._-]{1,64}` with no leading `.` or `-` and no `..`.
pub fn validate_identifier(raw: &str) -> Result<&str, CheckpointError> {
    if raw.is_empty() || raw.len() > 64 {
        return Err(CheckpointError::InvalidIdentifier(
            "must be 1..=64 ASCII characters".into(),
        ));
    }
    if raw.starts_with('.') || raw.starts_with('-') || raw.contains("..") {
        return Err(CheckpointError::InvalidIdentifier(
            "must not start with '.' or '-' or contain '..'".into(),
        ));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(CheckpointError::InvalidIdentifier(
            "must match [A-Za-z0-9._-]+".into(),
        ));
    }
    Ok(raw)
}

/// Validates that `rel` is a safe relative workspace path without traversal,
/// `.git` components, or symlink traversal.
pub fn validate_rel_path(worktree_root: &Path, rel: &Path) -> Result<String, CheckpointError> {
    if rel.is_absolute() || rel.as_os_str().is_empty() {
        return Err(CheckpointError::InvalidPath(rel.display().to_string()));
    }
    let mut parts: Vec<String> = Vec::new();
    let mut cursor = worktree_root.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| CheckpointError::InvalidPath(rel.display().to_string()))?;
                if s.eq_ignore_ascii_case(".git") {
                    return Err(CheckpointError::InvalidPath(rel.display().to_string()));
                }
                cursor.push(seg);
                if let Ok(meta) = std::fs::symlink_metadata(&cursor) {
                    if meta.file_type().is_symlink() {
                        return Err(CheckpointError::SymlinkOrSpecialFile(
                            rel.display().to_string(),
                        ));
                    }
                }
                parts.push(s.to_owned());
            }
            _ => return Err(CheckpointError::InvalidPath(rel.display().to_string())),
        }
    }
    Ok(parts.join("/"))
}

/// Builds a hardened internal Git command that disables hooks, fsmonitor,
/// LFS/clean/smudge filters, external diff, network prompts and lazy fetches.
pub(crate) fn hardened_git_cmd(
    worktree_root: &Path,
    index_file: Option<&Path>,
) -> Result<Command, CheckpointError> {
    let guard = lazy_fetch_guard().ok_or(CheckpointError::UnsupportedGitVersion)?;
    let mut cmd = Command::new("git");
    cmd.current_dir(worktree_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "reformed-checkpoint")
        .env("GIT_AUTHOR_EMAIL", "checkpoint@local")
        .env("GIT_COMMITTER_NAME", "reformed-checkpoint")
        .env("GIT_COMMITTER_EMAIL", "checkpoint@local")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .suppress_windows_console();
    if guard == LazyFetchGuard::Flag {
        cmd.arg("--no-lazy-fetch");
    }
    cmd.args([
        "--no-optional-locks",
        "-c",
        "core.fsmonitor=",
        "-c",
        "core.hooksPath=",
        "-c",
        "core.autocrlf=false",
        "-c",
        "core.safecrlf=false",
        "-c",
        "filter.lfs.clean=",
        "-c",
        "filter.lfs.smudge=",
        "-c",
        "filter.lfs.process=",
        "-c",
        "filter.lfs.required=false",
        "-c",
        "diff.external=",
        "-c",
        "core.sshCommand=false",
    ]);
    if let Some(idx) = index_file {
        cmd.env("GIT_INDEX_FILE", idx);
    }
    Ok(cmd)
}

/// Runs `cmd` with bounded wall-clock timeout and drained stdout/stderr pipes.
pub(crate) fn run_git(mut cmd: Command, timeout: Duration) -> Result<Output, CheckpointError> {
    let mut child = cmd.spawn()?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = stdout_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = stderr_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CheckpointError::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

pub(crate) fn run_git_checked(cmd: Command, timeout: Duration) -> Result<Vec<u8>, CheckpointError> {
    let out = run_git(cmd, timeout)?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(CheckpointError::GitFailed(msg));
    }
    Ok(out.stdout)
}

pub(crate) fn resolve_worktree_info(
    worktree_root: &Path,
    timeout: Duration,
) -> Result<(PathBuf, PathBuf, Option<String>), CheckpointError> {
    let mut top_cmd = hardened_git_cmd(worktree_root, None)?;
    top_cmd.args(["rev-parse", "--show-toplevel", "--git-common-dir"]);
    let raw = run_git(top_cmd, timeout)?;
    if !raw.status.success() {
        return Err(CheckpointError::NotAGitRepo);
    }
    let text = String::from_utf8_lossy(&raw.stdout);
    let mut lines = text.lines();
    let top = PathBuf::from(lines.next().ok_or(CheckpointError::NotAGitRepo)?.trim());
    let common_raw = PathBuf::from(lines.next().ok_or(CheckpointError::NotAGitRepo)?.trim());
    let common = if common_raw.is_absolute() {
        common_raw
    } else {
        top.join(common_raw)
    };
    let mut head_cmd = hardened_git_cmd(&top, None)?;
    head_cmd.args(["rev-parse", "--verify", "HEAD"]);
    let head = run_git(head_cmd, timeout)
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    Ok((top, common, head))
}
