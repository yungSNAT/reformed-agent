use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{PathRejection, WorkspaceBoundaryError};
use crate::permissions::{PermissionStore, TurnGrantKind, TurnGrantScope};
use crate::session::{QueuedOrFinished, SessionManager, SessionPhase, TurnStart};

struct TempSessionDir {
    path: PathBuf,
}

impl TempSessionDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("hermes-acp-mgr-{label}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp workspace");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempSessionDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn start_bound_session_with_store(
    ws: &TempSessionDir,
    store: &Arc<PermissionStore>,
    attach_after: bool,
) -> (SessionManager, String, u64) {
    let mgr = if attach_after {
        let mgr = SessionManager::new();
        mgr.attach_permission_store(Arc::clone(store));
        mgr
    } else {
        SessionManager::new().with_permission_store(Arc::clone(store))
    };
    let sid = mgr
        .create_bound_session(&ws.path().to_string_lossy())
        .expect("bound")
        .session_id;
    let TurnStart::Started(turn) = mgr.begin_turn(&sid, None) else {
        panic!("expected turn to start");
    };
    (mgr, sid, turn)
}

#[test]
fn session_manager_binds_rebinds_and_rejects_unbound_sessions() {
    let ws_a = TempSessionDir::new("a");
    let ws_b = TempSessionDir::new("b");
    let mgr = SessionManager::new();

    let bound = mgr
        .create_bound_session(&ws_a.path().to_string_lossy())
        .expect("create bound session");
    assert!(bound.canonical_workspace_root().is_some());
    assert!(bound.resolve_workspace_path("notes.txt").is_ok());
    assert!(mgr
        .resolve_session_path(&bound.session_id, "notes.txt")
        .is_ok());
    assert!(matches!(
        mgr.resolve_session_path(&bound.session_id, "../escape.txt"),
        Err(WorkspaceBoundaryError::InvalidPath {
            reason: PathRejection::ParentTraversal,
            ..
        })
    ));

    let rebound = mgr
        .bind_session_workspace(&bound.session_id, &ws_b.path().to_string_lossy())
        .expect("rebind workspace");
    assert_eq!(
        rebound.root(),
        fs::canonicalize(ws_b.path()).expect("canon b")
    );
    assert!(matches!(
        mgr.bind_session_workspace("missing", &ws_b.path().to_string_lossy()),
        Err(WorkspaceBoundaryError::UnboundSession { .. })
    ));
    assert!(matches!(
        mgr.workspace_boundary("missing"),
        Err(WorkspaceBoundaryError::UnboundSession { .. })
    ));
}

#[test]
fn session_manager_update_cwd_rebinds_unbound_session_workspace() {
    let ws_a = TempSessionDir::new("rebind-cwd");
    let mgr = SessionManager::new();
    let unbound = mgr.create_session("/definitely-nonexistent-acp-workspace-path");
    assert!(unbound.canonical_workspace_root().is_none());
    assert!(matches!(
        unbound.resolve_workspace_path("file.txt"),
        Err(WorkspaceBoundaryError::UnboundSession { .. })
    ));

    let updated = mgr
        .update_cwd(&unbound.session_id, &ws_a.path().to_string_lossy())
        .expect("update cwd");
    assert_eq!(
        updated.canonical_workspace_root(),
        Some(fs::canonicalize(ws_a.path()).expect("canon a").as_path())
    );
}

#[test]
fn session_manager_revokes_turn_grants_on_finish_and_queued_drain() {
    let ws = TempSessionDir::new("fin");
    let store = Arc::new(PermissionStore::new());
    let (mgr, sid, t1) = start_bound_session_with_store(&ws, &store, false);

    let g1 = TurnGrantScope::try_new(&sid, t1, "write_file", "/ws/a").expect("g1");
    store
        .grant_turn_permission(g1.clone(), TurnGrantKind::TurnOverride)
        .expect("grant t1");
    assert!(!mgr.finish_turn(&sid, t1 + 99, SessionPhase::Idle));
    assert!(store.has_active_turn_grant(&g1));
    assert!(!mgr.finish_turn(&sid, t1, SessionPhase::Idle));
    assert!(!store.has_active_turn_grant(&g1));

    let TurnStart::Started(t2) = mgr.begin_turn(&sid, None) else {
        panic!("turn 2 start");
    };
    let g2 = TurnGrantScope::try_new(&sid, t2, "patch", "/ws/x").expect("g2");
    store
        .grant_turn_permission(g2.clone(), TurnGrantKind::TurnOverride)
        .expect("grant t2");
    assert!(mgr.push_queued_prompt(&sid, "follow up"));
    assert_eq!(
        mgr.next_queued_or_finish(&sid, t2, SessionPhase::Idle),
        QueuedOrFinished::Queued("follow up".to_string())
    );
    assert!(store.has_active_turn_grant(&g2));
    assert_eq!(
        mgr.next_queued_or_finish(&sid, t2, SessionPhase::Idle),
        QueuedOrFinished::Finished { cancelled: false }
    );
    assert!(!store.has_active_turn_grant(&g2));
}

#[test]
fn session_manager_revokes_grants_on_cancel_and_session_removal() {
    let ws = TempSessionDir::new("cancel");
    let store = Arc::new(PermissionStore::new());
    let (mgr, sid, t1) = start_bound_session_with_store(&ws, &store, true);

    let g1 = TurnGrantScope::try_new(&sid, t1, "terminal", "/ws").expect("g1");
    store
        .grant_turn_permission(g1.clone(), TurnGrantKind::TurnOverride)
        .expect("grant t1");
    assert!(mgr.request_cancel(&sid).is_some());
    assert!(!store.has_active_turn_grant(&g1));
    assert!(mgr.finish_turn(&sid, t1, SessionPhase::Idle));

    let TurnStart::Started(t2) = mgr.begin_turn(&sid, None) else {
        panic!("turn 2 start");
    };
    let g2 = TurnGrantScope::try_new(&sid, t2, "write_file", "/ws/y").expect("g2");
    store
        .grant_turn_permission(g2.clone(), TurnGrantKind::AllowOnce)
        .expect("grant t2");
    assert!(mgr.remove_session(&sid));
    assert!(!mgr.remove_session("nonexistent-session"));
    assert!(!store.has_active_turn_grant(&g2));
}
