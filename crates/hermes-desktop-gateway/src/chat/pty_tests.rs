use std::sync::Arc;

use hermes_config::GatewayConfig;
use serde_json::{json, Map, Value};
use tokio::sync::mpsc;

use super::pty_buffer::{
    PtyError, PtyOwner, PtyRingBuffer, GATEWAY_PTY_MAX_TOTAL_BYTES, PTY_MAX_WRITE_BYTES,
    PTY_RING_MAX_BYTES,
};
use super::pty_manager::PtyManager;
use super::{Chat, Conn, Origin, Request};
use crate::rpc_scope::{policy_for_method, RpcScope, SessionBinding};

fn test_owner(session_id: &str) -> PtyOwner {
    PtyOwner {
        profile_id: "profile-a".into(),
        workspace_id: "ws-a".into(),
        session_id: session_id.into(),
    }
}

fn test_chat(dir: &std::path::Path) -> Arc<Chat> {
    let cfg = GatewayConfig {
        home_dir: Some(dir.to_string_lossy().into_owned()),
        ..Default::default()
    };
    Arc::new(Chat::new(cfg))
}

fn make_conn(origin: Origin, host_input: bool) -> Conn {
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut conn = Conn::new(1, tx, true);
    conn.origin = origin;
    conn.host_input = host_input;
    conn
}

#[test]
fn ring_buffer_tracks_sequence_eviction_and_truncation() {
    let mut ring = PtyRingBuffer::new(8);
    assert_eq!(ring.capacity_budget(), 8);
    assert_eq!(ring.next_seq(), 0);

    ring.push(b"");
    assert_eq!(ring.next_seq(), 0);

    ring.push(b"abcd");
    let c1 = ring.read_since(0);
    assert_eq!(c1.bytes, b"abcd");
    assert_eq!(c1.next_seq, 4);
    assert!(!c1.truncated);

    let empty = ring.read_since(4);
    assert!(empty.bytes.is_empty());
    assert_eq!(empty.next_seq, 4);
    assert!(!empty.truncated);

    // Partial overflow evicts oldest 2 bytes ("ab")
    ring.push(b"efghij");
    assert_eq!(ring.next_seq(), 10);
    let c2 = ring.read_since(0);
    assert_eq!(c2.bytes, b"cdefghij");
    assert_eq!(c2.next_seq, 10);
    assert!(c2.truncated);

    let c3 = ring.read_since(4);
    assert_eq!(c3.bytes, b"efghij");
    assert_eq!(c3.next_seq, 10);
    assert!(!c3.truncated);

    // Oversized single push replaces entire buffer
    ring.push(b"0123456789ABCDEF");
    assert_eq!(ring.next_seq(), 26);
    let c4 = ring.read_since(10);
    assert_eq!(c4.bytes, b"89ABCDEF");
    assert_eq!(c4.next_seq, 26);
    assert!(c4.truncated);

    // Minimum capacity floor of 1
    let mut tiny = PtyRingBuffer::new(0);
    assert_eq!(tiny.capacity_budget(), 1);
    tiny.push(b"xy");
    assert_eq!(tiny.read_since(0).bytes, b"y");
}

#[test]
fn pty_error_display_and_constants() {
    assert_eq!(PTY_RING_MAX_BYTES, 256 * 1024);
    assert_eq!(GATEWAY_PTY_MAX_TOTAL_BYTES, 8 * 1024 * 1024);
    assert_eq!(PTY_MAX_WRITE_BYTES, 64 * 1024);

    assert!(PtyError::Unsupported("win".into())
        .to_string()
        .contains("win"));
    assert!(PtyError::NotFound("p1".into()).to_string().contains("p1"));
    assert!(PtyError::OwnerMismatch.to_string().contains("owner"));
    assert!(PtyError::StaleAttachment {
        expected: 2,
        actual: 1
    }
    .to_string()
    .contains("expected generation 2"));
    assert!(PtyError::BudgetExceeded("full".into())
        .to_string()
        .contains("full"));
    assert!(PtyError::InvalidParams("bad".into())
        .to_string()
        .contains("bad"));
    assert!(PtyError::Io("eof".into()).to_string().contains("eof"));
}

#[test]
fn rpc_scope_registers_all_terminal_methods() {
    for method in [
        "terminal.open",
        "terminal.write",
        "terminal.resize",
        "terminal.read_since",
        "terminal.detach",
        "terminal.close",
    ] {
        let policy = policy_for_method(method).expect("terminal method must have policy");
        assert_eq!(policy.scope, RpcScope::HostExec);
        assert_eq!(
            policy.session_binding,
            SessionBinding::RequiredParam("session_id")
        );
    }
}

#[test]
fn manager_validates_dimensions_and_missing_ids() {
    let mgr = PtyManager::default();
    let owner = test_owner("s1");
    let tmp = tempfile::tempdir().unwrap();

    assert!(matches!(
        mgr.open_or_attach(owner.clone(), tmp.path(), 0, 24, 1),
        Err(PtyError::InvalidParams(_))
    ));
    assert!(matches!(
        mgr.open_or_attach(owner.clone(), tmp.path(), 80, 0, 1),
        Err(PtyError::InvalidParams(_))
    ));
    assert!(matches!(
        mgr.open_or_attach(owner.clone(), tmp.path(), 501, 24, 1),
        Err(PtyError::InvalidParams(_))
    ));
    assert!(matches!(
        mgr.write("missing", &owner, 1, 1, b"hi"),
        Err(PtyError::NotFound(_))
    ));
    assert!(matches!(
        mgr.write(
            "missing",
            &owner,
            1,
            1,
            &vec![b'a'; PTY_MAX_WRITE_BYTES + 1]
        ),
        Err(PtyError::BudgetExceeded(_))
    ));
    assert!(matches!(
        mgr.resize("missing", &owner, 1, 1, 80, 24),
        Err(PtyError::NotFound(_))
    ));
    assert!(matches!(
        mgr.resize("missing", &owner, 1, 1, 0, 24),
        Err(PtyError::InvalidParams(_))
    ));
    assert!(matches!(
        mgr.read_since("missing", &owner, 1, 1, 0),
        Err(PtyError::NotFound(_))
    ));
    assert!(matches!(
        mgr.detach("missing", &owner, 1, 1),
        Err(PtyError::NotFound(_))
    ));
    assert!(matches!(
        mgr.close("missing", &owner, 1, 1),
        Err(PtyError::NotFound(_))
    ));
}

#[cfg(not(unix))]
#[test]
fn manager_returns_explicit_unsupported_on_windows() {
    let mgr = PtyManager::default();
    let tmp = tempfile::tempdir().unwrap();
    let err = mgr
        .open_or_attach(test_owner("s-win"), tmp.path(), 80, 24, 1)
        .unwrap_err();
    assert!(matches!(err, PtyError::Unsupported(_)));
}

#[cfg(unix)]
#[test]
fn manager_unix_lifecycle_reattach_isolation_and_close() {
    let mgr = PtyManager::default();
    let tmp = tempfile::tempdir().unwrap();
    let owner = test_owner("s-unix");
    let other_owner = test_owner("s-other");

    let first = mgr
        .open_or_attach(owner.clone(), tmp.path(), 80, 24, 10)
        .expect("unix pty open");
    assert!(!first.reused);
    assert_eq!(first.attachment_generation, 1);

    // Idempotent reattach increments generation and invalidates old generation
    let second = mgr
        .open_or_attach(owner.clone(), tmp.path(), 100, 30, 11)
        .expect("unix pty reattach");
    assert!(second.reused);
    assert_eq!(second.pty_id, first.pty_id);
    assert_eq!(second.attachment_generation, 2);

    // Stale generation is rejected
    assert!(matches!(
        mgr.write(&first.pty_id, &owner, 10, 1, b"echo stale\n"),
        Err(PtyError::StaleAttachment {
            expected: 2,
            actual: 1
        })
    ));

    // Owner mismatch is rejected
    assert!(matches!(
        mgr.write(&first.pty_id, &other_owner, 11, 2, b"echo bad\n"),
        Err(PtyError::OwnerMismatch)
    ));

    // Write, resize, read_since (poll for actual HELLO_PTY output), detach, reattach, close
    mgr.resize(&second.pty_id, &owner, 11, 2, 90, 25).unwrap();
    mgr.write(&second.pty_id, &owner, 11, 2, b"echo HELLO_PTY\n")
        .unwrap();
    let mut collected = String::new();
    let mut seq = 0u64;
    for _ in 0..40 {
        let chunk = mgr.read_since(&second.pty_id, &owner, 11, 2, seq).unwrap();
        seq = chunk.next_seq;
        collected.push_str(&String::from_utf8_lossy(&chunk.bytes));
        if collected.contains("HELLO_PTY") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(
        collected.contains("HELLO_PTY"),
        "expected HELLO_PTY in PTY output, got: {collected:?}"
    );

    // Detach revokes access for the detached controller until reattach
    mgr.detach(&second.pty_id, &owner, 11, 2).unwrap();
    assert!(matches!(
        mgr.write(&second.pty_id, &owner, 11, 2, b"echo after_detach\n"),
        Err(PtyError::StaleAttachment { .. })
    ));
    assert!(matches!(
        mgr.read_since(&second.pty_id, &owner, 11, 2, seq),
        Err(PtyError::StaleAttachment { .. })
    ));
    assert!(matches!(
        mgr.close(&second.pty_id, &owner, 11, 2),
        Err(PtyError::StaleAttachment { .. })
    ));

    // Reattach restores access with a new generation, then close succeeds
    let third = mgr
        .open_or_attach(owner.clone(), tmp.path(), 90, 25, 12)
        .expect("unix pty reattach after detach");
    assert_eq!(third.attachment_generation, 3);
    mgr.close(&third.pty_id, &owner, 12, 3).unwrap();
    assert!(matches!(
        mgr.read_since(&third.pty_id, &owner, 12, 3, 0),
        Err(PtyError::NotFound(_))
    ));
}

#[tokio::test]
async fn pty_rpc_rejects_webapp_and_invalid_params() {
    let tmp = tempfile::tempdir().unwrap();
    let chat = test_chat(tmp.path());

    // Webapp / remote connections are always denied
    let webapp = make_conn(Origin::Webapp, false);
    let mut params = Map::new();
    params.insert("session_id".into(), Value::String("s1".into()));
    let open_handler = super::pty_rpc::METHODS
        .iter()
        .find(|(name, _)| *name == "terminal.open")
        .unwrap()
        .1;
    let err = open_handler(Request {
        chat: Arc::clone(&chat),
        conn: webapp,
        params: params.clone(),
    })
    .await
    .unwrap_err();
    assert_eq!(err.0, super::host::NOT_AVAILABLE);

    // Local native connection with missing session_id fails closed with INVALID_PARAMS
    let local = make_conn(Origin::Local, true);
    let err = open_handler(Request {
        chat: Arc::clone(&chat),
        conn: local.clone(),
        params: Map::new(),
    })
    .await
    .unwrap_err();
    assert_eq!(err.0, super::INVALID_PARAMS);

    // Local native connection with bad cols type fails closed
    let mut bad_cols = Map::new();
    bad_cols.insert("session_id".into(), json!("s1"));
    bad_cols.insert("cols".into(), json!("wide"));
    let err = open_handler(Request {
        chat: Arc::clone(&chat),
        conn: local.clone(),
        params: bad_cols,
    })
    .await
    .unwrap_err();
    assert_eq!(err.0, super::INVALID_PARAMS);

    // Local native terminal.write / resize / read_since / detach / close on missing PTY
    for (method, extra) in [
        (
            "terminal.write",
            json!({"session_id": "s1", "pty_id": "p1", "attachment_generation": 1, "data": "ls\n"}),
        ),
        (
            "terminal.resize",
            json!({"session_id": "s1", "pty_id": "p1", "attachment_generation": 1, "cols": 80, "rows": 24}),
        ),
        (
            "terminal.read_since",
            json!({"session_id": "s1", "pty_id": "p1", "attachment_generation": 1, "since_seq": 0}),
        ),
        (
            "terminal.detach",
            json!({"session_id": "s1", "pty_id": "p1", "attachment_generation": 1}),
        ),
        (
            "terminal.close",
            json!({"session_id": "s1", "pty_id": "p1", "attachment_generation": 1}),
        ),
    ] {
        let handler = super::pty_rpc::METHODS
            .iter()
            .find(|(name, _)| *name == method)
            .unwrap()
            .1;
        let map = extra.as_object().unwrap().clone();
        let err = handler(Request {
            chat: Arc::clone(&chat),
            conn: local.clone(),
            params: map,
        })
        .await
        .unwrap_err();
        assert_eq!(err.0, 4004, "{method} should return NOT_FOUND");
    }
}

struct MockBackend {
    fail_resize: std::sync::atomic::AtomicBool,
    block_write: Option<Arc<std::sync::Barrier>>,
    terminated: std::sync::atomic::AtomicBool,
}

impl super::pty_manager::PtyBackendHandle for MockBackend {
    fn write_all(&self, _data: &[u8]) -> Result<(), PtyError> {
        if let Some(barrier) = &self.block_write {
            barrier.wait();
            barrier.wait();
        }
        Ok(())
    }

    fn resize(&self, _cols: u16, _rows: u16) -> Result<(), PtyError> {
        if self.fail_resize.load(std::sync::atomic::Ordering::Acquire) {
            return Err(PtyError::Io("injected resize failure".into()));
        }
        Ok(())
    }

    fn terminate(&self) {
        self.terminated
            .store(true, std::sync::atomic::Ordering::Release);
    }
}

#[test]
fn detach_revokes_access_and_failed_reattach_preserves_prior_owner() {
    use std::sync::atomic::AtomicBool;
    let mgr = PtyManager::default();
    let owner = test_owner("s-mock");
    let backend = Arc::new(MockBackend {
        fail_resize: AtomicBool::new(true),
        block_write: None,
        terminated: AtomicBool::new(false),
    });
    mgr.insert_for_test(
        "pty_mock".into(),
        owner.clone(),
        10,
        80,
        24,
        backend.clone(),
    );

    // S5: failed resize during reattach must not bump generation or steal ownership
    let tmp = tempfile::tempdir().unwrap();
    assert!(matches!(
        mgr.open_or_attach(owner.clone(), tmp.path(), 100, 30, 11),
        Err(PtyError::Io(_))
    ));
    mgr.write("pty_mock", &owner, 10, 1, b"still-valid")
        .unwrap();

    // S1: detach revokes write/read/resize/close until reattach
    mgr.detach("pty_mock", &owner, 10, 1).unwrap();
    assert!(matches!(
        mgr.write("pty_mock", &owner, 10, 1, b"nope"),
        Err(PtyError::StaleAttachment { .. })
    ));
    assert!(matches!(
        mgr.read_since("pty_mock", &owner, 10, 1, 0),
        Err(PtyError::StaleAttachment { .. })
    ));
    assert!(matches!(
        mgr.resize("pty_mock", &owner, 10, 1, 80, 24),
        Err(PtyError::StaleAttachment { .. })
    ));
    assert!(matches!(
        mgr.close("pty_mock", &owner, 10, 1),
        Err(PtyError::StaleAttachment { .. })
    ));

    // Reattach succeeds once resize succeeds, then detach_conn revokes access
    backend
        .fail_resize
        .store(false, std::sync::atomic::Ordering::Release);
    let h = mgr
        .open_or_attach(owner.clone(), tmp.path(), 100, 30, 12)
        .unwrap();
    assert_eq!(h.attachment_generation, 2);
    mgr.detach_conn(12);
    assert!(matches!(
        mgr.write("pty_mock", &owner, 12, 2, b"disconnected"),
        Err(PtyError::StaleAttachment { .. })
    ));
}

#[test]
fn blocking_write_does_not_block_closing_unrelated_pty() {
    use std::sync::atomic::AtomicBool;
    let mgr = Arc::new(PtyManager::default());
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let owner_a = test_owner("s-a");
    let owner_b = test_owner("s-b");
    let backend_a = Arc::new(MockBackend {
        fail_resize: AtomicBool::new(false),
        block_write: Some(Arc::clone(&barrier)),
        terminated: AtomicBool::new(false),
    });
    let backend_b = Arc::new(MockBackend {
        fail_resize: AtomicBool::new(false),
        block_write: None,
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

    let mgr_w = Arc::clone(&mgr);
    let handle = std::thread::spawn(move || {
        mgr_w.write("pty_a", &owner_a, 1, 1, b"blocked").unwrap();
    });
    // Wait until writer thread is inside backend_a.write_all()
    barrier.wait();
    // S2: closing unrelated pty_b must succeed immediately whilst pty_a write is blocked
    mgr.close("pty_b", &owner_b, 2, 1).unwrap();
    assert!(backend_b
        .terminated
        .load(std::sync::atomic::Ordering::Acquire));
    // Release blocked writer
    barrier.wait();
    handle.join().unwrap();
}
