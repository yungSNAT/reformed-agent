//! Concurrency, revocation-fencing and startup-failure regression tests for `PtyManager` (PR M4).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use super::pty_buffer::{PtyError, PtyOwner};
use super::pty_manager::{PtyBackendHandle, PtyManager};

fn owner(session_id: &str) -> PtyOwner {
    PtyOwner {
        profile_id: "default".into(),
        workspace_id: "/tmp/ws".into(),
        session_id: session_id.into(),
    }
}

struct MockBackend {
    fail_resize: AtomicBool,
    never_writable: bool,
    started_tx: Option<Mutex<Option<mpsc::Sender<()>>>>,
    terminated: AtomicBool,
}

impl PtyBackendHandle for MockBackend {
    fn wait_writable(&self, _timeout_ms: u32) -> Result<bool, PtyError> {
        if let Some(tx_slot) = &self.started_tx {
            if let Some(tx) = tx_slot.lock().unwrap().take() {
                let _ = tx.send(());
            }
        }
        if self.never_writable {
            std::thread::sleep(Duration::from_millis(15));
            return Ok(false);
        }
        Ok(true)
    }

    fn try_write_nonblock(&self, data: &[u8]) -> Result<usize, PtyError> {
        Ok(data.len())
    }

    fn resize(&self, _cols: u16, _rows: u16) -> Result<(), PtyError> {
        if self.fail_resize.load(Ordering::Acquire) {
            return Err(PtyError::Io("injected resize failure".into()));
        }
        Ok(())
    }

    fn terminate(&self) {
        self.terminated.store(true, Ordering::Release);
    }
}

#[cfg(unix)]
#[test]
fn unix_nonexistent_shell_fails_closed_with_zero_registered_entries() {
    let mgr = PtyManager::default();
    let tmp = tempfile::tempdir().unwrap();
    let res = mgr.open_or_attach_with_shell(
        owner("s-bad-shell"),
        tmp.path(),
        80,
        24,
        1,
        Some("/nonexistent/hermes_pty_shell_missing"),
    );
    assert!(matches!(res, Err(PtyError::Io(_))));
    assert_eq!(mgr.entry_count(), 0);
}

#[test]
fn detach_revokes_access_and_failed_reattach_preserves_prior_owner() {
    let mgr = PtyManager::default();
    let o = owner("s-mock");
    let backend = Arc::new(MockBackend {
        fail_resize: AtomicBool::new(true),
        never_writable: false,
        started_tx: None,
        terminated: AtomicBool::new(false),
    });
    mgr.insert_for_test("pty_mock".into(), o.clone(), 10, 80, 24, backend.clone());

    // S5: failed resize during reattach must not bump generation or steal ownership
    let tmp = tempfile::tempdir().unwrap();
    assert!(matches!(
        mgr.open_or_attach(o.clone(), tmp.path(), 100, 30, 11),
        Err(PtyError::Io(_))
    ));
    mgr.write("pty_mock", &o, 10, 1, b"still-valid").unwrap();

    // S1: detach revokes write (including empty write), read, resize and close until reattach
    mgr.detach("pty_mock", &o, 10, 1).unwrap();
    assert!(matches!(
        mgr.write("pty_mock", &o, 10, 1, b""),
        Err(PtyError::StaleAttachment { .. })
    ));
    assert!(matches!(
        mgr.write("pty_mock", &o, 10, 1, b"nope"),
        Err(PtyError::StaleAttachment { .. })
    ));
    assert!(matches!(
        mgr.read_since("pty_mock", &o, 10, 1, 0),
        Err(PtyError::StaleAttachment { .. })
    ));
    assert!(matches!(
        mgr.resize("pty_mock", &o, 10, 1, 80, 24),
        Err(PtyError::StaleAttachment { .. })
    ));
    assert!(matches!(
        mgr.close("pty_mock", &o, 10, 1),
        Err(PtyError::StaleAttachment { .. })
    ));

    // Reattach succeeds once resize succeeds, then detach_conn revokes access
    backend.fail_resize.store(false, Ordering::Release);
    let h = mgr
        .open_or_attach(o.clone(), tmp.path(), 100, 30, 12)
        .unwrap();
    assert_eq!(h.attachment_generation, 2);
    mgr.detach_conn(12);
    assert!(matches!(
        mgr.write("pty_mock", &o, 12, 2, b"disconnected"),
        Err(PtyError::StaleAttachment { .. })
    ));
    // S2: disconnected connection cannot reattach either
    assert!(matches!(
        mgr.open_or_attach(o.clone(), tmp.path(), 100, 30, 12),
        Err(PtyError::StaleAttachment { .. })
    ));
}

#[test]
fn blocking_write_does_not_block_unrelated_close_and_aborts_on_detach_alone() {
    let mgr = Arc::new(PtyManager::default());
    let (started_tx, started_rx) = mpsc::channel();
    let owner_a = owner("s-a");
    let owner_b = owner("s-b");
    let backend_a = Arc::new(MockBackend {
        fail_resize: AtomicBool::new(false),
        never_writable: true,
        started_tx: Some(Mutex::new(Some(started_tx))),
        terminated: AtomicBool::new(false),
    });
    let backend_b = Arc::new(MockBackend {
        fail_resize: AtomicBool::new(false),
        never_writable: false,
        started_tx: None,
        terminated: AtomicBool::new(false),
    });
    mgr.insert_for_test("pty_a".into(), owner_a.clone(), 1, 80, 24, backend_a);
    mgr.insert_for_test(
        "pty_b".into(),
        owner_b.clone(),
        2,
        80,
        24,
        backend_b.clone(),
    );

    let (done_tx, done_rx) = mpsc::channel();
    let mgr_w = Arc::clone(&mgr);
    let owner_a_w = owner_a.clone();
    let handle = std::thread::spawn(move || {
        let res = mgr_w.write("pty_a", &owner_a_w, 1, 1, b"blocked");
        let _ = done_tx.send(res);
    });
    started_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("writer thread entered wait_writable");
    // S2: closing unrelated pty_b must succeed immediately whilst pty_a write is blocked
    mgr.close("pty_b", &owner_b, 2, 1).unwrap();
    assert_eq!(mgr.entry_count(), 1);
    assert!(backend_b.terminated.load(Ordering::Acquire));
    // S1: detaching pty_a ALONE must promptly abort the writer within 5s
    mgr.detach("pty_a", &owner_a, 1, 1).unwrap();
    let write_res = done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("writer thread did not abort promptly on detach");
    handle.join().expect("writer thread did not panic");
    assert!(matches!(write_res, Err(PtyError::StaleAttachment { .. })));
}
