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
    // `all_registered_method_names()` chains canonical overrides and legacy areas, so collect
    // unique method names and assert strict bidirectional equality with `METHOD_POLICIES`.
    let registered_names: BTreeSet<&'static str> = crate::chat::all_registered_method_names()
        .into_iter()
        .collect();
    assert_eq!(
        policy_names, registered_names,
        "METHOD_POLICIES and chat::all_registered_method_names() must be bidirectionally identical"
    );
}

#[test]
fn authorize_rpc_enforces_scopes_canonical_sessions_expiry_and_revocation() {
    let mut params = Map::new();
    params.insert("session_id".into(), json!("sess-1"));

    // Unknown method always fails closed.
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

    // Revocation and expiry boundaries fail closed.
    assert_eq!(
        authorize_rpc("session.status", &params, &full, 500, 3),
        Err(RpcAuthError::Revoked {
            caller_gen: 2,
            active_gen: 3
        })
    );
    assert_eq!(
        authorize_rpc("session.status", &params, &full, 1000, 2),
        Err(RpcAuthError::Expired)
    );

    // Missing scope fails closed.
    let read_only = caller(&[RpcScope::SessionRead], Some(&["sess-1"]));
    assert_eq!(
        authorize_rpc("prompt.submit", &params, &read_only, 500, 2),
        Err(RpcAuthError::MissingScope {
            method: "prompt.submit".into(),
            required: RpcScope::SessionWrite,
        })
    );

    // Authorized canonical session succeeds; unauthorized or non-canonical fails closed.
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

    // RequiredParam rejects missing, null, non-string, empty and padded session_id.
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

    // OptionalParam permits absent key, but fails closed on null/non-string/empty/padded values.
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

    // Unregistered methods (including future approval.respond) fail closed as UnknownMethod.
    let approver = caller(&[RpcScope::ApprovalRespond], Some(&["sess-1"]));
    assert_eq!(
        authorize_rpc("approval.respond", &Map::new(), &approver, 500, 2),
        Err(RpcAuthError::UnknownMethod("approval.respond".into()))
    );

    // Display coverage for every error variant.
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
fn authorize_batch_revalidates_live_revocation_and_expiry_per_item() {
    let c = caller(&[RpcScope::DiagnosticsRead], None);
    let empty = Map::new();
    let reqs = [
        ("setup.status", &empty),
        ("wake.status", &empty),
        ("profiles.list", &empty),
    ];
    let mut step = 0u64;
    let verdicts = authorize_batch(&reqs, &c, || {
        step += 1;
        match step {
            1 => (500, 2),
            2 => (500, 3),  // revoked mid-batch
            _ => (1000, 2), // expired mid-batch
        }
    });
    assert!(verdicts[0].is_ok());
    assert!(matches!(verdicts[1], Err(RpcAuthError::Revoked { .. })));
    assert_eq!(verdicts[2], Err(RpcAuthError::Expired));
}

#[test]
fn gateway_dispatch_blocks_denied_requests_batches_and_filters_session_list() {
    let home = tempfile::tempdir().unwrap();
    let store = hermes_agent::SessionPersistence::new(home.path());
    store
        .persist_session("allowed-sess", &[], None, Some("cli"), None, None)
        .unwrap();
    store
        .persist_session("secret-sess", &[], None, Some("cli"), None, None)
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

    let mut conn = Conn::new(1, outbox, false);
    conn.auth_gate = Some(Arc::clone(&gate));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    rt.block_on(async {
        // 1. session.list filters results strictly to caller.allowed_sessions.
        let listed = chat
            .call(&conn, "session.list", Value::Object(Map::new()))
            .await
            .expect("session.list authorized");
        let sessions = listed["sessions"].as_array().expect("sessions array");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["id"], "allowed-sess");

        // 2. Denied single request (missing HostExec scope) fails at auth gate (-32001).
        let denied = chat
            .call(&conn, "shell.exec", json!({"command": "echo hi"}))
            .await
            .expect_err("shell.exec must be denied");
        assert_eq!(denied.0, -32001);

        // 3. Unauthorized session on session.status fails at auth gate (-32001).
        let denied_sess = chat
            .call(
                &conn,
                "session.status",
                json!({"session_id": "secret-sess"}),
            )
            .await
            .expect_err("unauthorized session must be denied");
        assert_eq!(denied_sess.0, -32001);

        // 4. JSON-RPC batch through reply_to: denied notification produces no reply & does not run;
        //    allowed item succeeds, then mid-batch revocation denies subsequent item in same batch.
        let rev_in_call = Arc::clone(&rev_gen);
        let call_count = Arc::new(AtomicU64::new(0));
        let count_ref = Arc::clone(&call_count);
        let dispatch = |method: &str, params: Value| {
            let fut = chat.call(&conn, method, params);
            if method == "wake.status" {
                rev_in_call.store(3, Ordering::Release);
                count_ref.fetch_add(1, Ordering::SeqCst);
            }
            fut
        };
        let batch = json!([
            {"jsonrpc": "2.0", "method": "shell.exec", "params": {"command": "echo nope"}},
            {"jsonrpc": "2.0", "id": 1, "method": "wake.status", "params": {}},
            {"jsonrpc": "2.0", "id": 2, "method": "profiles.list", "params": {}}
        ]);
        let reply = crate::reply_to(&batch.to_string(), &dispatch)
            .await
            .expect("batch reply");
        let arr = reply.as_array().expect("batch array");
        assert_eq!(arr.len(), 2);
        assert!(arr[0].get("result").is_some());
        assert_eq!(arr[1]["error"]["code"], -32001);
        assert_eq!(call_count.load(Ordering::SeqCst), 1);
    });
}
