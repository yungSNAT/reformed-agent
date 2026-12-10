use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::*;
use crate::chat::{Chat, Conn};
use crate::rpc_scope::METHOD_POLICIES;

fn caller(scopes: &[RpcScope], sessions: Option<&[&str]>) -> RpcCallerPolicy {
    RpcCallerPolicy {
        scopes: scopes.iter().copied().collect(),
        allowed_sessions: sessions.map(|s| s.iter().map(|x| (*x).to_owned()).collect()),
        revocation_generation: 2,
        expires_at_ms: 1000,
    }
}

#[test]
fn gateway_registry_and_method_policies_match_bidirectionally_without_duplicates() {
    let mut policy_names = BTreeSet::new();
    for entry in METHOD_POLICIES {
        assert!(
            policy_names.insert(entry.method),
            "duplicate policy entry for {}",
            entry.method
        );
    }
    let registered_names: BTreeSet<&'static str> = crate::chat::all_registered_method_names()
        .into_iter()
        .collect();
    assert_eq!(
        policy_names, registered_names,
        "METHOD_POLICIES and chat::all_registered_method_names() must be bidirectionally identical"
    );
}

#[test]
fn authorize_rpc_enforces_scopes_canonical_sessions_expiry_and_exact_revocation() {
    let mut params = Map::new();
    params.insert("session_id".into(), json!("sess-1"));

    let full = caller(
        &[
            RpcScope::DiagnosticsRead,
            RpcScope::SessionRead,
            RpcScope::SessionWrite,
            RpcScope::ApprovalRespond,
        ],
        None,
    );
    assert_eq!(
        authorize_rpc("unknown.method", &params, &full, 500, 2),
        Err(RpcAuthError::UnknownMethod("unknown.method".into()))
    );

    // Exact revocation-generation equality: both older (<) and future (>) generations fail closed.
    assert_eq!(
        authorize_rpc("session.status", &params, &full, 500, 3),
        Err(RpcAuthError::Revoked {
            caller_gen: 2,
            active_gen: 3
        })
    );
    assert_eq!(
        authorize_rpc("session.status", &params, &full, 500, 1),
        Err(RpcAuthError::Revoked {
            caller_gen: 2,
            active_gen: 1
        })
    );
    assert_eq!(
        authorize_rpc("session.status", &params, &full, 1000, 2),
        Err(RpcAuthError::Expired)
    );

    let read_only = caller(&[RpcScope::SessionRead], Some(&["sess-1"]));
    assert_eq!(
        authorize_rpc("prompt.submit", &params, &read_only, 500, 2),
        Err(RpcAuthError::MissingScope {
            method: "prompt.submit".into(),
            required: RpcScope::SessionWrite,
        })
    );
    assert!(authorize_rpc("session.status", &params, &read_only, 500, 2).is_ok());

    let mut other = Map::new();
    other.insert("session_id".into(), json!("sess-2"));
    assert_eq!(
        authorize_rpc("session.status", &other, &read_only, 500, 2),
        Err(RpcAuthError::UnauthorizedSession {
            method: "session.status".into(),
            session_id: "sess-2".into(),
        })
    );

    assert_eq!(
        authorize_rpc("session.status", &Map::new(), &read_only, 500, 2),
        Err(RpcAuthError::MissingSessionId("session.status".into()))
    );
    for bad_val in [json!(null), json!(42), json!(""), json!(" sess-1 ")] {
        let mut m = Map::new();
        m.insert("session_id".into(), bad_val);
        assert!(matches!(
            authorize_rpc("session.status", &m, &read_only, 500, 2),
            Err(RpcAuthError::InvalidSessionId { .. })
        ));
    }

    let writer = caller(&[RpcScope::SessionWrite], Some(&["sess-1"]));
    assert!(authorize_rpc("slash.exec", &Map::new(), &writer, 500, 2).is_ok());
    assert!(authorize_rpc("slash.exec", &params, &writer, 500, 2).is_ok());
    assert!(matches!(
        authorize_rpc("slash.exec", &other, &writer, 500, 2),
        Err(RpcAuthError::UnauthorizedSession { .. })
    ));
    for bad_val in [
        json!(null),
        json!(123),
        json!(""),
        json!("   "),
        json!("sess-1 "),
    ] {
        let mut m = Map::new();
        m.insert("session_id".into(), bad_val);
        assert!(matches!(
            authorize_rpc("slash.exec", &m, &writer, 500, 2),
            Err(RpcAuthError::InvalidSessionId { .. })
        ));
    }

    let approver = caller(&[RpcScope::ApprovalRespond], Some(&["sess-1"]));
    assert_eq!(
        authorize_rpc("approval.respond", &Map::new(), &approver, 500, 2),
        Err(RpcAuthError::UnknownMethod("approval.respond".into()))
    );

    for e in [
        RpcAuthError::UnknownMethod("x".into()),
        RpcAuthError::Expired,
        RpcAuthError::Revoked {
            caller_gen: 1,
            active_gen: 2,
        },
        RpcAuthError::MissingScope {
            method: "x".into(),
            required: RpcScope::HostExec,
        },
        RpcAuthError::MissingSessionId("x".into()),
        RpcAuthError::InvalidSessionId {
            method: "x".into(),
            reason: "bad".into(),
        },
        RpcAuthError::UnauthorizedSession {
            method: "x".into(),
            session_id: "s".into(),
        },
    ] {
        assert!(!e.to_string().is_empty());
    }
}

#[test]
fn execute_batch_authorized_interleaves_live_checks_with_execution() {
    let c = caller(&[RpcScope::DiagnosticsRead], None);
    let empty = Map::new();
    let reqs = [
        ("setup.status", &empty),
        ("wake.status", &empty),
        ("profiles.list", &empty),
    ];
    let live_gen = AtomicU64::new(2);
    let mut ran = Vec::new();
    let results = execute_batch_authorized(
        &reqs,
        &c,
        || (500, live_gen.load(Ordering::Acquire)),
        |method, _, _| {
            ran.push(method.to_owned());
            if method == "setup.status" {
                // Mid-batch revocation triggered by item 1 blocks items 2 and 3 before running.
                live_gen.store(3, Ordering::Release);
            }
            method.to_owned()
        },
    );
    assert_eq!(ran, vec!["setup.status"]);
    assert_eq!(results[0], Ok("setup.status".to_owned()));
    assert!(matches!(results[1], Err(RpcAuthError::Revoked { .. })));
    assert!(matches!(results[2], Err(RpcAuthError::Revoked { .. })));
}

#[test]
fn gateway_dispatch_blocks_denied_requests_notifications_batches_and_filters_session_list() {
    let home = tempfile::tempdir().unwrap();
    let store = hermes_agent::SessionPersistence::new(home.path());
    store
        .persist_session("allowed-sess", &[], None, Some("cli"), None, None)
        .unwrap();
    store
        .persist_session("secret-sess-1", &[], None, Some("cli"), None, None)
        .unwrap();
    store
        .persist_session("secret-sess-2", &[], None, Some("cli"), None, None)
        .unwrap();

    let config = hermes_config::load_config(home.path().to_str()).unwrap();
    let chat = Arc::new(Chat::new(config));
    let (outbox, _events) = tokio::sync::mpsc::unbounded_channel();
    let rev_gen = Arc::new(AtomicU64::new(2));
    let gate = Arc::new(RpcAuthGate::new(
        caller(
            &[RpcScope::SessionRead, RpcScope::DiagnosticsRead],
            Some(&["allowed-sess"]),
        ),
        Arc::clone(&rev_gen),
        Arc::new(|| 500),
    ));

    let mut conn = Conn::new(1, outbox.clone(), false);
    conn.auth_gate = Some(Arc::clone(&gate));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        // 1. session.list paginates strictly over authorized sessions (limit=1, offset=0)
        //    without leaking unauthorized sessions via `next_offset`.
        let listed = chat
            .call(&conn, "session.list", json!({"limit": 1, "offset": 0}))
            .await
            .expect("session.list authorized");
        let sessions = listed["sessions"].as_array().expect("sessions array");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], "allowed-sess");
        assert_eq!(listed["next_offset"], Value::Null);

        // 2. Denied single request (missing HostExec scope) fails at auth gate (-32003).
        let denied = chat
            .call(&conn, "shell.exec", json!({"command": "echo hi"}))
            .await
            .expect_err("shell.exec must be denied");
        assert_eq!(denied.0, -32003);

        // 3. Unauthorized session on session.status fails at auth gate (-32003).
        let denied_sess = chat
            .call(
                &conn,
                "session.status",
                json!({"session_id": "secret-sess-1"}),
            )
            .await
            .expect_err("unauthorized session must be denied");
        assert_eq!(denied_sess.0, -32003);

        // 4. Denied notification for mutating `session.create` (missing SessionCreate scope)
        //    produces no reply AND proves handler never executed (store stays at 3 sessions).
        let dispatch_one = |method: &str, params: Value| chat.call(&conn, method, params);
        let notif = json!({"jsonrpc": "2.0", "method": "session.create", "params": {}});
        assert_eq!(
            crate::reply_to(&notif.to_string(), &dispatch_one).await,
            None
        );
        let after_notif = hermes_agent::SessionPersistence::new(home.path())
            .list_session_page(10, 0)
            .unwrap();
        assert_eq!(after_notif.sessions.len(), 3);

        // 5. Production connection gate denies HostExec when host_input=false and honours live revocation.
        let mut prod_conn = Conn::new(2, outbox, false);
        prod_conn.auth_gate = Some(Arc::new(RpcAuthGate::for_gateway_connection(
            false,
            chat.revocation_generation(),
        )));
        let prod_denied = chat
            .call(&prod_conn, "shell.exec", json!({"command": "echo hi"}))
            .await
            .expect_err("non-host_input connection must deny HostExec");
        assert_eq!(prod_denied.0, -32003);
        assert!(chat
            .call(&prod_conn, "wake.status", json!({}))
            .await
            .is_ok());
        assert_eq!(chat.bump_revocation_generation(), 1);
        let revoked = chat
            .call(&prod_conn, "wake.status", json!({}))
            .await
            .expect_err("bumped revocation generation must deny existing connection");
        assert_eq!(revoked.0, -32003);

        // 6. JSON-RPC batch through reply_to: mid-batch revocation denies subsequent item.
        let rev_in_call = Arc::clone(&rev_gen);
        let dispatch_batch = |method: &str, params: Value| {
            let fut = chat.call(&conn, method, params);
            if method == "wake.status" {
                rev_in_call.store(3, Ordering::Release);
            }
            fut
        };
        let batch = json!([
            {"jsonrpc": "2.0", "id": 1, "method": "wake.status", "params": {}},
            {"jsonrpc": "2.0", "id": 2, "method": "profiles.list", "params": {}}
        ]);
        let reply = crate::reply_to(&batch.to_string(), &dispatch_batch)
            .await
            .expect("batch reply");
        let arr = reply.as_array().expect("batch array");
        assert_eq!(arr.len(), 2);
        assert!(arr[0].get("result").is_some());
        assert_eq!(arr[1]["error"]["code"], -32003);
    });
}
