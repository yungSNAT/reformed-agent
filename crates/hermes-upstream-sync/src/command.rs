//! How the worker runs `git` and `gh`: as the script's
//! `subprocess.run([...], cwd=repo_root, text=True, capture_output=True)`,
//! an argument vector with no shell and the environment passed through
//! untouched, output decoded as UTF-8 with `\r\n` and `\r` read as `\n`.
//!
//! Where the port differs from the script, each where the script raised
//! and stopped the worker or could wait for ever:
//!
//! - output that is not UTF-8, a program that will not start (missing, or
//!   an argument holding NUL) and a run past [`TIMEOUT`] are each a
//!   [`WorkerError`], never an empty result; the script had no timeout;
//! - standard input is empty, where the script's child inherited it;
//! - `gh` is looked up once, when [`Tools::from_env`] runs, where the
//!   script called `shutil.which` before each call.

use std::ffi::OsString;
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

/// How long one `git` or `gh` run may take before it is killed.
pub const TIMEOUT: Duration = Duration::from_secs(300);

/// The programs the worker runs.
pub struct Tools {
    /// `git`, by name from `PATH` unless a path is given.
    pub git: PathBuf,
    /// `gh` where `shutil.which` would find it; `None` skips each `gh` call.
    pub gh: Option<PathBuf>,
    pub timeout: Duration,
}

impl Tools {
    pub fn from_env() -> Tools {
        Tools {
            git: PathBuf::from("git"),
            gh: find("gh", std::env::var_os("PATH")),
            timeout: TIMEOUT,
        }
    }
}

/// `shutil.which(name)` over the directories of `path`.
pub fn find(name: &str, path: Option<OsString>) -> Option<PathBuf> {
    which::which_in(name, path, ".").ok()
}

/// Why a step could not finish. Messages name the program and its
/// subcommand only, never the other arguments or the environment.
#[derive(Debug)]
pub enum WorkerError {
    /// Not started: not found, not executable, or an argument holding NUL.
    Spawn { command: String, error: io::Error },
    /// Still running at the timeout, and killed.
    TimedOut { command: String, after: Duration },
    /// Output that is not UTF-8, where the script raised.
    NotUtf8 { command: String },
    /// A file the worker writes could not be written.
    Write { path: String, error: io::Error },
    /// A delivery id that is not a safe file name; nothing was written.
    DeliveryId(String),
}

impl fmt::Display for WorkerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WorkerError::Spawn { command, error } => write!(f, "{command}: not started: {error}"),
            WorkerError::TimedOut { command, after } => {
                write!(f, "{command}: killed after {} s", after.as_secs_f64())
            }
            WorkerError::NotUtf8 { command } => write!(f, "{command}: output is not UTF-8"),
            WorkerError::Write { path, error } => write!(f, "{path}: not written: {error}"),
            WorkerError::DeliveryId(id) => write!(f, "delivery id {id:?} is not a safe file name"),
        }
    }
}

/// What a finished run printed, and whether it exited 0.
#[derive(Debug)]
pub struct Output {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `program` with `args` in `cwd`, waiting at most `timeout`.
pub fn run(
    program: &Path,
    args: &[&str],
    cwd: &Path,
    timeout: Duration,
) -> Result<Output, WorkerError> {
    let name = program.file_name().unwrap_or(program.as_os_str());
    let command = format!("{} {}", name.to_string_lossy(), args.first().unwrap_or(&""));
    let mut child = Command::new(program)
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| WorkerError::Spawn {
            command: command.clone(),
            error,
        })?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Ok(Some(status)) = child.try_wait() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(WorkerError::TimedOut {
                command,
                after: timeout,
            });
        }
        thread::sleep(Duration::from_millis(5));
    };
    let text = |bytes: thread::JoinHandle<Vec<u8>>| {
        let bytes = bytes.join().unwrap_or_default();
        String::from_utf8(bytes)
            .map(|text| text.replace("\r\n", "\n").replace('\r', "\n"))
            .map_err(|_| WorkerError::NotUtf8 {
                command: command.clone(),
            })
    };
    Ok(Output {
        success: status.success(),
        stdout: text(stdout)?,
        stderr: text(stderr)?,
    })
}

/// Reads a pipe to its end on its own thread, so a child that fills one
/// pipe while the other is unread cannot stall.
fn drain<R: Read + Send + 'static>(stream: Option<R>) -> thread::JoinHandle<Vec<u8>> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stream) = stream {
            let _ = stream.read_to_end(&mut bytes);
        }
        bytes
    })
}
