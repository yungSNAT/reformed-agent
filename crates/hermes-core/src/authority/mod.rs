//! Centralised execution authority and closed-vocabulary decision-event contract (V1-1B).
//!
//! `V1-1B` owns all authoritative execution-permission decisions; `C2C-3` attaches
//! a durable hash-chained ledger writer via [`AuthorityDecisionSink`] without
//! introducing a second policy engine.

use serde::{Deserialize, Deserializer, Serialize};

/// Origin surface that initiated an execution turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionOrigin {
    Cli,
    Gateway,
    Cron,
    Webhook,
    Subagent,
    Desktop,
}

/// Whether a live human operator is interactively attending the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionAttendance {
    /// No interactive human present (cron, webhook, headless background, or narrowed child).
    Unattended = 0,
    /// Interactive human operator present.
    Interactive = 1,
}

/// Command approval policy for an execution authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalPolicy {
    /// Dangerous commands require explicit interactive approval (or fail closed if unattended).
    Strict = 0,
    /// Admin-private interactive auto-approval enabled (`/yolo`).
    Yolo = 1,
}

/// Network reachability policy for an execution authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkPolicy {
    /// Loopback / local-only endpoints permitted.
    LocalOnly = 0,
    /// Restricted allowlisted external endpoints permitted.
    Restricted = 1,
    /// Standard outbound network permitted.
    Full = 2,
}

mod decision;
pub use decision::*;

/// Validates a trusted opaque identifier (scoped principal, profile ID, or request ID).
/// Rejects empty strings, lengths > 64, whitespace, URLs, and arbitrary free text.
pub fn validate_audit_token(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 64 {
        return Err("opaque identifier must be 1..=64 ASCII characters".to_string());
    }
    if value.contains("://") {
        return Err("opaque identifier must not contain a URL scheme".to_string());
    }
    if !value.bytes().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b':' | b'-')
    }) {
        return Err("opaque identifier must use lowercase ASCII [a-z0-9._:-]".to_string());
    }
    Ok(())
}

pub(crate) fn sanitize_opaque_id(raw: &str, fallback: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if validate_audit_token(&lower).is_ok() {
        lower
    } else {
        fallback.to_string()
    }
}

/// Immutable execution authority bound to a turn or delegated child task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExecutionAuthority {
    origin: ExecutionOrigin,
    principal: String,
    profile_id: String,
    attendance: ExecutionAttendance,
    approval_policy: ApprovalPolicy,
    network_policy: NetworkPolicy,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawExecutionAuthority {
    origin: ExecutionOrigin,
    principal: String,
    profile_id: String,
    attendance: ExecutionAttendance,
    approval_policy: ApprovalPolicy,
    network_policy: NetworkPolicy,
}

impl<'de> Deserialize<'de> for ExecutionAuthority {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawExecutionAuthority::deserialize(deserializer)?;
        Self::try_new(
            raw.origin,
            raw.principal,
            raw.profile_id,
            raw.attendance,
            raw.approval_policy,
            raw.network_policy,
        )
        .map_err(serde::de::Error::custom)
    }
}

impl ExecutionAuthority {
    /// Fallible constructor enforcing all invariants without silent coercion.
    pub fn try_new(
        origin: ExecutionOrigin,
        principal: impl Into<String>,
        profile_id: impl Into<String>,
        attendance: ExecutionAttendance,
        approval_policy: ApprovalPolicy,
        network_policy: NetworkPolicy,
    ) -> Result<Self, String> {
        if attendance == ExecutionAttendance::Unattended && approval_policy == ApprovalPolicy::Yolo
        {
            return Err("unattended execution authority cannot hold ApprovalPolicy::Yolo".into());
        }
        let principal = principal.into();
        let profile_id = profile_id.into();
        validate_audit_token(&principal).map_err(|e| format!("invalid principal: {e}"))?;
        validate_audit_token(&profile_id).map_err(|e| format!("invalid profile_id: {e}"))?;
        Ok(Self {
            origin,
            principal,
            profile_id,
            attendance,
            approval_policy,
            network_policy,
        })
    }

    /// Constructs a valid execution authority, clamping `Unattended + Yolo` to `Strict`
    /// and normalizing non-allowlisted identifiers to safe opaque fallbacks.
    pub fn new(
        origin: ExecutionOrigin,
        principal: impl Into<String>,
        profile_id: impl Into<String>,
        attendance: ExecutionAttendance,
        approval_policy: ApprovalPolicy,
        network_policy: NetworkPolicy,
    ) -> Self {
        let effective_approval = match attendance {
            ExecutionAttendance::Unattended => ApprovalPolicy::Strict,
            ExecutionAttendance::Interactive => approval_policy,
        };
        let principal_s = principal.into();
        let profile_s = profile_id.into();
        Self {
            origin,
            principal: sanitize_opaque_id(&principal_s, "opaque:principal"),
            profile_id: sanitize_opaque_id(&profile_s, "default"),
            attendance,
            approval_policy: effective_approval,
            network_policy,
        }
    }

    /// Derives a child authority whose privileges are monotonically bounded by `self`.
    pub fn narrow_for_child(
        &self,
        child_origin: ExecutionOrigin,
        requested_attendance: ExecutionAttendance,
        requested_approval: ApprovalPolicy,
        requested_network: NetworkPolicy,
    ) -> Self {
        let attendance = self.attendance.min(requested_attendance);
        let approval_policy = match attendance {
            ExecutionAttendance::Unattended => ApprovalPolicy::Strict,
            ExecutionAttendance::Interactive => self.approval_policy.min(requested_approval),
        };
        let network_policy = self.network_policy.min(requested_network);
        Self {
            origin: child_origin,
            principal: self.principal.clone(),
            profile_id: self.profile_id.clone(),
            attendance,
            approval_policy,
            network_policy,
        }
    }

    pub fn origin(&self) -> ExecutionOrigin {
        self.origin
    }
    pub fn principal(&self) -> &str {
        &self.principal
    }
    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }
    pub fn attendance(&self) -> ExecutionAttendance {
        self.attendance
    }
    pub fn approval_policy(&self) -> ApprovalPolicy {
        self.approval_policy
    }
    pub fn network_policy(&self) -> NetworkPolicy {
        self.network_policy
    }
    pub fn is_unattended(&self) -> bool {
        self.attendance == ExecutionAttendance::Unattended
    }
    pub fn allows_yolo(&self) -> bool {
        self.attendance == ExecutionAttendance::Interactive
            && self.approval_policy == ApprovalPolicy::Yolo
    }
}
