//! Windows process-tree kill for `script_helpers`. Mutation testing runs on
//! Linux, where this file is not compiled, so `.cargo/mutants.toml` excludes it.

use std::process::{Command, Stdio};
use std::time::Instant;

use super::{poll_child, POST_KILL_DRAIN_TIMEOUT};

/// Starts `taskkill /T` on the tree under `pid` and waits for it no longer than
/// `POST_KILL_DRAIN_TIMEOUT`: on a loaded host `taskkill` can take seconds, and a
/// timeout must not wait on it. A `taskkill` still running carries on alone.
pub(super) fn kill_process_group(pid: u32) -> bool {
    let child = Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    wait_for_taskkill(child)
}

fn wait_for_taskkill(child: std::io::Result<std::process::Child>) -> bool {
    let Ok(mut taskkill) = child else {
        return false;
    };
    let deadline = Some(Instant::now() + POST_KILL_DRAIN_TIMEOUT);
    poll_child(|| taskkill.try_wait(), deadline, "taskkill")
        .is_ok_and(|status| status.is_some_and(|s| s.success()))
}

#[test]
fn missing_taskkill_reports_failure() {
    assert!(!wait_for_taskkill(Err(std::io::ErrorKind::NotFound.into())));
}
