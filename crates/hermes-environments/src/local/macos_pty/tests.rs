use super::*;
use crate::local::tests::{
    assert_wait_exited, block_on, child_passed, child_test_command, clean_test_backend,
    started_session_id, wait_for_process_log,
};
use hermes_core::{AgentError, TerminalBackend};
use std::os::fd::FromRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
