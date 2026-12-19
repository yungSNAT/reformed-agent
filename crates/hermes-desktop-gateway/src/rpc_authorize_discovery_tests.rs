use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::{RpcAuthGate, RpcCallerPolicy, LOCAL_ORIGIN_ONLY_METHODS};
use crate::rpc_scope::RpcScope;

fn scoped_policy(scopes: &[RpcScope], generation: u64, expires_at_ms: u64) -> RpcCallerPolicy {
    RpcCallerPolicy {
        scopes: scopes.iter().copied().collect(),
        allowed_sessions: None,
        revocation_generation: generation,
        expires_at_ms,
    }
}

#[test]
fn local_owner_discovers_host_and_local_origin_methods() {
    let rev_gen = Arc::new(AtomicU64::new(3));
    let gate = RpcAuthGate::for_gateway_connection(true, Arc::clone(&rev_gen));

    assert!(gate.advertises_method("shell.exec", true));
    assert!(gate.advertises_method("skills.proposals.approve", true));
    for method in LOCAL_ORIGIN_ONLY_METHODS {
        assert!(
            gate.advertises_method(method, true),
            "local owner should discover {method}"
        );
    }

    let candidate = [
        "setup.status",
        "shell.exec",
        "model.save_key",
        "unknown.method",
    ];
    assert_eq!(
        gate.filter_advertised_methods(candidate, true),
        vec!["setup.status", "shell.exec", "model.save_key"]
    );
}

#[test]
fn remote_client_filters_out_host_exec_proposals_and_local_origin_methods() {
    let rev_gen = Arc::new(AtomicU64::new(1));
    let gate = RpcAuthGate::for_gateway_connection(false, rev_gen);

    assert!(gate.advertises_method("setup.status", false));
    assert!(gate.advertises_method("session.list", false));
    assert!(gate.advertises_method("config.get", false));
    assert!(!gate.advertises_method("shell.exec", false));
    assert!(!gate.advertises_method("cli.exec", false));
    assert!(!gate.advertises_method("complete.path", false));
    assert!(!gate.advertises_method("projects.tree", false));
    assert!(!gate.advertises_method("skills.proposals.list", false));
    assert!(!gate.advertises_method("unknown.method", false));

    for method in LOCAL_ORIGIN_ONLY_METHODS {
        assert!(
            !gate.advertises_method(method, false),
            "remote client must not discover {method}"
        );
    }

    let filtered = gate.filter_advertised_methods(
        [
            "setup.status",
            "shell.exec",
            "model.options",
            "model.save_key",
            "model.disconnect",
            "provider.verify_key",
            "reload.env",
            "session.status",
            "unknown.method",
        ],
        false,
    );
    assert_eq!(filtered, vec!["setup.status", "session.status"]);
}

#[test]
fn narrower_policy_only_discovers_granted_scopes() {
    let policy = scoped_policy(&[RpcScope::DiagnosticsRead], 5, 1000);
    assert!(policy.permits_method_discovery("setup.status", false));
    assert!(!policy.permits_method_discovery("session.list", false));
    assert!(!policy.permits_method_discovery("model.options", true));
    assert!(!policy.permits_method_discovery("unknown.method", true));
    assert_eq!(
        policy.filter_advertised_methods(["setup.status", "session.list", "unknown.method"], true),
        vec!["setup.status"]
    );
}

#[test]
fn revoked_and_expired_gates_fail_closed_for_discovery() {
    let rev_gen = Arc::new(AtomicU64::new(7));
    let now = Arc::new(AtomicU64::new(500));
    let clock = Arc::clone(&now);
    let gate = RpcAuthGate::new(
        scoped_policy(&[RpcScope::DiagnosticsRead, RpcScope::ConfigRead], 7, 1000),
        Arc::clone(&rev_gen),
        Arc::new(move || clock.load(Ordering::Acquire)),
    );

    assert!(gate.advertises_method("setup.status", true));
    assert_eq!(
        gate.filter_advertised_methods(["setup.status", "model.options"], true),
        vec!["setup.status", "model.options"]
    );

    // Boundary expiry (now_ms == expires_at_ms) fails closed.
    now.store(1000, Ordering::Release);
    assert!(!gate.advertises_method("setup.status", true));
    assert!(gate
        .filter_advertised_methods(["setup.status", "model.options"], true)
        .is_empty());

    // Exact revocation-generation equality: both newer and older active generations fail closed.
    now.store(500, Ordering::Release);
    rev_gen.store(8, Ordering::Release);
    assert!(!gate.advertises_method("setup.status", true));
    assert!(gate
        .filter_advertised_methods(["setup.status", "model.options"], true)
        .is_empty());

    rev_gen.store(6, Ordering::Release);
    assert!(!gate.advertises_method("setup.status", true));
    assert!(gate
        .filter_advertised_methods(["setup.status", "model.options"], true)
        .is_empty());
}
