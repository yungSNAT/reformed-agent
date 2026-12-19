/// Runs `command` under the `bash` that `shell` names. `shell` can stat slow
/// `PATH` entries, so it runs off the async worker and within `timeout`.
async fn run_autopilot_probe_with_shell(
    command: &str,
    cwd: &Path,
    max_tail: usize,
    timeout: Duration,
    shell: fn() -> String,
) -> serde_json::Value {
    let started = jiff::Timestamp::now();
    let output = tokio::time::timeout(timeout, async {
        let shell = tokio::task::spawn_blocking(shell).await?;
        tokio::process::Command::new(shell)
            .arg("-lc")
            .arg(command)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .suppress_windows_console()
            .kill_on_drop(true)
            .output()
            .await
    })
    .await;
    let finished = jiff::Timestamp::now();
    let (exit_code, ok, stdout_tail, stderr_tail) = match output {
        Ok(Ok(output)) => (
            output.status.code().unwrap_or(-1),
            output.status.success(),
            tail_chars(&String::from_utf8_lossy(&output.stdout), max_tail),
            tail_chars(&String::from_utf8_lossy(&output.stderr), max_tail),
        ),
        Ok(Err(err)) => (-1, false, String::new(), format!("spawn failed: {err}")),
        Err(_) => (
            -1,
            false,
            String::new(),
            format!("timed out after {}ms", timeout.as_millis()),
        ),
    };
    serde_json::json!({
        "command": command,
        "exit_code": exit_code,
        "ok": ok,
        "started_at": hermes_core::time::rfc3339(started),
        "finished_at": hermes_core::time::rfc3339(finished),
        "duration_ms": finished.duration_since(started).as_millis().max(0),
        "stdout_tail": stdout_tail,
        "stderr_tail": stderr_tail,
    })
}
