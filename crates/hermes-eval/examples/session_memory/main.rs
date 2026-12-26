// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Memory of N one-shot sessions running at once (Linux only: it samples `/proc`).
//!
//! Each session runs the given command with only `PATH`, its own `HOME` and its own
//! `HERMES_HOME` in its environment. `HERMES_HOME/config.yaml` is the `--config` template with
//! `{base_url}` replaced by that session's URL on a local mock provider, which answers
//! `POST .../chat/completions` with a fixed short reply after `--delay-ms` and anything else
//! with 404. Each session's stderr goes to `stderr.log` in its home.
//! Every `--interval-ms` the runner sums the resident set (RSS) and the proportional set
//! (PSS, which shares each shared page amongst the processes mapping it) over every process
//! of every session, until every session is reaped and no counted process is left in its
//! group, or `--timeout-ms` passes.
//! It then prints one JSON line; a run it marks `"valid": false` exits with status 1.
//!
//! ```text
//! cargo run --release -p hermes-eval --example session_memory -- --sessions 5 \
//!   --config config.yaml --work /tmp/sessions -- reformed -z 'Reply with ok.'
//! ```

#[cfg(target_os = "linux")]
fn run_main(
    parsed: clap::error::Result<linux::Args>,
    proc_root: &std::path::Path,
) -> Result<std::process::ExitCode, linux::Failure> {
    let args = match parsed {
        Ok(args) => args,
        Err(error) if !error.use_stderr() => {
            error.print()?;
            return Ok(std::process::ExitCode::SUCCESS);
        }
        Err(error) => return Err(linux::Failure::from(error)),
    };
    // In another pid namespace's `/proc` the sessions' pids would name other processes.
    if !linux::same_pid_namespace(
        std::fs::read(proc_root.join("self/status")),
        std::process::id(),
    ) {
        return Err(linux::Failure::from(
            "/proc/self/status does not give this process's pid as its only one, so /proc is not mounted, is from another pid namespace or does not report NSpid",
        ));
    }
    let report = linux::run_cli(Ok(args), proc_root)?;
    println!("{report}");
    Ok(if report["valid"] == true {
        std::process::ExitCode::SUCCESS
    } else {
        std::process::ExitCode::FAILURE
    })
}

#[cfg(target_os = "linux")]
fn main() -> Result<std::process::ExitCode, linux::Failure> {
    run_main(clap::Parser::try_parse(), std::path::Path::new("/proc"))
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("session_memory samples /proc and runs on Linux only");
    std::process::exit(2);
}

#[cfg(target_os = "linux")]
mod linux;
