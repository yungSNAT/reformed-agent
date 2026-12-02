use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::Read;
use std::ops::{Deref, DerefMut};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use hermes_core::git::{lazy_fetch_guard, GitRead, LazyFetchGuard};
use hermes_core::subprocess::CommandNoWindowExt;

pub(crate) const GIT_OUTPUT_MAX_BYTES: usize = 4 * 1024 * 1024;

/// A prepared `git` command together with any kernel sandbox descriptor that must stay open until
/// `spawn()` completes.
pub(crate) struct SandboxedGit {
    pub(crate) cmd: Command,
    pub(crate) _guard: Option<OwnedFd>,
}

impl Deref for SandboxedGit {
    type Target = Command;

    fn deref(&self) -> &Self::Target {
        &self.cmd
    }
}

impl DerefMut for SandboxedGit {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.cmd
    }
}

pub(crate) fn resolve_git_binary_in(path_env: &OsStr) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_env) {
        let cand = dir.join("git");
        let Ok(meta) = std::fs::metadata(&cand) else {
            continue;
        };
        if meta.is_file() && (meta.permissions().mode() & 0o111 != 0) {
            if let Ok(real) = std::fs::canonicalize(&cand) {
                return Some(real);
            }
        }
    }
    None
}

pub(crate) fn resolve_git_binary() -> Option<PathBuf> {
    let path_env = std::env::var_os("PATH")?;
    resolve_git_binary_in(&path_env)
}

fn read_guards(read: GitRead) -> &'static [&'static str] {
    match read {
        GitRead::Status => &["--ignore-submodules=dirty"],
        GitRead::Diff | GitRead::Log => &[
            "--no-ext-diff",
            "--no-textconv",
            "--ignore-submodules=dirty",
        ],
        GitRead::RevParse | GitRead::LsFiles | GitRead::Branch | GitRead::Config => &[],
    }
}

fn apply_git_env(cmd: &mut Command, guard: LazyFetchGuard, drivers: &BTreeSet<String>) {
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", "")
        .env("GIT_PAGER", "")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS", "")
        .env("GIT_SSH_COMMAND", "false")
        .env("GIT_EXTERNAL_DIFF", "")
        .env_remove("GIT_CONFIG")
        .env_remove("GIT_CONFIG_SYSTEM")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_CEILING_DIRECTORIES")
        .env_remove("GIT_EXEC_PATH")
        .env_remove("GIT_TEMPLATE_DIR");
    if guard == LazyFetchGuard::NoPromisorRemote {
        cmd.env("GIT_NO_LAZY_FETCH", "1");
    }
    let mut idx = 0usize;
    for driver in drivers {
        for (setting, val) in [
            ("clean", ""),
            ("smudge", ""),
            ("process", ""),
            ("required", "false"),
        ] {
            cmd.env(
                format!("GIT_CONFIG_KEY_{idx}"),
                format!("{driver}.{setting}"),
            )
            .env(format!("GIT_CONFIG_VALUE_{idx}"), val);
            idx += 1;
        }
    }
    cmd.env("GIT_CONFIG_COUNT", idx.to_string());
}

pub(crate) fn apply_git_isolation(
    cmd: &mut Command,
    guard: LazyFetchGuard,
    read: GitRead,
    drivers: &BTreeSet<String>,
) {
    apply_git_env(cmd, guard, drivers);
    cmd.arg("--no-optional-locks");
    if guard == LazyFetchGuard::Flag {
        cmd.arg("--no-lazy-fetch");
    }
    cmd.args([
        "-c",
        "core.fsmonitor=",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "diff.external=",
        "-c",
        "log.showSignature=false",
        "-c",
        "status.submoduleSummary=false",
        "-c",
        "diff.submodule=short",
        "-c",
        "submodule.recurse=false",
        "-c",
        "core.excludesFile=",
        "-c",
        "core.attributesFile=",
        "-c",
        "status.relativePaths=false",
        "-c",
        "diff.relative=false",
    ])
    .arg(read.name())
    .args(read_guards(read))
    .stdin(Stdio::null())
    .suppress_windows_console();
}

#[cfg(target_os = "linux")]
pub(crate) use super::git_sandbox_linux::build_sandboxed_command;

#[cfg(target_vendor = "apple")]
pub(crate) use super::git_sandbox_macos::build_sandboxed_command;

#[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
pub(crate) fn build_sandboxed_command(
    _guard: LazyFetchGuard,
    _read: GitRead,
    _drivers: &BTreeSet<String>,
    _repo: &super::git::PinnedRepo,
    _refused: &[super::roots::RefusedEntry],
) -> Option<SandboxedGit> {
    None
}

pub(crate) fn lazy_fetch_mode() -> Option<LazyFetchGuard> {
    lazy_fetch_guard()
}

fn wait_within_deadline(
    mut child: std::process::Child,
    deadline: Instant,
) -> Option<std::process::ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

/// Runs `cmd` with a hard `timeout` and a `GIT_OUTPUT_MAX_BYTES` stdout cap, returning `None` if
/// spawning fails, the deadline expires, or stdout exceeds the cap.
pub(crate) fn run_git_capped<S: AsRef<OsStr>>(
    mut cmd: SandboxedGit,
    args: &[S],
    timeout: Duration,
) -> Option<(bool, Vec<u8>)> {
    if timeout.is_zero() {
        return None;
    }
    cmd.args(args);
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let res = stdout
            .take(GIT_OUTPUT_MAX_BYTES as u64 + 1)
            .read_to_end(&mut buf)
            .map(|_| buf);
        let _ = tx.send(res);
    });
    let deadline = Instant::now() + timeout;
    let status = wait_within_deadline(child, deadline)?;
    let stdout = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()?
        .ok()?;
    if stdout.len() > GIT_OUTPUT_MAX_BYTES {
        return None;
    }
    Some((status.success(), stdout))
}
