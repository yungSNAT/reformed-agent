use super::*;
use crate::local::tests::{
    assert_wait_exited, block_on, child_passed, child_test_command, clean_test_backend,
    started_session_id, wait_for_process_log,
};
use hermes_core::{AgentError, TerminalBackend};
use std::os::fd::FromRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tempfile::tempdir;

#[test]
fn openpty_and_pipe_set_cloexec_under_concurrent_spawn() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_none() {
        assert!(child_passed(child_test_command(
            "local::macos_pty::tests::openpty_and_pipe_set_cloexec_under_concurrent_spawn",
            &[],
        )));
        return;
    }

    block_on(async {
        let (master, slave, _) = openpty_cloexec().unwrap();
        let (rx, tx) = pipe_cloexec().unwrap();
        for fd in [
            master.as_raw_fd(),
            slave.as_raw_fd(),
            rx.as_raw_fd(),
            tx.as_raw_fd(),
        ] {
            // SAFETY: descriptor is open for this test scope.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            assert_ne!(flags, -1, "{}", io::Error::last_os_error());
            assert_ne!(flags & libc::FD_CLOEXEC, 0, "fd {fd} lacked FD_CLOEXEC");
        }

        struct WorkerGuard {
            stop: Arc<AtomicBool>,
            handle: Option<std::thread::JoinHandle<()>>,
        }
        impl Drop for WorkerGuard {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Relaxed);
                if let Some(handle) = self.handle.take() {
                    let _ = handle.join();
                }
            }
        }

        let rt = tokio::runtime::Handle::current();
        let stop = Arc::new(AtomicBool::new(false));
        let spawned_count = Arc::new(AtomicUsize::new(0));
        let worker_stop = Arc::clone(&stop);
        let worker_count = Arc::clone(&spawned_count);
        let mut guard = WorkerGuard {
            stop: Arc::clone(&stop),
            handle: Some(std::thread::spawn(move || {
                let _enter = rt.enter();
                let mut children = Vec::new();
                while !worker_stop.load(Ordering::Relaxed) {
                    let mut cmd = TokioCommand::new("sh");
                    cmd.args(["-c", "sleep 0.4"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null());
                    if let Ok((child, tree)) = process_tree::spawn(&mut cmd) {
                        worker_count.fetch_add(1, Ordering::Relaxed);
                        children.push((child, tree));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                for (mut child, tree) in children {
                    let _ = tree.kill();
                    let _ = child.start_kill();
                    for _ in 0..20 {
                        if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
            })),
        };

        while spawned_count.load(Ordering::Relaxed) == 0 {
            tokio::task::yield_now().await;
        }

        let backend = clean_test_backend();
        let start = std::time::Instant::now();
        for _ in 0..10 {
            let out = backend
                .execute_command("echo pty-cloexec-ok", Some(5), None, false, true)
                .await
                .unwrap();
            assert_eq!(out.exit_code, 0, "{out:?}");
            assert!(out.stdout.contains("pty-cloexec-ok"), "{out:?}");
        }
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "PTY commands stalled on inherited descriptors: {:?}",
            start.elapsed()
        );

        guard.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = guard.handle.take() {
            handle.join().unwrap();
        }
    });
}

#[tokio::test]
async fn send_silent_pty_eof_and_close_propagate_errors() {
    let (master, slave, _) = openpty_cloexec().unwrap();
    assert!(send_silent_pty_eof_fd(master.as_fd(), -1, None).is_err());

    let dev_null_c = CString::new("/dev/null").unwrap();
    // SAFETY: NUL-terminated path with O_RDONLY | O_CLOEXEC.
    let ro_raw = unsafe { libc::open(dev_null_c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    assert!(ro_raw >= 0, "{}", io::Error::last_os_error());
    // SAFETY: `ro_raw` is newly opened.
    let ro_master = unsafe { OwnedFd::from_raw_fd(ro_raw) };
    assert!(send_silent_pty_eof_fd(ro_master.as_fd(), slave.as_raw_fd(), None).is_err());
    let attrs = get_termios(slave.as_raw_fd()).unwrap();
    assert_ne!(
        attrs.c_lflag & libc::ECHO,
        0,
        "ECHO was left disabled after write failure"
    );

    let bad_stdin = MacosPtyStdin {
        master,
        slave_path: CString::new("/nonexistent/hermes/pty-slave").unwrap(),
        last_byte: None,
        close_hook: None,
    };
    assert!(bad_stdin.close().await.is_err());
}

#[test]
fn close_process_stdin_propagates_emfile_error() {
    if std::env::var_os("REFORMED_TEST_CHILD").is_some() {
        block_on(async {
            let _ = tokio::task::spawn_blocking(|| {}).await;
            let backend = clean_test_backend();
            let started = backend
                .execute_command("echo ready; cat", Some(10), None, true, true)
                .await
                .unwrap();
            let session_id = started_session_id(&started);
            wait_for_process_log(&backend, &session_id, "ready", "cat ready").await;

            let max_fd = std::fs::read_dir("/dev/fd")
                .expect("/dev/fd")
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().to_str()?.parse::<libc::rlim_t>().ok())
                .max()
                .unwrap_or(16);
            let mut orig_limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: valid `rlimit` pointer.
            assert_eq!(
                unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut orig_limit) },
                0
            );
            let tight_limit = libc::rlimit {
                rlim_cur: (max_fd + 4).min(orig_limit.rlim_max),
                rlim_max: orig_limit.rlim_max,
            };
            // SAFETY: lowering `rlim_cur` below `rlim_max`.
            assert_eq!(
                unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &tight_limit) },
                0
            );

            let mut fillers = Vec::new();
            while let Ok(file) = std::fs::File::open("/dev/null") {
                fillers.push(file);
            }

            let err = backend.close_process_stdin(&session_id).await;
            drop(fillers);
            // SAFETY: restores original soft FD limit.
            let _ = unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &orig_limit) };

            assert!(
                matches!(err, Err(AgentError::Io(_))),
                "close_process_stdin did not return Io error under EMFILE: {err:?}"
            );

            let retried = backend.close_process_stdin(&session_id).await.unwrap();
            assert_eq!(retried["status"], "ok", "{retried}");
            assert_eq!(retried["closed"], true, "{retried}");
            assert_wait_exited(&backend, &session_id, 10).await;
        });
        return;
    }

    assert!(child_passed(child_test_command(
        "local::macos_pty::tests::close_process_stdin_propagates_emfile_error",
        &[],
    )));
}

#[tokio::test]
async fn close_process_stdin_cancellation_keeps_guard_until_close_finishes() {
    let backend = Arc::new(clean_test_backend());
    let started = backend
        .execute_command("echo ready; cat", Some(10), None, true, true)
        .await
        .unwrap();
    let session_id = started_session_id(&started);
    wait_for_process_log(&backend, &session_id, "ready", "cat ready").await;

    let write = backend
        .write_process_stdin(&session_id, "before-cancel\n")
        .await
        .unwrap();
    assert_eq!(write["status"], "ok", "{write}");

    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Semaphore::new(0));
    let release = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    {
        let session = backend.get_session(&session_id).unwrap();
        let mut guard = session.stdin.lock().await;
        let Some(crate::local::ProcessStdin::Pty(pty)) = guard.as_mut() else {
            panic!("expected PTY stdin on background PTY session");
        };
        let calls_hook = Arc::clone(&calls);
        let entered_hook = Arc::clone(&entered);
        let release_hook = Arc::clone(&release);
        pty.close_hook = Some(Arc::new(move || {
            calls_hook.fetch_add(1, Ordering::SeqCst);
            entered_hook.add_permits(1);
            let (lock, cv) = &*release_hook;
            let mut ready = lock.lock().unwrap();
            while !*ready {
                ready = cv.wait(ready).unwrap();
            }
        }));
    }

    let mut close_fut = Box::pin(backend.close_process_stdin(&session_id));
    tokio::select! {
        res = &mut close_fut => panic!("close_process_stdin finished before hook entered: {res:?}"),
        _ = entered.acquire() => {}
    }
    drop(close_fut);

    let mut second_close = tokio::spawn({
        let backend = Arc::clone(&backend);
        let session_id = session_id.clone();
        async move { backend.close_process_stdin(&session_id).await }
    });
    let mut concurrent_write = tokio::spawn({
        let backend = Arc::clone(&backend);
        let session_id = session_id.clone();
        async move { backend.write_process_stdin(&session_id, "raced\n").await }
    });
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(80), &mut second_close)
            .await
            .is_err(),
        "concurrent close bypassed active close transaction"
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(80), &mut concurrent_write)
            .await
            .is_err(),
        "concurrent write bypassed active close transaction"
    );

    {
        let (lock, cv) = &*release;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    let second = second_close.await.unwrap().unwrap();
    assert_eq!(second["status"], "ok", "{second}");
    assert_eq!(second["closed"], false, "{second}");
    let raced = concurrent_write.await.unwrap().unwrap();
    assert_eq!(raced["status"], "error", "{raced}");
    assert_eq!(calls.load(Ordering::SeqCst), 1, "stdin close ran twice");

    let waited = assert_wait_exited(&backend, &session_id, 10).await;
    let out = waited["output"].as_str().unwrap_or_default();
    assert!(out.contains("before-cancel"), "{waited}");
    assert!(!out.contains("raced"), "{waited}");
}

#[test]
fn macos_pty_reader_does_not_starve_tokio_blocking_pool() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let backend = clean_test_backend();
        let started1 = backend
            .execute_command("echo ready1; cat", Some(10), None, true, true)
            .await
            .unwrap();
        let id1 = started_session_id(&started1);
        let started2 = backend
            .execute_command("echo ready2; cat", Some(10), None, true, true)
            .await
            .unwrap();
        let id2 = started_session_id(&started2);

        wait_for_process_log(&backend, &id1, "ready1", "pty1 ready").await;
        wait_for_process_log(&backend, &id2, "ready2", "pty2 ready").await;

        for (id, text) in [(&id1, "pool-one\n"), (&id2, "pool-two\n")] {
            let write = backend.write_process_stdin(id, text).await.unwrap();
            assert_eq!(write["status"], "ok", "{write}");
            let close = backend.close_process_stdin(id).await.unwrap();
            assert_eq!(close["status"], "ok", "{close}");
            assert_eq!(close["closed"], true, "{close}");
        }

        let w1 = assert_wait_exited(&backend, &id1, 10).await;
        let w2 = assert_wait_exited(&backend, &id2, 10).await;
        assert!(
            w1["output"]
                .as_str()
                .unwrap_or_default()
                .contains("pool-one"),
            "{w1}"
        );
        assert!(
            w2["output"]
                .as_str()
                .unwrap_or_default()
                .contains("pool-two"),
            "{w2}"
        );
    });
}

fn spawn_stty_sync_child(slave: OwnedFd, script: &str) -> std::process::Child {
    use std::os::unix::process::CommandExt;

    let mut cmd = std::process::Command::new("sh");
    cmd.args(["-c", script])
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave.try_clone().unwrap()))
        .stderr(Stdio::from(slave));
    // SAFETY: `setsid`, `ioctl(TIOCSCTTY)` and `tcsetpgrp` are async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            let sid = libc::setsid();
            if sid == -1
                || libc::ioctl(libc::STDIN_FILENO, libc::TIOCSCTTY as libc::c_ulong, 0) == -1
                || libc::tcsetpgrp(libc::STDIN_FILENO, sid) == -1
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    cmd.spawn().unwrap()
}

fn wait_for_file(path: &std::path::Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !path.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn assert_pid_gone(pid: libc::pid_t, context: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        // SAFETY: signal 0 probes process existence without delivering a signal.
        if unsafe { libc::kill(pid, 0) } == -1
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{context} (pid {pid} still exists)"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

fn run_sync_stty_case(dir: &std::path::Path, suffix: &str, stty_args: &str) -> libc::termios {
    let (master, slave, _) = openpty_cloexec().unwrap();
    let mut initial = get_termios(slave.as_raw_fd()).unwrap();
    initial.c_lflag |= libc::ICANON | libc::ECHO | libc::ECHOE;
    set_termios(slave.as_raw_fd(), &initial).unwrap();
    let marker_a = dir.join(format!("stty_done_{suffix}"));
    let marker_b = dir.join(format!("release_{suffix}"));
    let script = format!(
        "cat >/dev/null; stty {stty_args}; : > '{}'; while [ ! -f '{}' ]; do sleep 0.01; done",
        marker_a.display(),
        marker_b.display()
    );
    let mut child = spawn_stty_sync_child(slave.try_clone().unwrap(), &script);
    send_silent_pty_eof_with_hook(master.as_fd(), slave.as_raw_fd(), None, || {
        wait_for_file(&marker_a);
    })
    .unwrap();
    let after = get_termios(slave.as_raw_fd()).unwrap();
    std::fs::write(&marker_b, b"go").unwrap();
    assert!(child.wait().unwrap().success());
    after
}

#[test]
fn send_silent_pty_eof_preserves_synchronized_child_termios_edits() {
    let dir = tempdir().unwrap();

    // Case 1: canonical non-echo attribute changes between VEOF and restore.
    let after1 = run_sync_stty_case(dir.path(), "1", "intr ^G -opost -isig");
    assert_eq!(after1.c_cc[libc::VINTR], 7, "VINTR ^G was overwritten");
    assert_eq!(after1.c_oflag & libc::OPOST, 0, "OPOST was overwritten");
    assert_eq!(after1.c_lflag & libc::ISIG, 0, "ISIG was overwritten");
    assert_ne!(after1.c_lflag & libc::ECHO, 0, "ECHO was not restored");

    // Case 2: child leaves canonical mode (`stty -icanon -echo`) between VEOF and restore.
    let after2 = run_sync_stty_case(dir.path(), "2", "-icanon -echo");
    assert_eq!(after2.c_lflag & libc::ICANON, 0, "ICANON was overwritten");
    assert_eq!(
        after2.c_lflag & libc::ECHO,
        0,
        "ECHO was forced on raw child"
    );

    // Case 3 (S9): canonical `stty -echoe` keeps ECHOE disabled whilst restoring ECHO.
    let after3 = run_sync_stty_case(dir.path(), "3", "-echoe");
    assert_ne!(after3.c_lflag & libc::ECHO, 0, "ECHO was not restored");
    assert_eq!(after3.c_lflag & libc::ECHOE, 0, "ECHOE was overwritten");
}

#[tokio::test]
async fn macos_pty_establishes_controlling_terminal_dev_tty_and_pgid() {
    let backend = clean_test_backend();

    let fg = backend
        .execute_command(
            "[ -t 0 ] && [ -t 1 ] && [ -t 2 ] && echo fg-isatty; echo fg-tty >/dev/tty; ps -o pid=,pgid=,tpgid= -p $$",
            Some(10),
            None,
            false,
            true,
        )
        .await
        .unwrap();
    assert_eq!(fg.exit_code, 0, "{fg:?}");
    assert!(fg.stdout.contains("fg-isatty"), "{fg:?}");
    assert!(fg.stdout.contains("fg-tty"), "{fg:?}");
    let fg_ids: Vec<i32> = fg
        .stdout
        .lines()
        .rev()
        .find_map(|line| {
            let nums: Vec<i32> = line
                .split_whitespace()
                .filter_map(|tok| tok.parse::<i32>().ok())
                .collect();
            (nums.len() == 3).then_some(nums)
        })
        .unwrap_or_else(|| panic!("missing ps output in {fg:?}"));
    assert_eq!(fg_ids[0], fg_ids[1], "{fg_ids:?}");
    assert_eq!(fg_ids[1], fg_ids[2], "{fg_ids:?}");

    let started = backend
        .execute_command(
            "exec </dev/null; [ -t 1 ] && echo bg-isatty; ps -o pid=,pgid=,tpgid= -p $$; echo bg-tty-ready >/dev/tty; IFS= read -r line </dev/tty; printf 'TTY_IN=%s\\n' \"$line\"",
            Some(10),
            None,
            true,
            true,
        )
        .await
        .unwrap();
    let session_id = started_session_id(&started);
    let pid: libc::pid_t = serde_json::from_str::<serde_json::Value>(&started.stdout).unwrap()
        ["pid"]
        .as_i64()
        .unwrap() as libc::pid_t;
    let log = wait_for_process_log(&backend, &session_id, "bg-tty-ready", "tty ready").await;
    let log_out = log["output"].as_str().unwrap_or_default();
    assert!(log_out.contains("bg-isatty"), "{log}");

    // SAFETY: `getsid` reads only process session metadata.
    let child_sid = unsafe { libc::getsid(pid) };
    // SAFETY: `getsid(0)` reads caller session id.
    let self_sid = unsafe { libc::getsid(0) };
    assert_eq!(child_sid, pid, "PTY child did not lead its own session");
    assert_ne!(child_sid, self_sid, "PTY child shared caller session");

    let bg_ids: Vec<i32> = log_out
        .lines()
        .find_map(|line| {
            let nums: Vec<i32> = line
                .split_whitespace()
                .filter_map(|tok| tok.parse::<i32>().ok())
                .collect();
            (nums.len() == 3 && nums[0] == pid).then_some(nums)
        })
        .unwrap_or_else(|| panic!("missing ps line for pid {pid} in {log}"));
    assert_eq!(bg_ids[0], bg_ids[1], "{bg_ids:?}");
    assert_eq!(bg_ids[1], bg_ids[2], "{bg_ids:?}");

    let write = backend
        .write_process_stdin(&session_id, "hello-dev-tty\n")
        .await
        .unwrap();
    assert_eq!(write["status"], "ok", "{write}");
    let waited = assert_wait_exited(&backend, &session_id, 10).await;
    assert!(
        waited["output"]
            .as_str()
            .unwrap_or_default()
            .contains("TTY_IN=hello-dev-tty"),
        "{waited}"
    );
}

#[tokio::test]
async fn macos_pty_kill_and_timeout_terminate_grandchild() {
    let dir = tempdir().unwrap();
    let backend = clean_test_backend();

    let pid_file = dir.path().join("bg.pid");
    let ready_file = dir.path().join("bg.ready");
    let survived_file = dir.path().join("bg.survived");
    let bg_cmd = format!(
        "sh -c 'trap \"\" TERM HUP; echo $$ > \"{}\"; : > \"{}\"; sleep 30; echo survived > \"{}\"' </dev/null >/dev/null 2>&1 & echo bg-started; sleep 30",
        pid_file.display(),
        ready_file.display(),
        survived_file.display()
    );
    let started = backend
        .execute_command(&bg_cmd, Some(10), None, true, true)
        .await
        .unwrap();
    let session_id = started_session_id(&started);
    wait_for_file(&ready_file);
    let bg_pid: libc::pid_t = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    let killed = backend.kill_process(&session_id).await.unwrap();
    assert_eq!(killed["status"], "killed", "{killed}");
    assert_pid_gone(bg_pid, "PTY grandchild survived kill_process");
    assert!(!survived_file.exists());

    let fg_pid_file = dir.path().join("fg.pid");
    let fg_ready_file = dir.path().join("fg.ready");
    let fg_survived_file = dir.path().join("fg.survived");
    let fg_cmd = format!(
        "sh -c 'trap \"\" TERM HUP; echo $$ > \"{}\"; : > \"{}\"; sleep 30; echo survived > \"{}\"' </dev/null >/dev/null 2>&1 & sleep 30",
        fg_pid_file.display(),
        fg_ready_file.display(),
        fg_survived_file.display()
    );
    let timed_out = backend
        .execute_command(&fg_cmd, Some(2), None, false, true)
        .await;
    assert!(
        matches!(timed_out, Err(AgentError::Timeout(_))),
        "{timed_out:?}"
    );
    assert!(fg_ready_file.exists());
    let fg_pid: libc::pid_t = std::fs::read_to_string(&fg_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_pid_gone(fg_pid, "PTY grandchild survived timeout");
    assert!(!fg_survived_file.exists());
}
