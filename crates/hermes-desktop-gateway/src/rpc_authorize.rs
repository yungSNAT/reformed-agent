//! Pre-handler JSON-RPC scope, session-ownership and batch authorization (`T3C-5`).

use std::collections::BTreeSet;
use std::fmt;

use serde_json::{Map, Value};

use crate::rpc_scope::{policy_for_method, MethodPolicy, RpcScope, SessionBinding};

/// Live caller authorization envelope evaluated before every RPC handler executes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RpcCallerPolicy {
    pub scopes: BTreeSet<RpcScope>,
    /// `None` permits any session; `Some(set)` restricts session-bound RPCs strictly to `set`.
    pub allowed_sessions: Option<BTreeSet<String>>,
    pub revocation_generation: u64,
    /// Monotonic clock deadline in milliseconds.
    pub expires_at_ms: u64,
}

/// Typed denial reasons returned before handler execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RpcAuthError {
    UnknownMethod(String),
    Expired,
    Revoked { caller_gen: u64, active_gen: u64 },
    MissingScope { method: String, required: RpcScope },
    MissingSessionId(String),
    UnauthorizedSession { method: String, session_id: String },
}

impl fmt::Display for RpcAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownMethod(m) => write!(f, "unknown RPC method '{m}'"),
            Self::Expired => write!(f, "caller authorization has expired"),
            Self::Revoked {
                caller_gen,
                active_gen,
            } => write!(
                f,
                "caller authorization generation {caller_gen} revoked (active >= {active_gen})"
            ),
            Self::MissingScope { method, required } => {
                write!(f, "caller lacks scope {required:?} for method '{method}'")
            }
            Self::MissingSessionId(m) => {
                write!(f, "session-scoped caller must specify session_id for '{m}'")
            }
            Self::UnauthorizedSession { method, session_id } => {
                write!(
                    f,
                    "caller is not authorized for session '{session_id}' on '{method}'"
                )
            }
        }
    }
}

impl std::error::Error for RpcAuthError {}

/// Authorizes a single JSON-RPC call before handler execution, enforcing live
/// revocation, expiry boundary, explicit method scope and session ownership.
pub fn authorize_rpc(
    method: &str,
    params: &Map<String, Value>,
    caller: &RpcCallerPolicy,
    now_ms: u64,
    active_revocation_gen: u64,
) -> Result<&'static MethodPolicy, RpcAuthError> {
    if caller.revocation_generation < active_revocation_gen {
        return Err(RpcAuthError::Revoked {
            caller_gen: caller.revocation_generation,
            active_gen: active_revocation_gen,
        });
    }
    if now_ms >= caller.expires_at_ms {
        return Err(RpcAuthError::Expired);
    }
    let policy =
        policy_for_method(method).ok_or_else(|| RpcAuthError::UnknownMethod(method.to_owned()))?;
    if !caller.scopes.contains(&policy.scope) {
        return Err(RpcAuthError::MissingScope {
            method: method.to_owned(),
            required: policy.scope,
        });
    }
    if let Some(ref allowed) = caller.allowed_sessions {
        match policy.session_binding {
            SessionBinding::None => {}
            SessionBinding::RequiredParam(key) => {
                let sid = params
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| RpcAuthError::MissingSessionId(method.to_owned()))?;
                if !allowed.contains(sid) {
                    return Err(RpcAuthError::UnauthorizedSession {
                        method: method.to_owned(),
                        session_id: sid.to_owned(),
                    });
                }
            }
            SessionBinding::OptionalParam(key) => {
                if let Some(sid) = params
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if !allowed.contains(sid) {
                        return Err(RpcAuthError::UnauthorizedSession {
                            method: method.to_owned(),
                            session_id: sid.to_owned(),
                        });
                    }
                }
            }
        }
    }
    Ok(policy)
}

/// Evaluates authorization independently for every request in a JSON-RPC batch.
#[must_use]
pub fn authorize_batch(
    requests: &[(&str, &Map<String, Value>)],
    caller: &RpcCallerPolicy,
    now_ms: u64,
    active_revocation_gen: u64,
) -> Vec<Result<&'static MethodPolicy, RpcAuthError>> {
    requests
        .iter()
        .map(|(method, params)| {
            authorize_rpc(method, params, caller, now_ms, active_revocation_gen)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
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
    fn every_registered_gateway_method_has_an_explicit_scope_declaration() {
        let mut seen = BTreeSet::new();
        for entry in METHOD_POLICIES {
            assert!(
                seen.insert(entry.method),
                "duplicate METHOD_POLICIES entry: {}",
                entry.method
            );
        }
        for registered in crate::chat::all_registered_method_names() {
            assert!(
                policy_for_method(registered).is_some(),
                "registered RPC method '{registered}' is missing from rpc_scope::METHOD_POLICIES"
            );
        }
    }

    #[test]
    fn enforces_unknown_method_expiry_revocation_scope_and_session_ownership() {
        let c = caller(
            &[
                RpcScope::SessionRead,
                RpcScope::SessionWrite,
                RpcScope::DiagnosticsRead,
            ],
            Some(&["sess-1"]),
        );
        let empty = Map::new();
        let s1 = json!({"session_id": "sess-1"}).as_object().unwrap().clone();
        let s2 = json!({"session_id": "sess-2"}).as_object().unwrap().clone();

        // Authorized reads and writes on sess-1 succeed.
        assert!(authorize_rpc("setup.status", &empty, &c, 500, 2).is_ok());
        assert!(authorize_rpc("session.status", &s1, &c, 999, 2).is_ok());
        assert!(authorize_rpc("slash.exec", &empty, &c, 500, 2).is_ok());
        assert!(authorize_rpc("slash.exec", &s1, &c, 500, 2).is_ok());

        // Unknown method denied fail-closed.
        assert_eq!(
            authorize_rpc("evil.unregistered", &empty, &c, 500, 2),
            Err(RpcAuthError::UnknownMethod("evil.unregistered".into()))
        );

        // Expiry boundary & revocation generation enforced on live connections.
        assert_eq!(
            authorize_rpc("setup.status", &empty, &c, 1000, 2),
            Err(RpcAuthError::Expired)
        );
        assert_eq!(
            authorize_rpc("setup.status", &empty, &c, 500, 3),
            Err(RpcAuthError::Revoked {
                caller_gen: 2,
                active_gen: 3,
            })
        );

        // Missing scope denied.
        assert_eq!(
            authorize_rpc("shell.exec", &empty, &c, 500, 2),
            Err(RpcAuthError::MissingScope {
                method: "shell.exec".into(),
                required: RpcScope::HostExec,
            })
        );

        // Session-bound caller denied when session_id is absent or belongs to another session.
        assert_eq!(
            authorize_rpc("session.status", &empty, &c, 500, 2),
            Err(RpcAuthError::MissingSessionId("session.status".into()))
        );
        assert_eq!(
            authorize_rpc("session.status", &s2, &c, 500, 2),
            Err(RpcAuthError::UnauthorizedSession {
                method: "session.status".into(),
                session_id: "sess-2".into(),
            })
        );
        assert_eq!(
            authorize_rpc("slash.exec", &s2, &c, 500, 2),
            Err(RpcAuthError::UnauthorizedSession {
                method: "slash.exec".into(),
                session_id: "sess-2".into(),
            })
        );

        // Mixed-scope batch evaluates every item independently.
        let batch = authorize_batch(
            &[
                ("session.status", &s1),
                ("session.status", &s2),
                ("model.save_key", &empty),
            ],
            &c,
            500,
            2,
        );
        assert!(batch[0].is_ok());
        assert!(matches!(
            batch[1],
            Err(RpcAuthError::UnauthorizedSession { .. })
        ));
        assert!(matches!(batch[2], Err(RpcAuthError::MissingScope { .. })));

        // Unrestricted-session caller passes session-bound method.
        let admin = caller(&[RpcScope::SessionRead], None);
        assert!(authorize_rpc("session.status", &s2, &admin, 500, 2).is_ok());

        // Display coverage for every RpcAuthError variant.
        for e in [
            RpcAuthError::UnknownMethod("x".into()),
            RpcAuthError::Expired,
            RpcAuthError::Revoked {
                caller_gen: 1,
                active_gen: 2,
            },
            RpcAuthError::MissingScope {
                method: "m".into(),
                required: RpcScope::HostExec,
            },
            RpcAuthError::MissingSessionId("m".into()),
            RpcAuthError::UnauthorizedSession {
                method: "m".into(),
                session_id: "s".into(),
            },
        ] {
            assert!(!e.to_string().is_empty());
        }
    }
}
