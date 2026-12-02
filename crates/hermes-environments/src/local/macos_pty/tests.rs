use super::*;
use crate::local::tests::{
    assert_wait_exited, block_on, child_passed, child_test_command, clean_test_backend,
    started_session_id, wait_for_process_log,
};
use crate::local::LocalBackend;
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

        let start_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while spawned_count.load(Ordering::Relaxed) == 0 {
            assert!(
                std::time::Instant::now() < start_deadline,
                "PTY spawn worker failed to start within 5s"
            );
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

    let bad_stdin = MacosPtyStdin::new(
        master,
        CString::new("/nonexistent/hermes/pty-slave").unwrap(),
    );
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

struct HookReleaseGuard(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>);

impl HookReleaseGuard {
    fn release(&self) {
        let (lock, cv) = &*self.0;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }
}

impl Drop for HookReleaseGuard {
    fn drop(&mut self) {
        self.release();
    }
}

struct BlockingHook {
    calls: Arc<AtomicUsize>,
    entered: Arc<tokio::sync::Semaphore>,
    gate: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

impl BlockingHook {
    fn new() -> (Self, HookReleaseGuard) {
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let guard = HookReleaseGuard(Arc::clone(&gate));
        let hook = Self {
            calls: Arc::new(AtomicUsize::new(0)),
            entered: Arc::new(tokio::sync::Semaphore::new(0)),
            gate,
        };
        (hook, guard)
    }

    fn hook_fn(&self) -> Arc<dyn Fn() + Send + Sync> {
        let calls = Arc::clone(&self.calls);
        let entered = Arc::clone(&self.entered);
        let gate = Arc::clone(&self.gate);
        Arc::new(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            entered.add_permits(1);
            let (lock, cv) = &*gate;
            let mut ready = lock.lock().unwrap_or_else(|e| e.into_inner());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !*ready {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let (next, waited) = cv
                    .wait_timeout(ready, remaining)
                    .unwrap_or_else(|e| e.into_inner());
                ready = next;
                if waited.timed_out() && !*ready {
                    break;
                }
            }
        })
    }
}

async fn wait_until_last_byte(slot: &AtomicU16, expected: u8) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while load_last_byte(slot) != Some(expected) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for PTY stdin last_byte {expected:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

async fn start_ready_pty_session(backend: &LocalBackend, cmd: &str) -> String {
    let started = backend
        .execute_command(cmd, Some(10), None, true, true)
        .await
        .unwrap();
    let session_id = started_session_id(&started);
    wait_for_process_log(backend, &session_id, "ready", "pty ready").await;
    session_id
}

async fn install_pty_hook(
    backend: &LocalBackend,
    session_id: &str,
    write: bool,
    hook: Arc<dyn Fn() + Send + Sync>,
) {
    let session = backend.get_session(session_id).unwrap();
    let mut guard = session.stdin.lock().await;
    let Some(crate::local::ProcessStdin::Pty(pty)) = guard.as_mut() else {
        panic!("expected PTY stdin on background PTY session");
    };
    if write {
        pty.write_hook = Some(hook);
    } else {
        pty.close_hook = Some(hook);
    }
}

async fn cancel_on_hook<F: std::future::Future>(fut: F, hook: &BlockingHook) {
    let mut pinned = Box::pin(fut);
    tokio::select! {
        _ = &mut pinned => panic!("operation finished before hook entered"),
        permit = tokio::time::timeout(std::time::Duration::from_secs(5), hook.entered.acquire()) => {
            permit.expect("hook did not enter in time").unwrap().forget();
        }
    }
    drop(pinned);
}

fn spawn_close_op(
    backend: &Arc<LocalBackend>,
    session_id: &str,
) -> tokio::task::JoinHandle<Result<serde_json::Value, AgentError>> {
    let (backend, id) = (Arc::clone(backend), session_id.to_string());
    tokio::spawn(async move { backend.close_process_stdin(&id).await })
}

async fn await_op_5s(
    handle: tokio::task::JoinHandle<Result<serde_json::Value, AgentError>>,
) -> serde_json::Value {
    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .expect("serialized stdin op timed out")
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn close_process_stdin_cancellation_keeps_guard_until_close_finishes() {
    let backend = Arc::new(clean_test_backend());
    let session_id = start_ready_pty_session(&backend, "echo ready; cat").await;
    let write = backend
        .write_process_stdin(&session_id, "before-cancel\n")
        .await
        .unwrap();
    assert_eq!(write["status"], "ok", "{write}");

    let (hook, release_guard) = BlockingHook::new();
    install_pty_hook(&backend, &session_id, false, hook.hook_fn()).await;
    cancel_on_hook(backend.close_process_stdin(&session_id), &hook).await;

    let ms80 = std::time::Duration::from_millis(80);
    let mut second_close = spawn_close_op(&backend, &session_id);
    assert!(tokio::time::timeout(ms80, &mut second_close).await.is_err());
    let mut concurrent_write = tokio::spawn({
        let (backend, id) = (Arc::clone(&backend), session_id.clone());
        async move { backend.write_process_stdin(&id, "raced\n").await }
    });
    assert!(tokio::time::timeout(ms80, &mut concurrent_write)
        .await
        .is_err());

    release_guard.release();
    let second = await_op_5s(second_close).await;
    let raced = await_op_5s(concurrent_write).await;
    assert_eq!(second["closed"], true, "{second}");
    assert_eq!(raced["status"], "error", "{raced}");
    assert_eq!(
        hook.calls.load(Ordering::SeqCst),
        2,
        "expected cancelled + retried close"
    );

    let waited = assert_wait_exited(&backend, &session_id, 10).await;
    let out = waited["output"].as_str().unwrap_or_default();
    assert!(
        out.contains("before-cancel") && !out.contains("raced"),
        "{waited}"
    );
}

#[tokio::test]
async fn write_process_stdin_cancellation_keeps_guard_until_write_finishes() {
    let backend = Arc::new(clean_test_backend());
    let session_id = start_ready_pty_session(&backend, "echo ready; tr a-z A-Z").await;

    let (hook, release_guard) = BlockingHook::new();
    install_pty_hook(&backend, &session_id, true, hook.hook_fn()).await;
    cancel_on_hook(
        backend.write_process_stdin(&session_id, "after-cancel"),
        &hook,
    )
    .await;

    let mut serialized_close = spawn_close_op(&backend, &session_id);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(80), &mut serialized_close)
            .await
            .is_err(),
        "concurrent close bypassed active write transaction"
    );

    release_guard.release();
    let closed = await_op_5s(serialized_close).await;
    assert_eq!(closed["status"], "ok", "{closed}");
    assert_eq!(closed["closed"], true, "{closed}");
    assert_eq!(
        hook.calls.load(Ordering::SeqCst),
        1,
        "stdin write ran twice"
    );

    let waited = assert_wait_exited(&backend, &session_id, 10).await;
    assert!(
        !waited["output"]
            .as_str()
            .unwrap_or_default()
            .contains("AFTER-CANCEL"),
        "{waited}"
    );
}

#[tokio::test]
async fn macos_pty_stdin_write_all_tracks_last_byte_on_partial_error() {
    // Non-blocking pipe saturates deterministically past macOS's 64 KiB pipe
    // capacity to exercise `write_pty_cancellable`'s partial-write + EPIPE path.
    let (rx, tx) = pipe_cloexec().unwrap();
    set_nonblocking(tx.as_raw_fd()).unwrap();
    let mut stdin = MacosPtyStdin::new(Arc::new(tx), CString::new("/dev/null").unwrap());
    let last_byte = Arc::clone(&stdin.last_byte);
    let dropper = tokio::spawn(async move {
        wait_until_last_byte(&last_byte, b'b').await;
        drop(rx);
    });
    let payload = vec![b'b'; 512 * 1024];
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), stdin.write_all(&payload))
        .await
        .expect("non-blocking write timed out after read-end close");
    dropper.await.unwrap();
    assert!(
        result.is_err(),
        "expected EPIPE error after closing read-end"
    );
    assert_eq!(load_last_byte(&stdin.last_byte), Some(b'b'));
}

#[test]
fn macos_pty_stdin_write_all_cancellation_updates_last_byte_and_frees_pool() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        // Saturate a 64 KiB non-blocking pipe so `write_all` blocks in `poll(POLLOUT)`
        // until dropped, verifying `CancelOnDrop` releases the blocking worker.
        let (_rx, tx) = pipe_cloexec().unwrap();
        set_nonblocking(tx.as_raw_fd()).unwrap();
        let mut stdin = MacosPtyStdin::new(Arc::new(tx), CString::new("/dev/null").unwrap());
        let last_byte = Arc::clone(&stdin.last_byte);
        let payload = vec![b'c'; 512 * 1024];
        let mut write_fut = Box::pin(stdin.write_all(&payload));
        tokio::select! {
            res = &mut write_fut => panic!("512 KiB non-blocking write finished without reader: {res:?}"),
            _ = wait_until_last_byte(&last_byte, b'c') => {}
        }
        drop(write_fut);
        assert_eq!(load_last_byte(&stdin.last_byte), Some(b'c'));
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            tokio::task::spawn_blocking(|| {}),
        )
        .await
        .expect("cancelled write leaked tokio blocking worker")
        .unwrap();
    });
}

#[test]
fn cancelled_saturated_background_pty_write_releases_mutex_and_blocking_worker() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let backend = clean_test_backend();
        let session_id = start_ready_pty_session(&backend, "echo ready; exec sleep 30").await;
        let last_byte = {
            let session = backend.get_session(&session_id).unwrap();
            let guard = session.stdin.lock().await;
            let Some(crate::local::ProcessStdin::Pty(pty)) = guard.as_ref() else {
                panic!("expected PTY stdin on background PTY session");
            };
            Arc::clone(&pty.last_byte)
        };
        let payload = "\n".repeat(128 * 1024);
        let mut write_fut = Box::pin(backend.write_process_stdin(&session_id, &payload));
        tokio::select! {
            res = &mut write_fut => panic!("128 KiB PTY write finished without reader: {res:?}"),
            _ = wait_until_last_byte(&last_byte, b'\n') => {}
        }
        drop(write_fut);
        let s2 = std::time::Duration::from_secs(2);
        tokio::time::timeout(s2, tokio::task::spawn_blocking(|| {}))
            .await
            .expect("cancelled saturated PTY write leaked tokio blocking worker")
            .unwrap();
        let probe_write = tokio::time::timeout(s2, backend.write_process_stdin(&session_id, ""))
            .await
            .expect("cancelled saturated PTY write kept session.stdin locked")
            .unwrap();
        assert_eq!(probe_write["status"], "ok", "{probe_write}");
        let killed = backend.kill_process(&session_id).await.unwrap();
        assert_eq!(killed["status"], "killed", "{killed}");
    });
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
