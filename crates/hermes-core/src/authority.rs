//! Centralised execution authority and minimal typed decision-event contract (V1-1B).
//!
//! `V1-1B` owns all authoritative execution-permission decisions; `C2C-3` attaches
//! a durable hash-chained ledger writer via [`AuthorityDecisionSink`] without
//! introducing a second policy engine.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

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

/// Immutable execution authority bound to a turn or delegated child task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionAuthority {
    pub origin: ExecutionOrigin,
    /// Opaque scoped caller identifier (never raw secrets).
    pub principal: String,
    /// Active Hermes profile identifier.
    pub profile_id: String,
    pub attendance: ExecutionAttendance,
    pub approval_policy: ApprovalPolicy,
    pub network_policy: NetworkPolicy,
}

impl ExecutionAuthority {
    /// Constructs a new execution authority, enforcing that unattended turns
    /// can never hold `ApprovalPolicy::Yolo`.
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
        Self {
            origin,
            principal: principal.into(),
            profile_id: profile_id.into(),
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

/// Minimal typed decision event produced by `V1-1B` policy enforcement and consumed
/// by `C2C-3` audit sinks. Contains only safe allowlisted descriptors (never raw
/// commands, prompts, credentials, or unrestricted URLs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorityDecision {
    pub request_id: String,
    pub principal: String,
    pub origin: ExecutionOrigin,
    pub profile_id: String,
    pub attendance: ExecutionAttendance,
    pub action_kind: ActionKind,
    /// Safe canonical descriptor (e.g., `"git_push_protected_branch"`, `"yolo_toggle"`).
    pub target_descriptor: String,
    pub decision: DecisionOutcome,
    pub policy_rule: String,
    pub policy_revision: String,
    pub reason: String,
}

impl AuthorityDecision {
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
        Self {
            request_id: request_id.into(),
            principal: authority.principal.clone(),
            origin: authority.origin,
            profile_id: authority.profile_id.clone(),
            attendance: authority.attendance,
            action_kind,
            target_descriptor: target_descriptor.into(),
            decision,
            policy_rule: policy_rule.into(),
            policy_revision: policy_revision.into(),
            reason: reason.into(),
        }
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
        let unattended = ExecutionAuthority::new(
            ExecutionOrigin::Cron,
            "cron-job-1",
            "default",
            ExecutionAttendance::Unattended,
            ApprovalPolicy::Yolo,
            NetworkPolicy::Full,
        );
        assert!(unattended.is_unattended());
        assert!(!unattended.allows_yolo());
        assert_eq!(unattended.approval_policy, ApprovalPolicy::Strict);

        let parent = ExecutionAuthority::new(
            ExecutionOrigin::Cli,
            "local-admin",
            "prod",
            ExecutionAttendance::Interactive,
            ApprovalPolicy::Yolo,
            NetworkPolicy::Restricted,
        );
        assert!(parent.allows_yolo());

        // Child requesting wider network (Full) is clamped to parent's Restricted.
        let child_wide = parent.narrow_for_child(
            ExecutionOrigin::Subagent,
            ExecutionAttendance::Interactive,
            ApprovalPolicy::Yolo,
            NetworkPolicy::Full,
        );
        assert_eq!(child_wide.network_policy, NetworkPolicy::Restricted);
        assert_eq!(child_wide.approval_policy, ApprovalPolicy::Yolo);
        assert_eq!(child_wide.origin, ExecutionOrigin::Subagent);

        // Child narrowed to Unattended loses Yolo even if requested.
        let child_unattended = parent.narrow_for_child(
            ExecutionOrigin::Subagent,
            ExecutionAttendance::Unattended,
            ApprovalPolicy::Yolo,
            NetworkPolicy::LocalOnly,
        );
        assert!(child_unattended.is_unattended());
        assert!(!child_unattended.allows_yolo());
        assert_eq!(child_unattended.network_policy, NetworkPolicy::LocalOnly);

        // Unattended parent cannot produce an Interactive child.
        let grand_child = child_unattended.narrow_for_child(
            ExecutionOrigin::Subagent,
            ExecutionAttendance::Interactive,
            ApprovalPolicy::Yolo,
            NetworkPolicy::Full,
        );
        assert!(grand_child.is_unattended());
        assert!(!grand_child.allows_yolo());
        assert_eq!(grand_child.network_policy, NetworkPolicy::LocalOnly);
    }

    #[test]
    fn decision_event_and_noop_sink_roundtrip() {
        let auth = ExecutionAuthority::new(
            ExecutionOrigin::Cron,
            "cron-1",
            "default",
            ExecutionAttendance::Unattended,
            ApprovalPolicy::Strict,
            NetworkPolicy::LocalOnly,
        );
        let decision = AuthorityDecision::from_authority(
            &auth,
            "req-1",
            ActionKind::ShipCode,
            "git_push_main",
            DecisionOutcome::Denied,
            "unattended_ship_code",
            "v1",
            "interactive_approval_required",
        );
        let json = serde_json::to_string(&decision).unwrap();
        let back: AuthorityDecision = serde_json::from_str(&json).unwrap();
        assert_eq!(back, decision);
        let sink: SharedDecisionSink = Arc::new(NoopDecisionSink);
        assert!(sink.record(&decision).is_ok());
    }
}
