use std::time::Duration;

use super::http_security_tests::{proc_lim, run_rt};
use super::process_guard::run_bounded_process;
use super::*;

#[test]
fn subprocess_env_timeouts_and_pipe_caps_work_end_to_end() {
    if crate::test_env::run_isolated_test(
        module_path!(),
        "subprocess_env_timeouts_and_pipe_caps_work_end_to_end",
    ) {
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    for kv in "OPENAI_API_KEY=secret-openai-999 GH_TOKEN=secret-gh-999 PIPER_SPEAKER=7 \
        VIRTUAL_ENV=venv-7 PIPER_MODEL=env-model"
        .split_whitespace()
    {
        let (k, v) = kv.split_once('=').expect("kv");
        std::env::set_var(k, v);
    }
    std::env::set_var("PIPER_CONFIG", "   ");
    run_rt(async {
        verify_command_hardening(tmp.path()).await;
        verify_piper_hardening(tmp.path()).await;
    });
}

#[cfg(unix)]
const CMD_TEMPLATES: [&str; 5] = [
    "printf '%s:%s:%s:%s' \"$OPENAI_API_KEY\" \"$GH_TOKEN\" \"$PIPER_SPEAKER\" \"$VIRTUAL_ENV\" > {output_path}",
    "head -c 256 /dev/zero | tr '\\0' 'e' >&2; exit 2",
    "sleep 10",
    ": > {output_path}",
    ":",
];

#[cfg(windows)]
const CMD_TEMPLATES: [&str; 5] = [
    "powershell.exe -NoProfile -NonInteractive -Command \"[IO.File]::WriteAllText('{output_path}', ($env:OPENAI_API_KEY + ':' + $env:GH_TOKEN + ':' + $env:PIPER_SPEAKER + ':' + $env:VIRTUAL_ENV))\"",
    "powershell.exe -NoProfile -NonInteractive -Command \"[Console]::Error.Write('e' * 256); exit 2\"",
    "ping.exe -n 20 127.0.0.1",
    "powershell.exe -NoProfile -NonInteractive -Command \"[IO.File]::WriteAllBytes('{output_path}', @())\"",
    "powershell.exe -NoProfile -NonInteractive -Command \"exit 0\"",
];

async fn verify_command_hardening(dir: &Path) {
    let [env_c, err_c, hang_c, empty_c, miss_c] = CMD_TEMPLATES;
    let backend = MultiTtsBackend::with_tts_config(json!({ "providers": {
        "env-c": {"command": env_c, "output_format": "ogg", "model": "demo"},
        "err-c": {"command": err_c, "output_format": "ogg"},
        "hang-c": {"command": hang_c, "timeout_seconds": 0.15},
        "empty-c": {"command": empty_c, "output_format": "ogg"},
        "miss-c": {"command": miss_c, "output_format": "ogg"}
    }}))
    .with_process_limits(proc_lim(5_000, 32));
    let out = dir.join("env.ogg");
    let ok = backend
        .synthesize("hi", None, Some("env-c"), out.to_str(), None)
        .await
        .expect("env");
    assert!(ok.contains("[[audio]]"));
    // A user-configured command keeps the agent's full environment.
    assert_eq!(
        tokio::fs::read_to_string(&out).await.expect("out"),
        "secret-openai-999:secret-gh-999:7:venv-7"
    );
    for (prov, path, needle) in [
        ("err-c", None, "...[truncated]"),
        ("hang-c", None, "timed out"),
        ("empty-c", Some(dir.join("e.ogg")), "produced no output"),
        ("miss-c", Some(dir.join("m.ogg")), "produced no output at"),
    ] {
        let p = path.as_deref().and_then(Path::to_str);
        let err = backend
            .synthesize("hi", None, Some(prov), p, None)
            .await
            .expect_err(prov);
        assert!(err.to_string().contains(needle), "{prov}: {err}");
    }
}

async fn assert_piper_cases(backend: &MultiTtsBackend, cases: &[(&str, Option<&str>, &str)]) {
    for &(text, model, needle) in cases {
        let err = backend
            .piper_tts(text, model, None)
            .await
            .expect_err(needle);
        assert!(err.to_string().contains(needle), "{needle}: {err}");
    }
}

#[cfg(unix)]
async fn verify_piper_hardening(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let script = dir.join("fake-piper.sh");
    let body = "#!/bin/sh\ncase \"$2\" in\n\
        env-model) cat >/dev/null; printf '%s:%s:%s:%s' \"$OPENAI_API_KEY\" \"$GH_TOKEN\" \"$PIPER_SPEAKER\" \"$VIRTUAL_ENV\" > \"$4\" ;;\n\
        err) cat >/dev/null; head -c 128 /dev/zero | tr '\\0' 'z' >&2; exit 2 ;;\n\
        silent) cat >/dev/null; exit 3 ;;\nnoout) cat >/dev/null ;;\nhang) sleep 10 ;;\nesac\n";
    tokio::fs::write(&script, body).await.expect("write");
    tokio::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))
        .await
        .expect("chmod");
    std::env::set_var("PIPER_BINARY", &script);
    let backend = MultiTtsBackend::new().with_process_limits(proc_lim(250, 24));
    let wav = dir.join("p.wav");
    assert!(backend
        .piper_tts("hi", None, wav.to_str())
        .await
        .expect("ok")
        .contains("\"piper\""));
    // Piper keeps the agent's environment minus Hermes-known secrets.
    assert_eq!(
        tokio::fs::read_to_string(&wav).await.expect("wav"),
        "::7:venv-7"
    );
    assert_piper_cases(
        &backend,
        &[
            ("hi", Some("err"), "...[truncated]"),
            ("hi", Some("silent"), "piper exited with status"),
            ("hi", Some("noout"), "failed reading output"),
            ("hi", Some("hang"), "piper timed out"),
        ],
    )
    .await;
    let configured = MultiTtsBackend::with_tts_config(json!({"piper": {"timeout_seconds": 0.2}}));
    assert_piper_cases(&configured, &[("hi", Some("hang"), "timed out after 0.2s")]).await;
}

#[cfg(windows)]
async fn verify_piper_hardening(dir: &Path) {
    std::env::set_var("PIPER_BINARY", "cmd.exe");
    let backend = MultiTtsBackend::new().with_process_limits(proc_lim(5_000, 24));
    let wav = dir.join("p.wav");
    let ok_cmd = format!(
        "@echo off\r\nif defined OPENAI_API_KEY (echo LEAK>\"{}\") else (echo CLEAN:%PIPER_SPEAKER%:%VIRTUAL_ENV%>\"{}\")\r\nexit 0",
        wav.display(),
        wav.display()
    );
    assert!(backend
        .piper_tts(&ok_cmd, None, wav.to_str())
        .await
        .expect("ok")
        .contains("\"piper\""));
    assert!(tokio::fs::read_to_string(&wav)
        .await
        .expect("wav")
        .contains("CLEAN:7:venv-7"));
    let flood = "@echo off\r\necho eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee 1>&2\r\nexit 2";
    assert_piper_cases(
        &backend,
        &[
            (flood, Some("m"), "...[truncated]"),
            ("@echo off\r\nexit 3", Some("m"), "piper exited with status"),
            ("@echo off\r\nexit 0", Some("m"), "failed reading output"),
        ],
    )
    .await;
    let short = MultiTtsBackend::with_tts_config(json!({"piper": {"timeout_seconds": 0.2}}));
    assert_piper_cases(
        &short,
        &[(
            "@echo off\r\nping -n 20 127.0.0.1 >nul",
            Some("m"),
            "timed out after 0.2s",
        )],
    )
    .await;
    std::env::set_var("PIPER_BINARY", dir.join("missing-piper.exe"));
    assert_piper_cases(&backend, &[("hi", Some("m"), "Failed to start piper")]).await;
}

/// Replaces this process's stdin with a pipe, so a child that inherited it
/// would see a FIFO. Runs alone in its own process.
#[cfg(unix)]
#[test]
fn command_provider_gets_no_stdin_from_the_agent() {
    if crate::test_env::run_isolated_test(
        module_path!(),
        "command_provider_gets_no_stdin_from_the_agent",
    ) {
        return;
    }
    let mut fds = [0; 2];
    // SAFETY: plain POSIX calls on descriptors this test owns; the isolated
    // process runs no other test that uses stdin.
    unsafe {
        assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
        assert_eq!(libc::close(fds[1]), 0);
        assert_eq!(libc::dup2(fds[0], 0), 0);
        if fds[0] != 0 {
            assert_eq!(libc::close(fds[0]), 0);
        }
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let out = tmp.path().join("stdin.ogg");
    let backend = MultiTtsBackend::with_tts_config(json!({ "providers": {
        "stdin-c": {"command": "[ -p /dev/stdin ] || printf x > {output_path}", "output_format": "ogg"}
    }}));
    run_rt(async {
        backend
            .synthesize("hi", None, Some("stdin-c"), out.to_str(), None)
            .await
            .expect("command saw a stdin pipe");
    });
    assert_eq!(std::fs::read_to_string(&out).expect("out"), "x");
}

#[test]
fn piper_model_validation_rejects_flag_prefix_and_control_chars() {
    for bad in ["-evil", "--output_file", "model\0bad", "model\nline"] {
        let err = resolve_piper_model(Some(bad)).expect_err("must reject");
        assert!(matches!(err, ToolError::InvalidParams(_)), "{bad:?}: {err}");
    }
}

#[tokio::test]
async fn temp_output_guard_removes_file_unless_disarmed_and_cancelled_process_drops_cleanly() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let doomed = tmp.path().join("auto_temp.wav");
    tokio::fs::write(&doomed, b"partial").await.expect("write");
    {
        let _guard = TempOutputGuard::new(doomed.clone(), true);
    }
    assert!(!doomed.exists(), "armed guard must remove temp file");

    let kept = tmp.path().join("kept.wav");
    tokio::fs::write(&kept, b"done").await.expect("write");
    {
        let mut guard = TempOutputGuard::new(kept.clone(), true);
        guard.disarm();
    }
    assert!(kept.exists(), "disarmed guard must preserve output file");

    #[cfg(unix)]
    let mut cmd = Command::new("/bin/sh");
    #[cfg(unix)]
    cmd.args(["-c", "sleep 10"]);
    #[cfg(windows)]
    let mut cmd = Command::new("ping.exe");
    #[cfg(windows)]
    cmd.args(["-n", "20", "127.0.0.1"]);
    let fut = run_bounded_process(cmd, None, proc_lim(5_000, 64));
    assert!(tokio::time::timeout(Duration::from_millis(40), fut)
        .await
        .is_err());
}

#[cfg(unix)]
async fn assert_descendant_exits(pid_file: &Path) {
    let pid: libc::pid_t = tokio::fs::read_to_string(pid_file)
        .await
        .expect("pid file")
        .trim()
        .parse()
        .expect("pid");
    let mut dead = false;
    for _ in 0..20 {
        // SAFETY: signal 0 only probes whether `pid` is still alive.
        if unsafe { libc::kill(pid, 0) } != 0 {
            dead = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(dead, "descendant pid {pid} survived process-group kill");
}

#[cfg(unix)]
#[tokio::test]
async fn timeout_kills_subprocess_descendant_group() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pid_file = tmp.path().join("child.pid");
    let script = format!("sleep 10 & echo $! > '{}'; wait", pid_file.display());
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", &script]);
    let res = run_bounded_process(cmd, None, proc_lim(200, 64)).await;
    assert!(res.is_err());
    assert_descendant_exits(&pid_file).await;
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_drop_kills_subprocess_descendant_group() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let pid_file = tmp.path().join("drop_child.pid");
    let script = format!("sleep 10 & echo $! > '{}'; wait", pid_file.display());
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", &script]);
    let mut fut = Box::pin(run_bounded_process(cmd, None, proc_lim(5_000, 64)));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut created = false;
    tokio::select! {
        _ = &mut fut => panic!("sleep child exited before cancellation"),
        () = async {
            while tokio::time::Instant::now() < deadline {
                if tokio::fs::read_to_string(&pid_file)
                    .await
                    .is_ok_and(|s| s.ends_with('\n') && s.trim().parse::<libc::pid_t>().is_ok())
                {
                    created = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => {}
    }
    assert!(created, "descendant pid file was not written");
    drop(fut);
    assert_descendant_exits(&pid_file).await;
}
