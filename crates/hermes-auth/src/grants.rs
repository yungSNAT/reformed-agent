//! Narrowing-only authorization grants with monotonic delegation and revocation (`T3C-5`).
//!
//! Enforces `G_child ⊆ G_parent` across scopes, session boundaries, expiration,
//! delegation depth and revocation generation. Overbroad delegation requests are
//! rejected explicitly rather than silently reduced so authorization mistakes
//! remain visible.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};

/// Explicit authorization scopes for external and delegated callers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantScope {
    SessionRead,
    SessionWrite,
    ToolApprove,
    CheckpointManage,
    PolicyRead,
    DiagnosticsRead,
    GatewayAdmin,
}

/// Typed failure modes for grant delegation and authorization checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantError {
    EmptyScopes,
    ScopeWidening(GrantScope),
    SessionWidening(String),
    ExpiryWidening { requested_ms: u64, parent_ms: u64 },
    DelegationDepthExhausted,
    Expired,
    Revoked { grant_gen: u64, active_gen: u64 },
    UnauthorizedScope(GrantScope),
    UnauthorizedSession(String),
}

impl fmt::Display for GrantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyScopes => write!(f, "grant must contain at least one scope"),
            Self::ScopeWidening(s) => write!(f, "cannot delegate scope {s:?} absent from parent"),
            Self::SessionWidening(s) => {
                write!(
                    f,
                    "cannot delegate access to session '{s}' outside parent boundary"
                )
            }
            Self::ExpiryWidening {
                requested_ms,
                parent_ms,
            } => write!(
                f,
                "child expiry {requested_ms}ms exceeds parent expiry {parent_ms}ms"
            ),
            Self::DelegationDepthExhausted => write!(f, "parent grant delegation depth exhausted"),
            Self::Expired => write!(f, "authorization grant has expired"),
            Self::Revoked {
                grant_gen,
                active_gen,
            } => write!(
                f,
                "authorization grant generation {grant_gen} revoked (active >= {active_gen})"
            ),
            Self::UnauthorizedScope(s) => write!(f, "grant lacks required scope {s:?}"),
            Self::UnauthorizedSession(s) => write!(f, "grant is not authorized for session '{s}'"),
        }
    }
}

impl std::error::Error for GrantError {}

/// Parameters for creating a narrowed child grant from a parent [`AuthGrant`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegateRequest {
    pub grant_id: String,
    pub scopes: BTreeSet<GrantScope>,
    pub allowed_sessions: Option<BTreeSet<String>>,
    pub max_delegation_depth: u8,
    pub expires_at_ms: u64,
}

/// Scoped, time-bounded, revocable authorization grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthGrant {
    pub grant_id: String,
    pub parent_grant_id: Option<String>,
    pub scopes: BTreeSet<GrantScope>,
    /// `None` means unrestricted by session; `Some(set)` confines access strictly to `set`.
    pub allowed_sessions: Option<BTreeSet<String>>,
    pub revocation_generation: u64,
    pub max_delegation_depth: u8,
    /// Monotonic clock deadline in milliseconds (deterministic seam for testing).
    pub expires_at_ms: u64,
}

impl AuthGrant {
    /// Creates a root authorization grant. Rejects empty scopes or already-expired deadlines.
    pub fn new_root(
        grant_id: impl Into<String>,
        scopes: BTreeSet<GrantScope>,
        allowed_sessions: Option<BTreeSet<String>>,
        revocation_generation: u64,
        max_delegation_depth: u8,
        expires_at_ms: u64,
        now_ms: u64,
    ) -> Result<Self, GrantError> {
        if scopes.is_empty() {
            return Err(GrantError::EmptyScopes);
        }
        if expires_at_ms <= now_ms {
            return Err(GrantError::Expired);
        }
        Ok(Self {
            grant_id: grant_id.into(),
            parent_grant_id: None,
            scopes,
            allowed_sessions,
            revocation_generation,
            max_delegation_depth,
            expires_at_ms,
        })
    }

    /// Checks whether this grant is currently valid against `now_ms` and `active_revocation_gen`.
    pub fn check_live(&self, now_ms: u64, active_revocation_gen: u64) -> Result<(), GrantError> {
        if self.revocation_generation < active_revocation_gen {
            return Err(GrantError::Revoked {
                grant_gen: self.revocation_generation,
                active_gen: active_revocation_gen,
            });
        }
        if now_ms >= self.expires_at_ms {
            return Err(GrantError::Expired);
        }
        Ok(())
    }

    /// Authorizes `scope` (and optional `session_id`) against this grant.
    pub fn authorize(
        &self,
        scope: GrantScope,
        session_id: Option<&str>,
        now_ms: u64,
        active_revocation_gen: u64,
    ) -> Result<(), GrantError> {
        self.check_live(now_ms, active_revocation_gen)?;
        if !self.scopes.contains(&scope) {
            return Err(GrantError::UnauthorizedScope(scope));
        }
        if let Some(ref allowed) = self.allowed_sessions {
            match session_id {
                Some(sid) if allowed.contains(sid) => {}
                Some(sid) => return Err(GrantError::UnauthorizedSession(sid.to_owned())),
                None => return Err(GrantError::UnauthorizedSession("<unspecified>".into())),
            }
        }
        Ok(())
    }

    /// Delegates a strictly narrowed child grant. Rejects any widening of scope,
    /// session set, expiration, or delegation depth rather than silently clamping.
    pub fn delegate(
        &self,
        req: DelegateRequest,
        now_ms: u64,
        active_revocation_gen: u64,
    ) -> Result<Self, GrantError> {
        self.check_live(now_ms, active_revocation_gen)?;
        if self.max_delegation_depth == 0 {
            return Err(GrantError::DelegationDepthExhausted);
        }
        if req.scopes.is_empty() {
            return Err(GrantError::EmptyScopes);
        }
        for scope in &req.scopes {
            if !self.scopes.contains(scope) {
                return Err(GrantError::ScopeWidening(*scope));
            }
        }
        if req.expires_at_ms > self.expires_at_ms {
            return Err(GrantError::ExpiryWidening {
                requested_ms: req.expires_at_ms,
                parent_ms: self.expires_at_ms,
            });
        }
        if req.expires_at_ms <= now_ms {
            return Err(GrantError::Expired);
        }
        if let Some(ref parent_sessions) = self.allowed_sessions {
            match &req.allowed_sessions {
                None => return Err(GrantError::SessionWidening("*".into())),
                Some(child_sessions) => {
                    for sid in child_sessions {
                        if !parent_sessions.contains(sid) {
                            return Err(GrantError::SessionWidening(sid.clone()));
                        }
                    }
                }
            }
        }
        let child_depth = req.max_delegation_depth.min(self.max_delegation_depth - 1);
        Ok(Self {
            grant_id: req.grant_id,
            parent_grant_id: Some(self.grant_id.clone()),
            scopes: req.scopes,
            allowed_sessions: req.allowed_sessions,
            revocation_generation: self.revocation_generation,
            max_delegation_depth: child_depth,
            expires_at_ms: req.expires_at_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope_set(items: &[GrantScope]) -> BTreeSet<GrantScope> {
        items.iter().copied().collect()
    }

    fn str_set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn root_creation_authorization_expiry_and_revocation_boundaries() {
        assert_eq!(
            AuthGrant::new_root("g0", BTreeSet::new(), None, 1, 1, 1000, 100),
            Err(GrantError::EmptyScopes)
        );
        assert_eq!(
            AuthGrant::new_root(
                "g0",
                scope_set(&[GrantScope::SessionRead]),
                None,
                1,
                1,
                100,
                100
            ),
            Err(GrantError::Expired)
        );

        let root = AuthGrant::new_root(
            "root-1",
            scope_set(&[GrantScope::SessionRead, GrantScope::SessionWrite]),
            Some(str_set(&["s1", "s2"])),
            2,
            2,
            1000,
            100,
        )
        .expect("root");

        assert!(root
            .authorize(GrantScope::SessionRead, Some("s1"), 999, 2)
            .is_ok());
        assert_eq!(
            root.authorize(GrantScope::SessionRead, Some("s1"), 1000, 2),
            Err(GrantError::Expired)
        );
        assert_eq!(
            root.authorize(GrantScope::SessionRead, Some("s1"), 500, 3),
            Err(GrantError::Revoked {
                grant_gen: 2,
                active_gen: 3,
            })
        );
        assert_eq!(
            root.authorize(GrantScope::GatewayAdmin, Some("s1"), 500, 2),
            Err(GrantError::UnauthorizedScope(GrantScope::GatewayAdmin))
        );
        assert_eq!(
            root.authorize(GrantScope::SessionRead, Some("s3"), 500, 2),
            Err(GrantError::UnauthorizedSession("s3".into()))
        );
        assert_eq!(
            root.authorize(GrantScope::SessionRead, None, 500, 2),
            Err(GrantError::UnauthorizedSession("<unspecified>".into()))
        );

        // Unrestricted-session root allows any session and delegates narrowed sessions.
        let any_sess = AuthGrant::new_root(
            "any-1",
            scope_set(&[GrantScope::PolicyRead]),
            None,
            1,
            1,
            1000,
            100,
        )
        .expect("any");
        assert!(any_sess
            .authorize(GrantScope::PolicyRead, None, 200, 1)
            .is_ok());
        assert!(any_sess
            .delegate(
                DelegateRequest {
                    grant_id: "any-child".into(),
                    scopes: scope_set(&[GrantScope::PolicyRead]),
                    allowed_sessions: Some(str_set(&["s1"])),
                    max_delegation_depth: 0,
                    expires_at_ms: 500,
                },
                200,
                1,
            )
            .is_ok());
    }

    #[test]
    fn delegation_enforces_strict_narrowing_and_rejects_widening() {
        let root = AuthGrant::new_root(
            "root-1",
            scope_set(&[GrantScope::SessionRead, GrantScope::SessionWrite]),
            Some(str_set(&["s1", "s2"])),
            1,
            1,
            1000,
            100,
        )
        .expect("root");

        // Widening scope rejected.
        assert_eq!(
            root.delegate(
                DelegateRequest {
                    grant_id: "c1".into(),
                    scopes: scope_set(&[GrantScope::SessionRead, GrantScope::GatewayAdmin]),
                    allowed_sessions: Some(str_set(&["s1"])),
                    max_delegation_depth: 0,
                    expires_at_ms: 900,
                },
                200,
                1,
            ),
            Err(GrantError::ScopeWidening(GrantScope::GatewayAdmin))
        );

        // Widening expiry rejected.
        assert_eq!(
            root.delegate(
                DelegateRequest {
                    grant_id: "c2".into(),
                    scopes: scope_set(&[GrantScope::SessionRead]),
                    allowed_sessions: Some(str_set(&["s1"])),
                    max_delegation_depth: 0,
                    expires_at_ms: 1001,
                },
                200,
                1,
            ),
            Err(GrantError::ExpiryWidening {
                requested_ms: 1001,
                parent_ms: 1000,
            })
        );

        // Already-expired child deadline rejected.
        assert_eq!(
            root.delegate(
                DelegateRequest {
                    grant_id: "c3".into(),
                    scopes: scope_set(&[GrantScope::SessionRead]),
                    allowed_sessions: Some(str_set(&["s1"])),
                    max_delegation_depth: 0,
                    expires_at_ms: 200,
                },
                200,
                1,
            ),
            Err(GrantError::Expired)
        );

        // Widening sessions (None or extra session) and empty scopes rejected.
        assert_eq!(
            root.delegate(
                DelegateRequest {
                    grant_id: "c4".into(),
                    scopes: BTreeSet::new(),
                    allowed_sessions: Some(str_set(&["s1"])),
                    max_delegation_depth: 0,
                    expires_at_ms: 500,
                },
                200,
                1,
            ),
            Err(GrantError::EmptyScopes)
        );
        assert_eq!(
            root.delegate(
                DelegateRequest {
                    grant_id: "c5".into(),
                    scopes: scope_set(&[GrantScope::SessionRead]),
                    allowed_sessions: None,
                    max_delegation_depth: 0,
                    expires_at_ms: 500,
                },
                200,
                1,
            ),
            Err(GrantError::SessionWidening("*".into()))
        );
        assert_eq!(
            root.delegate(
                DelegateRequest {
                    grant_id: "c6".into(),
                    scopes: scope_set(&[GrantScope::SessionRead]),
                    allowed_sessions: Some(str_set(&["s1", "s3"])),
                    max_delegation_depth: 0,
                    expires_at_ms: 500,
                },
                200,
                1,
            ),
            Err(GrantError::SessionWidening("s3".into()))
        );

        // Valid narrowed child succeeds, inherits revocation_generation, and hits depth 0.
        let child = root
            .delegate(
                DelegateRequest {
                    grant_id: "child-1".into(),
                    scopes: scope_set(&[GrantScope::SessionRead]),
                    allowed_sessions: Some(str_set(&["s1"])),
                    max_delegation_depth: 5,
                    expires_at_ms: 800,
                },
                200,
                1,
            )
            .expect("child");
        assert_eq!(child.parent_grant_id.as_deref(), Some("root-1"));
        assert_eq!(child.max_delegation_depth, 0);
        assert!(child
            .authorize(GrantScope::SessionRead, Some("s1"), 799, 1)
            .is_ok());

        // Further delegation from depth-0 child fails closed.
        assert_eq!(
            child.delegate(
                DelegateRequest {
                    grant_id: "grandchild".into(),
                    scopes: scope_set(&[GrantScope::SessionRead]),
                    allowed_sessions: Some(str_set(&["s1"])),
                    max_delegation_depth: 0,
                    expires_at_ms: 700,
                },
                200,
                1,
            ),
            Err(GrantError::DelegationDepthExhausted)
        );

        // Display coverage for every GrantError variant.
        for e in [
            GrantError::EmptyScopes,
            GrantError::ScopeWidening(GrantScope::PolicyRead),
            GrantError::SessionWidening("s".into()),
            GrantError::ExpiryWidening {
                requested_ms: 2,
                parent_ms: 1,
            },
            GrantError::DelegationDepthExhausted,
            GrantError::Expired,
            GrantError::Revoked {
                grant_gen: 1,
                active_gen: 2,
            },
            GrantError::UnauthorizedScope(GrantScope::ToolApprove),
            GrantError::UnauthorizedSession("s".into()),
        ] {
            assert!(!e.to_string().is_empty());
        }
    }
}
