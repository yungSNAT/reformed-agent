use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::permissions::{PermissionStore, TurnGrantKind};
use crate::session::{SessionManager, TurnStart};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("hermes-acp-scope-{label}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&path).expect("create temp workspace");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn make_turn_scope(label: &str) -> (TempDir, Arc<PermissionStore>, TurnToolScope) {
    let ws = TempDir::new(label);
    let store = Arc::new(PermissionStore::new());
    let boundary = WorkspaceBoundary::bind("s1", ws.path()).expect("bind");
    let scope = TurnToolScope::try_new(boundary, 1, Arc::clone(&store)).expect("scope");
    (ws, store, scope)
}

#[test]
fn classify_and_mutation_requirements_cover_editor_and_runtime_tools() {
    assert_eq!(classify_editor_tool("read_file"), EditorToolClass::ReadFile);
    assert_eq!(classify_editor_tool("read"), EditorToolClass::ReadFile);
    assert_eq!(
        classify_editor_tool("write_file"),
        EditorToolClass::EditFile
    );
    assert_eq!(classify_editor_tool("patch"), EditorToolClass::EditFile);
    assert_eq!(
        classify_editor_tool("search_files"),
        EditorToolClass::SearchFiles
    );
    assert_eq!(classify_editor_tool("grep"), EditorToolClass::SearchFiles);
    assert_eq!(classify_editor_tool("terminal"), EditorToolClass::Terminal);
    assert_eq!(classify_editor_tool("bash"), EditorToolClass::Terminal);
    assert_eq!(classify_editor_tool("web_search"), EditorToolClass::Other);

    assert!(tool_requires_mutation_grant("write_file"));
    assert!(tool_requires_mutation_grant("terminal"));
    assert!(tool_requires_mutation_grant("skill_manage"));
    assert!(!tool_requires_mutation_grant("read_file"));
    assert!(!tool_requires_mutation_grant("search_files"));
    assert!(!tool_requires_mutation_grant("web_search"));
}

#[test]
fn turn_tool_scope_enforces_identity_and_tool_allowlist() {
    let (ws, store, base) = make_turn_scope("allow");
    assert_eq!(
        TurnToolScope::try_new(base.workspace().clone(), 0, store).err(),
        Some(ToolScopeError::InvalidTurnId)
    );
    let scope = base
        .with_allowed_tools(["read_file", "search_files"])
        .expect("allowlist");
    assert_eq!(scope.session_id(), "s1");
    assert_eq!(scope.turn_id(), 1);
    assert_eq!(
        scope.workspace().root(),
        fs::canonicalize(ws.path()).expect("canon")
    );

    let args = json!({"path": "README.md"});
    assert_eq!(
        scope.authorize_tool_call("s2", 1, "read_file", Some(&args)),
        Err(ToolScopeError::CrossSession {
            expected_session: "s1".into(),
            actual_session: "s2".into(),
        })
    );
    assert_eq!(
        scope.authorize_tool_call("s1", 2, "read_file", Some(&args)),
        Err(ToolScopeError::TurnMismatch {
            expected_turn: 1,
            actual_turn: 2,
        })
    );
    assert_eq!(
        scope.authorize_tool_call("s1", 1, "   ", None),
        Err(ToolScopeError::InvalidToolName)
    );
    assert_eq!(
        scope.authorize_tool_call("s1", 1, "write_file", Some(&args)),
        Err(ToolScopeError::ToolNotAllowed {
            tool_name: "write_file".into(),
        })
    );
    assert!(scope
        .authorize_tool_call("s1", 1, "search_files", None)
        .is_ok());
}

#[test]
fn turn_tool_scope_authorizes_confined_reads_and_workspace_only_tools() {
    let (ws, _store, scope) = make_turn_scope("reads");
    let file = ws.path().join("README.md");
    fs::write(&file, "hello").expect("write readme");

    let read_ok = scope
        .authorize_tool_call("s1", 1, "read_file", Some(&json!({"path": "README.md"})))
        .expect("read authorized");
    assert_eq!(
        read_ok.resolved_path,
        Some(fs::canonicalize(&file).expect("canon readme"))
    );
    assert!(read_ok.grant.is_none());

    let relaxed = scope.with_approval_policy(ToolApprovalPolicy::WorkspaceOnly);
    let good_cases = [
        (
            "write_file",
            json!({"path": "ok.txt", "destination": "sub/ok2.txt"}),
        ),
        ("search_files", json!({"path": null})),
        ("search_files", json!({"directory": "."})),
        ("web_search", json!({"query": "rust"})),
        ("skill_manage", json!({"file_path": "a.md"})),
    ];
    for (tool, args) in good_cases {
        assert!(relaxed
            .authorize_tool_call("s1", 1, tool, Some(&args))
            .is_ok());
    }
}

#[test]
fn turn_tool_scope_rejects_missing_non_string_and_escaping_paths() {
    let (_ws, _store, base) = make_turn_scope("badpaths");
    let scope = base.with_approval_policy(ToolApprovalPolicy::WorkspaceOnly);

    assert_eq!(
        scope.authorize_tool_call("s1", 1, "read_file", None),
        Err(ToolScopeError::MissingTargetPath {
            tool_name: "read_file".into(),
        })
    );
    assert_eq!(
        scope.authorize_tool_call("s1", 1, "read_file", Some(&json!({"path": 42}))),
        Err(ToolScopeError::MissingTargetPath {
            tool_name: "read_file".into(),
        })
    );
    let bad_secondary = json!({"path": "ok.txt", "destination": "../escape.txt"});
    assert!(matches!(
        scope.authorize_tool_call("s1", 1, "write_file", Some(&bad_secondary)),
        Err(ToolScopeError::Workspace(
            WorkspaceBoundaryError::InvalidPath {
                reason: PathRejection::ParentTraversal,
                ..
            }
        ))
    ));
}

#[test]
fn terminal_scoping_rejects_escaping_workdir_and_control_bytes() {
    let (_ws, _store, scope) = make_turn_scope("term-bad");

    let bad_dir = json!({"workdir": "../outside", "command": "ls"});
    assert!(matches!(
        scope.authorize_tool_call("s1", 1, "terminal", Some(&bad_dir)),
        Err(ToolScopeError::Workspace(
            WorkspaceBoundaryError::InvalidPath {
                reason: PathRejection::ParentTraversal,
                ..
            }
        ))
    ));
    let bad_cmd = json!({"command": "echo hi\0bad"});
    assert!(matches!(
        scope.authorize_tool_call("s1", 1, "terminal", Some(&bad_cmd)),
        Err(ToolScopeError::Workspace(
            WorkspaceBoundaryError::InvalidPath {
                reason: PathRejection::ControlCharacter,
                ..
            }
        ))
    ));
}

#[test]
fn terminal_scoping_binds_canonical_workdir_and_consumes_allow_once() {
    let (ws, store, scope) = make_turn_scope("term-ok");
    fs::create_dir_all(ws.path().join("pkg")).expect("create pkg");

    let args = json!({"workdir": "pkg", "command": "echo a\n\t\recho b"});
    let grant_scope = scope
        .grant_scope_for("terminal", Some(&args))
        .expect("scope");
    assert!(grant_scope.target_scope.contains("::echo a\\n\\t\\recho b"));
    store
        .grant_turn_permission(grant_scope, TurnGrantKind::AllowOnce)
        .expect("grant");

    let auth = scope
        .authorize_tool_call("s1", 1, "terminal", Some(&args))
        .expect("authorized terminal");
    assert!(auth.grant.is_some_and(|g| g.consumed));
    assert_eq!(
        scope.authorize_tool_call("s1", 1, "terminal", Some(&args)),
        Err(ToolScopeError::PermissionDenied(
            TurnGrantError::NoMatchingGrant
        ))
    );

    let no_cmd = scope
        .grant_scope_for("process", Some(&json!({"action": "list"})))
        .expect("process scope");
    assert_eq!(
        no_cmd.target_scope,
        scope.workspace().root().to_string_lossy()
    );
    let no_args = scope
        .grant_scope_for("terminal", None)
        .expect("terminal none args");
    let blank_cmd = scope
        .grant_scope_for("terminal", Some(&json!({"command": "   "})))
        .expect("terminal blank cmd");
    assert_eq!(no_args.target_scope, no_cmd.target_scope);
    assert_eq!(blank_cmd.target_scope, no_cmd.target_scope);
}

#[test]
fn for_active_session_turn_rejects_invalid_missing_and_idle_turns() {
    let ws = TempDir::new("inactive");
    let store = Arc::new(PermissionStore::new());
    let mgr = SessionManager::new();

    assert_eq!(
        TurnToolScope::for_active_session_turn(&mgr, "missing", 0, Arc::clone(&store)).err(),
        Some(ToolScopeError::InvalidTurnId)
    );
    assert!(matches!(
        TurnToolScope::for_active_session_turn(&mgr, "missing", 1, Arc::clone(&store)).err(),
        Some(ToolScopeError::Workspace(
            WorkspaceBoundaryError::UnboundSession { .. }
        ))
    ));

    let sid = mgr
        .create_bound_session(&ws.path().to_string_lossy())
        .expect("bound")
        .session_id;
    assert_eq!(
        TurnToolScope::for_active_session_turn(&mgr, &sid, 1, Arc::clone(&store)).err(),
        Some(ToolScopeError::PermissionDenied(
            TurnGrantError::TurnClosed {
                session_id: sid.clone(),
                turn_id: 1,
            }
        ))
    );
    let TurnStart::Started(t1) = mgr.begin_turn(&sid, None) else {
        panic!("turn 1 start");
    };
    assert!(mgr.request_cancel(&sid).is_some());
    assert!(matches!(
        TurnToolScope::for_active_session_turn(&mgr, &sid, t1, Arc::clone(&store)).err(),
        Some(ToolScopeError::PermissionDenied(
            TurnGrantError::TurnClosed { .. }
        ))
    ));
}

#[test]
fn turn_scope_guard_revokes_grants_automatically_on_drop() {
    let ws = TempDir::new("guard");
    let store = Arc::new(PermissionStore::new());
    let mgr = SessionManager::new().with_permission_store(Arc::clone(&store));
    let sid = mgr
        .create_bound_session(&ws.path().to_string_lossy())
        .expect("bound")
        .session_id;

    let TurnStart::Started(t1) = mgr.begin_turn(&sid, None) else {
        panic!("turn 1 start");
    };
    let guard = TurnToolScope::for_active_session_turn(&mgr, &sid, t1, Arc::clone(&store))
        .expect("open active turn scope")
        .with_approval_policy(ToolApprovalPolicy::RequireGrantForAll)
        .into_guard();
    assert_eq!(guard.scope().turn_id(), t1);

    let read_args = json!({"path": "a.txt"});
    let grant_scope = guard
        .grant_scope_for("read_file", Some(&read_args))
        .expect("read grant scope");
    store
        .grant_turn_permission(grant_scope.clone(), TurnGrantKind::TurnOverride)
        .expect("grant read override");
    assert!(guard
        .authorize_tool_call(&sid, t1, "read_file", Some(&read_args))
        .is_ok());

    drop(guard);
    assert!(!store.has_active_turn_grant(&grant_scope));
    assert!(matches!(
        store.authorize_turn_tool(&grant_scope),
        TurnGrantDecision::Denied(TurnGrantError::TurnClosed { .. })
    ));
}

#[test]
fn tool_scope_error_display_and_invalid_allowlist_cover_all_variants() {
    let (_ws, _store, scope) = make_turn_scope("errs");
    assert_eq!(
        scope.with_allowed_tools(["ok", "bad\0name"]).err(),
        Some(ToolScopeError::InvalidToolName)
    );

    assert_eq!(
        ToolScopeError::from(TurnGrantError::NoMatchingGrant),
        ToolScopeError::PermissionDenied(TurnGrantError::NoMatchingGrant)
    );
    let errors = [
        ToolScopeError::InvalidTurnId,
        ToolScopeError::InvalidToolName,
        ToolScopeError::CrossSession {
            expected_session: "s1".into(),
            actual_session: "s2".into(),
        },
        ToolScopeError::TurnMismatch {
            expected_turn: 1,
            actual_turn: 2,
        },
        ToolScopeError::ToolNotAllowed {
            tool_name: "bash".into(),
        },
        ToolScopeError::MissingTargetPath {
            tool_name: "read_file".into(),
        },
        ToolScopeError::Workspace(WorkspaceBoundaryError::InvalidSessionId),
        ToolScopeError::PermissionDenied(TurnGrantError::NoMatchingGrant),
    ];
    for err in errors {
        assert!(!err.to_string().is_empty(), "empty display for {err:?}");
    }
}
