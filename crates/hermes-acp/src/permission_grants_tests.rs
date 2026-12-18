use std::sync::Arc;

use super::*;
use crate::permissions::{
    build_permission_request, PermissionOutcome, PermissionRequest, PermissionStore,
};

fn scoped_request(id: &str, session_id: &str, command: &str) -> PermissionRequest {
    PermissionRequest {
        id: id.into(),
        session_id: session_id.into(),
        command: command.into(),
        description: format!("request {id}"),
        options: turn_scoped_permission_options(),
        created_at: 10,
    }
}

#[test]
fn scope_validation_rejects_zero_turn_empty_and_control_fields() {
    assert_eq!(
        TurnGrantScope::try_new("s1", 0, "write_file", "/ws/a"),
        Err(TurnGrantError::InvalidTurnId)
    );
    assert_eq!(
        TurnGrantScope::try_new("  ", 1, "write_file", "/ws/a"),
        Err(TurnGrantError::InvalidScopeField {
            field: "session_id"
        })
    );
    assert_eq!(
        TurnGrantScope::try_new("s1", 1, "bad\0tool", "/ws/a"),
        Err(TurnGrantError::InvalidScopeField { field: "tool_name" })
    );
    assert_eq!(
        TurnGrantScope::try_new("s1", 1, "write_file", "a\nb"),
        Err(TurnGrantError::InvalidScopeField {
            field: "target_scope"
        })
    );

    let trimmed = TurnGrantScope::try_new(" s1 ", 2, " patch ", " /ws/a.rs ").expect("trimmed");
    assert_eq!(trimmed.session_id, "s1");
    assert_eq!(trimmed.turn_id, 2);
    assert_eq!(trimmed.tool_name, "patch");
    assert_eq!(trimmed.target_scope, "/ws/a.rs");
}

#[test]
fn direct_struct_literal_validation_rejects_zero_turn_and_padded_fields() {
    let raw_bad_turn = TurnGrantScope {
        session_id: "s1".into(),
        turn_id: 0,
        tool_name: "patch".into(),
        target_scope: "/ws/a".into(),
    };
    assert_eq!(raw_bad_turn.validate(), Err(TurnGrantError::InvalidTurnId));

    let raw_padded = TurnGrantScope {
        session_id: " s1 ".into(),
        turn_id: 1,
        tool_name: "patch".into(),
        target_scope: "/ws/a".into(),
    };
    let store = PermissionStore::new();
    assert_eq!(
        store.authorize_turn_tool(&raw_padded),
        TurnGrantDecision::Denied(TurnGrantError::InvalidScopeField {
            field: "session_id"
        })
    );
    assert!(!store.has_active_turn_grant(&raw_padded));
}

#[test]
fn allow_once_is_consumed_atomically_and_isolated_by_exact_tuple() {
    let store = PermissionStore::new();
    let scope = TurnGrantScope::try_new("sess-1", 1, "write_file", "/ws/a.rs").expect("scope");
    let grant_id = store
        .grant_turn_permission(scope.clone(), TurnGrantKind::AllowOnce)
        .expect("grant allow_once");
    assert!(grant_id.starts_with("turn-grant-"));
    assert_eq!(store.active_turn_grants("sess-1", 1).len(), 1);
    assert!(store.has_active_turn_grant(&scope));

    for other in [
        TurnGrantScope::try_new("sess-2", 1, "write_file", "/ws/a.rs").expect("s2"),
        TurnGrantScope::try_new("sess-1", 2, "write_file", "/ws/a.rs").expect("t2"),
        TurnGrantScope::try_new("sess-1", 1, "patch", "/ws/a.rs").expect("tool"),
        TurnGrantScope::try_new("sess-1", 1, "write_file", "/ws/b.rs").expect("target"),
    ] {
        let decision = store.authorize_turn_tool(&other);
        assert!(!decision.is_allowed());
        assert_eq!(
            decision,
            TurnGrantDecision::Denied(TurnGrantError::NoMatchingGrant)
        );
    }

    let first = store.authorize_turn_tool(&scope);
    assert!(first.is_allowed());
    assert_eq!(
        first,
        TurnGrantDecision::Allowed(TurnGrantAuthorization {
            grant_id,
            kind: TurnGrantKind::AllowOnce,
            consumed: true,
        })
    );
    assert_eq!(
        store.authorize_turn_tool(&scope),
        TurnGrantDecision::Denied(TurnGrantError::NoMatchingGrant)
    );
    assert!(store.active_turn_grants("sess-1", 1).is_empty());
}

#[test]
fn turn_override_reuses_within_turn_and_expires_on_revoke() {
    let store = PermissionStore::new();
    let scope = TurnGrantScope::try_new("sess-1", 3, "terminal", "/ws::cargo test").expect("scope");
    let grant_id = store
        .grant_turn_permission(scope.clone(), TurnGrantKind::TurnOverride)
        .expect("grant override");

    for _ in 0..3 {
        assert_eq!(
            store.authorize_turn_tool(&scope),
            TurnGrantDecision::Allowed(TurnGrantAuthorization {
                grant_id: grant_id.clone(),
                kind: TurnGrantKind::TurnOverride,
                consumed: false,
            })
        );
    }

    let pending_scope = TurnGrantScope::try_new("sess-1", 3, "patch", "/ws/f").expect("p");
    store
        .add_scoped_pending(scoped_request("req-t3", "sess-1", "patch"), pending_scope)
        .expect("add pending t3");
    assert_eq!(store.revoke_turn("sess-1", 3), 1);
    assert!(store.list_pending().is_empty());
    assert!(!store.has_active_turn_grant(&scope));
    let closed = TurnGrantError::TurnClosed {
        session_id: "sess-1".into(),
        turn_id: 3,
    };
    assert_eq!(
        store.authorize_turn_tool(&scope),
        TurnGrantDecision::Denied(closed.clone())
    );
    assert_eq!(
        store.grant_turn_permission(scope, TurnGrantKind::AllowOnce),
        Err(closed)
    );
}

#[test]
fn scoped_pending_approvals_mint_once_and_turn_grants() {
    let store = PermissionStore::new();
    let scope_once = TurnGrantScope::try_new("s1", 1, "write_file", "/ws/f1").expect("s1");
    let scope_turn = TurnGrantScope::try_new("s1", 1, "patch", "/ws/f2").expect("s2");

    let mut bad_req = build_permission_request("other", "write_file", "desc", false, 1);
    bad_req.id = "req-cross".to_string();
    assert_eq!(
        store.add_scoped_pending(bad_req, scope_once.clone()),
        Err(TurnGrantError::CrossSessionRequest {
            request_session: "other".into(),
            scope_session: "s1".into(),
        })
    );

    store
        .add_scoped_pending(
            scoped_request("req-once", "s1", "write_file"),
            scope_once.clone(),
        )
        .expect("add once");
    assert!(store.resolve(
        "req-once",
        PermissionOutcome::Allowed {
            option_id: "allow_once".into()
        }
    ));
    assert!(store.authorize_turn_tool(&scope_once).is_allowed());
    assert!(!store.authorize_turn_tool(&scope_once).is_allowed());

    store
        .add_scoped_pending(
            scoped_request("req-turn", "s1", "patch"),
            scope_turn.clone(),
        )
        .expect("add turn");
    assert!(store.resolve(
        "req-turn",
        PermissionOutcome::Allowed {
            option_id: "allow_turn".into()
        }
    ));
    assert!(store.authorize_turn_tool(&scope_turn).is_allowed());
    assert!(store.authorize_turn_tool(&scope_turn).is_allowed());
}

#[test]
fn scoped_pending_denials_and_disallowed_options_do_not_mint_grants() {
    let store = PermissionStore::new();
    let scope_deny = TurnGrantScope::try_new("s1", 1, "patch", "/ws/f3").expect("deny scope");

    for (req_id, outcome) in [
        ("req-deny", PermissionOutcome::Denied),
        (
            "req-disallowed",
            PermissionOutcome::Allowed {
                option_id: "allow_always".into(),
            },
        ),
        (
            "req-reject-opt",
            PermissionOutcome::Allowed {
                option_id: "deny".into(),
            },
        ),
    ] {
        store
            .add_scoped_pending(scoped_request(req_id, "s1", "patch"), scope_deny.clone())
            .expect("add pending");
        assert!(store.resolve(req_id, outcome));
        assert!(!store.has_active_turn_grant(&scope_deny));
    }
}

#[test]
fn cancel_through_and_session_teardown_expire_pending_and_close_session() {
    let store = PermissionStore::new();
    let scope_exp = TurnGrantScope::try_new("s1", 2, "terminal", "/ws").expect("exp scope");
    store
        .add_scoped_pending(
            scoped_request("req-exp", "s1", "terminal"),
            scope_exp.clone(),
        )
        .expect("add exp");
    assert_eq!(store.revoke_turns_through("s1", 2), 0);
    assert!(store.list_pending().is_empty());
    assert!(!store.resolve("req-exp", PermissionOutcome::Denied));
    assert!(store
        .drain_resolved()
        .iter()
        .any(|(id, out)| id == "req-exp" && matches!(out, PermissionOutcome::Denied)));

    let scope_t3 = TurnGrantScope::try_new("s1", 3, "write_file", "/ws/f4").expect("t3");
    store
        .grant_turn_permission(scope_t3.clone(), TurnGrantKind::AllowOnce)
        .expect("grant t3");
    assert_eq!(store.revoke_session("s1"), 1);
    assert_eq!(
        store.authorize_turn_tool(&scope_t3),
        TurnGrantDecision::Denied(TurnGrantError::SessionClosed {
            session_id: "s1".into()
        })
    );
}

#[test]
fn turn_scoped_approval_callback_enforces_exact_target_and_revocation() {
    let store = Arc::new(PermissionStore::new());
    let callback = turn_scoped_approval_callback(Arc::clone(&store), "sess-cb", 1, "terminal");

    assert_eq!(callback("", "empty"), "deny");
    assert_eq!(callback("cargo test", "no grant"), "deny");

    let once_scope = TurnGrantScope::try_new("sess-cb", 1, "terminal", "cargo check").expect("s");
    store
        .grant_turn_permission(once_scope, TurnGrantKind::AllowOnce)
        .expect("grant once");
    assert_eq!(callback("cargo check", "first"), "once");
    assert_eq!(callback("cargo check", "second"), "deny");

    let turn_scope = TurnGrantScope::try_new("sess-cb", 1, "terminal", "cargo test").expect("t");
    store
        .grant_turn_permission(turn_scope, TurnGrantKind::TurnOverride)
        .expect("grant turn");
    assert_eq!(callback("cargo test", "first"), "session");
    assert_eq!(callback("cargo test", "second"), "session");

    assert_eq!(store.revoke_turn("sess-cb", 1), 1);
    assert_eq!(callback("cargo test", "after revoke"), "deny");
}

#[test]
fn turn_grant_error_display_covers_all_variants() {
    let errors = [
        TurnGrantError::InvalidTurnId,
        TurnGrantError::InvalidScopeField { field: "tool_name" },
        TurnGrantError::CrossSessionRequest {
            request_session: "s1".into(),
            scope_session: "s2".into(),
        },
        TurnGrantError::TurnClosed {
            session_id: "s1".into(),
            turn_id: 2,
        },
        TurnGrantError::SessionClosed {
            session_id: "s1".into(),
        },
        TurnGrantError::NoMatchingGrant,
    ];
    for err in errors {
        assert!(!err.to_string().is_empty(), "empty display for {err:?}");
    }
}
