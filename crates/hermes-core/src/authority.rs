//! Centralised execution authority and strict allowlisted decision-event contract (V1-1B).
//!
//! `V1-1B` owns all authoritative execution-permission decisions; `C2C-3` attaches
//! a durable hash-chained ledger writer via [`AuthorityDecisionSink`] without
//! introducing a second policy engine.

use std::sync::Arc;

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

/// Validates that an identifier or audit descriptor conforms to the strict non-secret allowlist.
/// Rejects empty strings, lengths > 96, whitespace, quotes, URLs (`://`), query/assignment chars
/// (`=`, `?`, `&`), and control characters.
pub fn validate_audit_token(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 96 {
        return Err("audit token must be 1..=96 ASCII characters".to_string());
    }
    if value.contains("://") {
        return Err("audit token must not contain a URL scheme".to_string());
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-' | b'/' | b'@'))
    {
        return Err("audit token contains disallowed characters".to_string());
    }
    Ok(())
}

fn sanitize_identifier(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if validate_audit_token(trimmed).is_ok() {
        trimmed.to_string()
    } else {
        fallback.to_string()
    }
}

/// Immutable execution authority bound to a turn or delegated child task.
///
/// All fields are private so invariants (unattended turns can never hold `Yolo`;
/// child narrowing is strictly monotonic; identifiers obey the safe token allowlist)
/// hold across both constructors and deserialization.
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
    /// and replacing non-allowlisted identifiers with opaque safe fallbacks.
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
            principal: sanitize_identifier(&principal_s, "opaque:principal"),
            profile_id: sanitize_identifier(&profile_s, "default"),
            attendance,
            approval_policy: effective_approval,
            network_policy,
        }
    }

    /// Derives a child authority whose privileges are monotonically bounded by `self`.
    /// A child (e.g., delegated subagent) can NEVER widen `attendance`, `approval_policy`,
    /// or `network_policy` beyond its parent.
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

/// Authoritative policy decision outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionOutcome {
    Approved,
    Denied,
    Escalated,
}

/// Closed taxonomy of security-relevant action kinds evaluated by execution authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    CommandExec,
    ShipCode,
    YoloToggle,
    McpToolCall,
    CloudEscalation,
    Uninstall,
}

/// Strict allowlisted decision event produced by `V1-1B` policy enforcement and consumed
/// by `C2C-3` audit sinks. All fields are private and validated against the safe token
/// allowlist on construction and deserialization (never raw commands, secrets, or URLs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthorityDecision {
    request_id: String,
    principal: String,
    origin: ExecutionOrigin,
    profile_id: String,
    attendance: ExecutionAttendance,
    action_kind: ActionKind,
    target_descriptor: String,
    decision: DecisionOutcome,
    policy_rule: String,
    policy_revision: String,
    reason: String,
}

#[derive(Deserialize)]
struct RawAuthorityDecision {
    request_id: String,
    principal: String,
    origin: ExecutionOrigin,
    profile_id: String,
    attendance: ExecutionAttendance,
    action_kind: ActionKind,
    target_descriptor: String,
    decision: DecisionOutcome,
    policy_rule: String,
    policy_revision: String,
    reason: String,
}

impl<'de> Deserialize<'de> for AuthorityDecision {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawAuthorityDecision::deserialize(deserializer)?;
        for (name, val) in [
            ("request_id", raw.request_id.as_str()),
            ("principal", raw.principal.as_str()),
            ("profile_id", raw.profile_id.as_str()),
            ("target_descriptor", raw.target_descriptor.as_str()),
            ("policy_rule", raw.policy_rule.as_str()),
            ("policy_revision", raw.policy_revision.as_str()),
            ("reason", raw.reason.as_str()),
        ] {
            validate_audit_token(val)
                .map_err(|e| serde::de::Error::custom(format!("invalid {name}: {e}")))?;
        }
        Ok(Self {
            request_id: raw.request_id,
            principal: raw.principal,
            origin: raw.origin,
            profile_id: raw.profile_id,
            attendance: raw.attendance,
            action_kind: raw.action_kind,
            target_descriptor: raw.target_descriptor,
            decision: raw.decision,
            policy_rule: raw.policy_rule,
            policy_revision: raw.policy_revision,
            reason: raw.reason,
        })
    }
}

impl AuthorityDecision {
    #[allow(clippy::too_many_arguments)]
    pub fn try_from_authority(
        authority: &ExecutionAuthority,
        request_id: impl Into<String>,
        action_kind: ActionKind,
        target_descriptor: impl Into<String>,
        decision: DecisionOutcome,
        policy_rule: impl Into<String>,
        policy_revision: impl Into<String>,
        reason: impl Into<String>,
    ) -> Result<Self, String> {
        let request_id = request_id.into();
        let target_descriptor = target_descriptor.into();
        let policy_rule = policy_rule.into();
        let policy_revision = policy_revision.into();
        let reason = reason.into();
        for (name, val) in [
            ("request_id", request_id.as_str()),
            ("target_descriptor", target_descriptor.as_str()),
            ("policy_rule", policy_rule.as_str()),
            ("policy_revision", policy_revision.as_str()),
            ("reason", reason.as_str()),
        ] {
            validate_audit_token(val).map_err(|e| format!("invalid {name}: {e}"))?;
        }
        Ok(Self {
            request_id,
            principal: authority.principal.clone(),
            origin: authority.origin,
            profile_id: authority.profile_id.clone(),
            attendance: authority.attendance,
            action_kind,
            target_descriptor,
            decision,
            policy_rule,
            policy_revision,
            reason,
        })
    }

    /// Convenience constructor that sanitises any non-allowlisted field to an opaque
    /// safe fallback token so audit events can never carry raw commands, URLs, or secrets.
    #[allow(clippy::too_many_arguments)]
    pub fn from_authority(
        authority: &ExecutionAuthority,
        request_id: impl Into<String>,
        action_kind: ActionKind,
        target_descriptor: impl Into<String>,
        decision: DecisionOutcome,
        policy_rule: impl Into<String>,
        policy_revision: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        let req = request_id.into();
        let target = target_descriptor.into();
        let rule = policy_rule.into();
        let rev = policy_revision.into();
        let rsn = reason.into();
        Self {
            request_id: sanitize_identifier(&req, "req:opaque"),
            principal: authority.principal.clone(),
            origin: authority.origin,
            profile_id: authority.profile_id.clone(),
            attendance: authority.attendance,
            action_kind,
            target_descriptor: sanitize_identifier(&target, "target:opaque"),
            decision,
            policy_rule: sanitize_identifier(&rule, "policy:opaque"),
            policy_revision: sanitize_identifier(&rev, "v1"),
            reason: sanitize_identifier(&rsn, "reason:opaque"),
        }
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }
    pub fn principal(&self) -> &str {
        &self.principal
    }
    pub fn origin(&self) -> ExecutionOrigin {
        self.origin
    }
    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }
    pub fn attendance(&self) -> ExecutionAttendance {
        self.attendance
    }
    pub fn action_kind(&self) -> ActionKind {
        self.action_kind
    }
    pub fn target_descriptor(&self) -> &str {
        &self.target_descriptor
    }
    pub fn decision(&self) -> DecisionOutcome {
        self.decision
    }
    pub fn policy_rule(&self) -> &str {
        &self.policy_rule
    }
    pub fn policy_revision(&self) -> &str {
        &self.policy_revision
    }
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

/// Sink interface for observing or durably recording authoritative policy decisions.
/// Fail-closed sinks return `Err(reason)` when a decision cannot be durably persisted.
pub trait AuthorityDecisionSink: Send + Sync {
    fn record(&self, decision: &AuthorityDecision) -> Result<(), String>;
}

/// Default no-op sink used until a durable audit ledger sink (C2C-3) is configured.
#[derive(Debug, Default)]
pub struct NoopDecisionSink;

impl AuthorityDecisionSink for NoopDecisionSink {
    fn record(&self, _decision: &AuthorityDecision) -> Result<(), String> {
        Ok(())
    }
}

pub type SharedDecisionSink = Arc<dyn AuthorityDecisionSink>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unattended_authority_cannot_hold_yolo_and_child_narrowing_is_monotonic() {
        assert!(ExecutionAuthority::try_new(
            ExecutionOrigin::Cron,
            "cron:nightly",
            "default",
            ExecutionAttendance::Unattended,
            ApprovalPolicy::Yolo,
            NetworkPolicy::Restricted,
        )
        .is_err());

        let bad_json = r#"{"origin":"cron","principal":"cron:nightly","profile_id":"default","attendance":"unattended","approval_policy":"yolo","network_policy":"restricted"}"#;
        assert!(serde_json::from_str::<ExecutionAuthority>(bad_json).is_err());

        let parent = ExecutionAuthority::new(
            ExecutionOrigin::Cli,
            "local:operator",
            "default",
            ExecutionAttendance::Interactive,
            ApprovalPolicy::Strict,
            NetworkPolicy::Restricted,
        );
        let child = parent.narrow_for_child(
            ExecutionOrigin::Subagent,
            ExecutionAttendance::Interactive,
            ApprovalPolicy::Yolo,
            NetworkPolicy::Full,
        );
        assert_eq!(child.approval_policy(), ApprovalPolicy::Strict);
        assert_eq!(child.network_policy(), NetworkPolicy::Restricted);
        assert!(!child.allows_yolo());
    }

    #[test]
    fn decision_event_enforces_allowlist_and_rejects_raw_commands_or_urls() {
        let auth = ExecutionAuthority::new(
            ExecutionOrigin::Cron,
            "cron:job-1",
            "work",
            ExecutionAttendance::Unattended,
            ApprovalPolicy::Strict,
            NetworkPolicy::LocalOnly,
        );
        assert!(AuthorityDecision::try_from_authority(
            &auth,
            "req-1",
            ActionKind::ShipCode,
            "git push origin main",
            DecisionOutcome::Denied,
            "unattended_ship_code",
            "v1",
            "interactive_approval_required",
        )
        .is_err());
        assert!(AuthorityDecision::try_from_authority(
            &auth,
            "req-1",
            ActionKind::ShipCode,
            "https://api.github.com/repos/a/b",
            DecisionOutcome::Denied,
            "unattended_ship_code",
            "v1",
            "interactive_approval_required",
        )
        .is_err());

        let ok = AuthorityDecision::try_from_authority(
            &auth,
            "req-1",
            ActionKind::ShipCode,
            "ship_code:git_push",
            DecisionOutcome::Denied,
            "unattended_ship_code",
            "v1",
            "interactive_approval_required",
        )
        .expect("valid allowlisted decision");
        let encoded = serde_json::to_string(&ok).expect("serialize");
        let decoded: AuthorityDecision = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, ok);
        assert!(NoopDecisionSink.record(&decoded).is_ok());
    }
}
