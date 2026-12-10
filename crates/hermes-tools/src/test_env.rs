//! Environment helper shared by this crate's tests.

/// Runs `check` with `vars` set (None removes one), under the shared
/// environment lock, then restores them.
pub(crate) fn with_env<T>(
    vars: &[(&str, Option<&std::path::Path>)],
    check: impl FnOnce() -> T,
) -> T {
    let _lock = hermes_config::managed_gateway::test_lock::lock();
    let _terminal = crate::approval::TEST_ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let saved: Vec<_> = vars
        .iter()
        .map(|(key, _)| (*key, std::env::var_os(key)))
        .collect();
    for (key, value) in vars {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(check));
    for (key, value) in saved.into_iter().rev() {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }
    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

pub(crate) const ISOLATED_TEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn spawn_pipe_reader(
    mut reader: impl std::io::Read + Send + 'static,
) -> std::thread::JoinHandle<std::io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        reader.read_to_end(&mut buf)?;
        Ok(buf)
    })
}

fn kill_process_tree(child: &mut std::process::Child) {
    let pid = child.id();
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &format!("-{pid}")])
            .status();
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Runs `cmd` with piped stdout/stderr read concurrently and kills its process
/// group/tree if it exceeds `timeout`.
pub(crate) fn run_command_bounded(
    cmd: &mut std::process::Command,
    timeout: std::time::Duration,
) -> std::io::Result<std::process::Output> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let stdout_handle = spawn_pipe_reader(child.stdout.take().expect("piped stdout"));
    let stderr_handle = spawn_pipe_reader(child.stderr.take().expect("piped stderr"));

    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            kill_process_tree(&mut child);
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };

    let stdout = stdout_handle.join().expect("stdout reader thread")?;
    let stderr = stderr_handle.join().expect("stderr reader thread")?;

    match status {
        Some(status) => Ok(std::process::Output {
            status,
            stdout,
            stderr,
        }),
        None => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!(
                "subprocess timed out after {}ms\nstdout:\n{}\nstderr:\n{}",
                timeout.as_millis(),
                String::from_utf8_lossy(&stdout),
                String::from_utf8_lossy(&stderr),
            ),
        )),
    }
}

/// Re-runs one test alone in a bounded child test process with the isolation
/// marker set. Returns `true` in the parent once the child passed, and `false`
/// inside the child so the test body runs.
pub(crate) fn run_isolated_test(module: &str, test: &str) -> bool {
    if std::env::var_os("HERMES_COVERAGE_GEN_ISOLATED").is_some() {
        return false;
    }
    let path = format!("{module}::{test}");
    let name = path
        .split_once("::")
        .map_or(path.as_str(), |(_, rest)| rest);
    let mut cmd = std::process::Command::new(std::env::current_exe().expect("test binary"));
    cmd.args([name, "--exact", "--test-threads=1", "--nocapture"])
        .env("HERMES_COVERAGE_GEN_ISOLATED", "1");
    let out = run_command_bounded(&mut cmd, ISOLATED_TEST_TIMEOUT).expect("run the isolated test");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "isolated test {name} failed:\n{stdout}\n{stderr}",
    );
    true
}

mod tests {
    use super::*;

    #[test]
    fn run_command_bounded_kills_timed_out_child_and_captures_output() {
        #[cfg(unix)]
        let mut cmd = {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", "echo bounded-out; echo bounded-err >&2; sleep 10"]);
            c
        };
        #[cfg(windows)]
        let mut cmd = {
            let mut c = std::process::Command::new("cmd");
            c.args([
                "/C",
                "echo bounded-out& echo bounded-err 1>&2& ping -n 11 127.0.0.1 >nul",
            ]);
            c
        };

        let err = run_command_bounded(&mut cmd, std::time::Duration::from_millis(250))
            .expect_err("sleeping child must time out");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        let msg = err.to_string();
        assert!(
            msg.contains("bounded-out"),
            "missing stdout in error: {msg}"
        );
        assert!(
            msg.contains("bounded-err"),
            "missing stderr in error: {msg}"
        );
    }
}
