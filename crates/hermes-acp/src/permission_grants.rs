//! Per-turn scoped tool approval grants and automatic revocation ledger.
//!
//! Binds one-shot (`AllowOnce`) and turn-scoped capability override
//! (`TurnOverride`) grants strictly to `(session_id, turn_id, tool_name, target_scope)`
//! and revokes them automatically on turn completion, turn cancellation, or
//! session teardown.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::permissions::{
    ApprovalCallback, PermissionKind, PermissionOption, PermissionOutcome, PermissionStore,
};

static TURN_GRANT_IDS: AtomicU64 = AtomicU64::new(1);

/// Persistence lifetime of a turn-scoped permission grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnGrantKind {
    /// Consumed atomically on the first matching tool invocation in this turn.
    AllowOnce,
    /// Valid for repeated matching invocations until this turn ends or cancels.
    TurnOverride,
}

/// Exact authorization tuple binding a grant to one session, turn, tool, and target.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TurnGrantScope {
    pub session_id: String,
    pub turn_id: u64,
    pub tool_name: String,
    pub target_scope: String,
}

impl TurnGrantScope {
    /// Validate and construct a strict per-turn grant scope.
    pub fn try_new(
        session_id: impl Into<String>,
        turn_id: u64,
        tool_name: impl Into<String>,
        target_scope: impl Into<String>,
    ) -> Result<Self, TurnGrantError> {
        if turn_id == 0 {
            return Err(TurnGrantError::InvalidTurnId);
        }
        let session_id = validate_scope_field("session_id", session_id.into())?;
        let tool_name = validate_scope_field("tool_name", tool_name.into())?;
        let target_scope = validate_scope_field("target_scope", target_scope.into())?;
        Ok(Self {
            session_id,
            turn_id,
            tool_name,
            target_scope,
        })
    }

    pub(crate) fn validate(&self) -> Result<(), TurnGrantError> {
        if self.turn_id == 0 {
            return Err(TurnGrantError::InvalidTurnId);
        }
        validate_scope_field_ref("session_id", &self.session_id)?;
        validate_scope_field_ref("tool_name", &self.tool_name)?;
        validate_scope_field_ref("target_scope", &self.target_scope)?;
        Ok(())
    }
}

/// Failure returned when creating, recording, or checking a turn-scoped grant.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum TurnGrantError {
    /// Turn identifiers must be positive (starting from 1).
    InvalidTurnId,
    /// A required scope field was empty or contained control characters.
    InvalidScopeField { field: &'static str },
    /// Pending permission request belonged to a different session than its scope.
    CrossSessionRequest {
        request_session: String,
        scope_session: String,
    },
    /// The target turn has already completed or been cancelled.
    TurnClosed { session_id: String, turn_id: u64 },
    /// The owning session has been torn down.
    SessionClosed { session_id: String },
    /// No active grant matched `(session_id, turn_id, tool_name, target_scope)`.
    NoMatchingGrant,
}

impl fmt::Display for TurnGrantError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTurnId => write!(f, "turn_id must be greater than zero"),
            Self::InvalidScopeField { field } => {
                write!(
                    f,
                    "turn grant field '{field}' must be non-empty and free of control characters"
                )
            }
            Self::CrossSessionRequest {
                request_session,
                scope_session,
            } => write!(
                f,
                "permission request session '{request_session}' does not match scope session '{scope_session}'"
            ),
            Self::TurnClosed {
                session_id,
                turn_id,
            } => write!(
                f,
                "turn {turn_id} for session '{session_id}' is closed or cancelled"
            ),
            Self::SessionClosed { session_id } => {
                write!(f, "session '{session_id}' has been torn down")
            }
            Self::NoMatchingGrant => {
                write!(f, "no active turn-scoped permission grant matched")
            }
        }
    }
}

impl std::error::Error for TurnGrantError {}

/// Snapshot of an active turn-scoped permission grant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnGrantRecord {
    pub grant_id: String,
    pub scope: TurnGrantScope,
    pub kind: TurnGrantKind,
    pub created_at: u64,
}

/// Receipt emitted when an active turn-scoped grant authorizes a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnGrantAuthorization {
    pub grant_id: String,
    pub kind: TurnGrantKind,
    pub consumed: bool,
}

/// Outcome of checking a turn-scoped permission grant.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum TurnGrantDecision {
    Allowed(TurnGrantAuthorization),
    Denied(TurnGrantError),
}

impl TurnGrantDecision {
    /// Whether the tool call was authorized by a matching active grant.
    #[must_use]
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed(_))
    }
}

#[derive(Default)]
struct SessionTurnLifecycle {
    cancelled_through: u64,
    closed_turns: HashSet<u64>,
    session_closed: bool,
}

struct PendingScopeBinding {
    scope: TurnGrantScope,
    options: Vec<PermissionOption>,
}

/// In-memory ledger enforcing strict per-turn scoping and closed-turn tombstones.
#[derive(Default)]
pub(crate) struct TurnGrantLedger {
    grants: Vec<TurnGrantRecord>,
    pending_scopes: HashMap<String, PendingScopeBinding>,
    sessions: HashMap<String, SessionTurnLifecycle>,
}

impl TurnGrantLedger {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn grant(
        &mut self,
        scope: TurnGrantScope,
        kind: TurnGrantKind,
    ) -> Result<String, TurnGrantError> {
        scope.validate()?;
        self.ensure_turn_open(&scope.session_id, scope.turn_id)?;
        let grant_id = next_grant_id();
        self.grants.push(TurnGrantRecord {
            grant_id: grant_id.clone(),
            scope,
            kind,
            created_at: unix_timestamp_secs(),
        });
        Ok(grant_id)
    }

    pub(crate) fn authorize(&mut self, scope: &TurnGrantScope) -> TurnGrantDecision {
        if let Err(err) = scope.validate() {
            return TurnGrantDecision::Denied(err);
        }
        if let Err(err) = self.ensure_turn_open(&scope.session_id, scope.turn_id) {
            return TurnGrantDecision::Denied(err);
        }
        if let Some(entry) = self
            .grants
            .iter()
            .find(|entry| entry.scope == *scope && entry.kind == TurnGrantKind::TurnOverride)
        {
            return TurnGrantDecision::Allowed(TurnGrantAuthorization {
                grant_id: entry.grant_id.clone(),
                kind: TurnGrantKind::TurnOverride,
                consumed: false,
            });
        }
        let Some(index) = self
            .grants
            .iter()
            .position(|entry| entry.scope == *scope && entry.kind == TurnGrantKind::AllowOnce)
        else {
            return TurnGrantDecision::Denied(TurnGrantError::NoMatchingGrant);
        };
        let entry = self.grants.remove(index);
        TurnGrantDecision::Allowed(TurnGrantAuthorization {
            grant_id: entry.grant_id,
            kind: TurnGrantKind::AllowOnce,
            consumed: true,
        })
    }

    pub(crate) fn has_active_grant(&self, scope: &TurnGrantScope) -> bool {
        if scope.validate().is_err()
            || self
                .ensure_turn_open(&scope.session_id, scope.turn_id)
                .is_err()
        {
            return false;
        }
        self.grants.iter().any(|entry| entry.scope == *scope)
    }

    pub(crate) fn active_grants_for_turn(
        &self,
        session_id: &str,
        turn_id: u64,
    ) -> Vec<TurnGrantRecord> {
        self.grants
            .iter()
            .filter(|entry| entry.scope.session_id == session_id && entry.scope.turn_id == turn_id)
            .cloned()
            .collect()
    }

    pub(crate) fn register_pending_scope(
        &mut self,
        request_id: String,
        scope: TurnGrantScope,
        options: Vec<PermissionOption>,
    ) -> Result<(), TurnGrantError> {
        scope.validate()?;
        self.ensure_turn_open(&scope.session_id, scope.turn_id)?;
        self.pending_scopes
            .insert(request_id, PendingScopeBinding { scope, options });
        Ok(())
    }

    pub(crate) fn resolve_pending_scope(
        &mut self,
        request_id: &str,
        outcome: &PermissionOutcome,
    ) -> Option<Result<String, TurnGrantError>> {
        let binding = self.pending_scopes.remove(request_id)?;
        let kind = grant_kind_from_outcome(outcome, &binding.options)?;
        Some(self.grant(binding.scope, kind))
    }

    pub(crate) fn revoke_turn(&mut self, session_id: &str, turn_id: u64) -> (usize, Vec<String>) {
        self.sessions
            .entry(session_id.to_string())
            .or_default()
            .closed_turns
            .insert(turn_id);
        let removed_grants = self.retain_grants(|entry| {
            !(entry.scope.session_id == session_id && entry.scope.turn_id == turn_id)
        });
        let expired_requests = self.drain_pending_matching(|scope| {
            scope.session_id == session_id && scope.turn_id == turn_id
        });
        (removed_grants, expired_requests)
    }

    pub(crate) fn revoke_turns_through(
        &mut self,
        session_id: &str,
        cancel_through: u64,
    ) -> (usize, Vec<String>) {
        let lifecycle = self.sessions.entry(session_id.to_string()).or_default();
        lifecycle.cancelled_through = lifecycle.cancelled_through.max(cancel_through);
        let removed_grants = self.retain_grants(|entry| {
            !(entry.scope.session_id == session_id && entry.scope.turn_id <= cancel_through)
        });
        let expired_requests = self.drain_pending_matching(|scope| {
            scope.session_id == session_id && scope.turn_id <= cancel_through
        });
        (removed_grants, expired_requests)
    }

    pub(crate) fn revoke_session(&mut self, session_id: &str) -> (usize, Vec<String>) {
        let lifecycle = self.sessions.entry(session_id.to_string()).or_default();
        lifecycle.session_closed = true;
        let removed_grants = self.retain_grants(|entry| entry.scope.session_id != session_id);
        let expired_requests = self.drain_pending_matching(|scope| scope.session_id == session_id);
        (removed_grants, expired_requests)
    }

    fn ensure_turn_open(&self, session_id: &str, turn_id: u64) -> Result<(), TurnGrantError> {
        let Some(lifecycle) = self.sessions.get(session_id) else {
            return Ok(());
        };
        if lifecycle.session_closed {
            return Err(TurnGrantError::SessionClosed {
                session_id: session_id.to_string(),
            });
        }
        if turn_id <= lifecycle.cancelled_through || lifecycle.closed_turns.contains(&turn_id) {
            return Err(TurnGrantError::TurnClosed {
                session_id: session_id.to_string(),
                turn_id,
            });
        }
        Ok(())
    }

    fn retain_grants(&mut self, keep: impl Fn(&TurnGrantRecord) -> bool) -> usize {
        let before = self.grants.len();
        self.grants.retain(keep);
        before.saturating_sub(self.grants.len())
    }

    fn drain_pending_matching(&mut self, matches: impl Fn(&TurnGrantScope) -> bool) -> Vec<String> {
        let expired: Vec<String> = self
            .pending_scopes
            .iter()
            .filter(|(_, binding)| matches(&binding.scope))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            self.pending_scopes.remove(id);
        }
        expired
    }
}

fn validate_scope_field(field: &'static str, value: String) -> Result<String, TurnGrantError> {
    let trimmed = value.trim();
    validate_scope_field_ref(field, trimmed)?;
    Ok(trimmed.to_string())
}

fn validate_scope_field_ref(field: &'static str, value: &str) -> Result<(), TurnGrantError> {
    if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
        return Err(TurnGrantError::InvalidScopeField { field });
    }
    Ok(())
}

/// Build ACP permission options scoped strictly to a single turn (one-shot or turn override).
#[must_use]
pub fn turn_scoped_permission_options() -> Vec<PermissionOption> {
    vec![
        PermissionOption {
            option_id: "allow_once".to_string(),
            kind: PermissionKind::AllowOnce,
            name: "Allow once".to_string(),
        },
        PermissionOption {
            option_id: "allow_turn".to_string(),
            kind: PermissionKind::AllowOnce,
            name: "Allow for this turn".to_string(),
        },
        PermissionOption {
            option_id: "deny".to_string(),
            kind: PermissionKind::RejectOnce,
            name: "Deny".to_string(),
        },
    ]
}

/// Create a fail-closed [`ApprovalCallback`] backed by turn-scoped grants in `store`.
///
/// The callback treats the first argument (`command` / target scope) as the
/// exact `target_scope` bound to `(session_id, turn_id, tool_name)` and returns
/// `"once"` when an `AllowOnce` grant is consumed, `"session"` when a
/// `TurnOverride` grant matches, or `"deny"` otherwise.
#[must_use]
pub fn turn_scoped_approval_callback(
    store: Arc<PermissionStore>,
    session_id: impl Into<String>,
    turn_id: u64,
    tool_name: impl Into<String>,
) -> ApprovalCallback {
    let session_id = session_id.into();
    let tool_name = tool_name.into();
    Arc::new(move |target_scope, _description| {
        let Ok(scope) =
            TurnGrantScope::try_new(session_id.clone(), turn_id, tool_name.clone(), target_scope)
        else {
            return "deny".to_string();
        };
        match store.authorize_turn_tool(&scope) {
            TurnGrantDecision::Allowed(auth) => match auth.kind {
                TurnGrantKind::AllowOnce => "once".to_string(),
                TurnGrantKind::TurnOverride => "session".to_string(),
            },
            TurnGrantDecision::Denied(_) => "deny".to_string(),
        }
    })
}

fn grant_kind_from_outcome(
    outcome: &PermissionOutcome,
    allowed_options: &[PermissionOption],
) -> Option<TurnGrantKind> {
    let PermissionOutcome::Allowed { option_id } = outcome else {
        return None;
    };
    if !allowed_options
        .iter()
        .any(|option| option.option_id == *option_id)
    {
        return None;
    }
    match option_id.as_str() {
        "allow_once" => Some(TurnGrantKind::AllowOnce),
        "allow_turn" => Some(TurnGrantKind::TurnOverride),
        _ => None,
    }
}

fn next_grant_id() -> String {
    let id = TURN_GRANT_IDS.fetch_add(1, Ordering::Relaxed);
    format!("turn-grant-{id}")
}

fn unix_timestamp_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
#[path = "permission_grants_tests.rs"]
mod tests;
