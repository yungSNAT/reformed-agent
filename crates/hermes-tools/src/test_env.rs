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

struct PipeReader {
    done: std::sync::mpsc::Receiver<()>,
    handle: std::thread::JoinHandle<std::io::Result<Vec<u8>>>,
}

impl PipeReader {
    fn spawn(mut reader: impl std::io::Read + Send + 'static) -> Self {
        let (done_tx, done) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let res = reader.read_to_end(&mut buf).map(|_| buf);
            let _ = done_tx.send(());
            res
        });
        Self { done, handle }
    }

    fn wait_until(&self, deadline: std::time::Instant) -> bool {
        self.done
            .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .is_ok()
    }

    fn join(self, label: &str) -> std::io::Result<Vec<u8>> {
        self.handle.join().expect(label)
    }
}

fn kill_process_tree(child: &mut std::process::Child) -> bool {
    let pid = child.id();
    #[cfg(unix)]
    let killed = std::process::Command::new("kill")
        .args(["-s", "KILL", "--", &format!("-{pid}")])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    #[cfg(windows)]
    let killed = std::process::Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    #[cfg(not(any(unix, windows)))]
    let killed = false;
    let _ = child.kill();
    let _ = child.wait();
    killed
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
    let stdout_reader = PipeReader::spawn(child.stdout.take().expect("piped stdout"));
    let stderr_reader = PipeReader::spawn(child.stderr.take().expect("piped stderr"));

    let deadline = std::time::Instant::now() + timeout;
    let wait_res = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(Some(status)),
            Ok(None) if std::time::Instant::now() >= deadline => break Ok(None),
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(err) => break Err(err),
        }
    };
    if !matches!(wait_res, Ok(Some(_))) {
        kill_process_tree(&mut child);
    }

    let timed_out_draining = matches!(wait_res, Ok(Some(_)))
        && !(stdout_reader.wait_until(deadline) && stderr_reader.wait_until(deadline));
    if timed_out_draining {
        kill_process_tree(&mut child);
    }

    let stdout_res = stdout_reader.join("stdout reader thread");
    let stderr_res = stderr_reader.join("stderr reader thread");
    let status = if timed_out_draining { None } else { wait_res? };
    let stdout = stdout_res?;
    let stderr = stderr_res?;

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

    #[cfg(unix)]
    #[test]
    fn run_command_bounded_kills_post_exit_descendant_holding_pipes() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "sleep 5 &"]);
        let started = std::time::Instant::now();
        let err = run_command_bounded(&mut cmd, std::time::Duration::from_millis(250))
            .expect_err("descendant holding pipes must time out");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < std::time::Duration::from_secs(3));

        use std::os::unix::process::CommandExt;
        let mut live = std::process::Command::new("sleep");
        live.arg("30").process_group(0);
        let mut live_child = live.spawn().expect("spawn live group");
        assert!(kill_process_tree(&mut live_child));
    }
}
