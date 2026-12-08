use super::{
    sanitize_opaque_id, validate_audit_token, ExecutionAttendance, ExecutionAuthority,
    ExecutionOrigin,
};
use serde::{Deserialize, Deserializer, Serialize};
use std::sync::Arc;

/// Closed semantic descriptor for security-relevant targets (never raw commands or secrets).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetDescriptor {
    ShipCodeGitPush,
    ShipCodeGhPrMerge,
    ShipCodeGhReleaseWrite,
    ShipCodeGhApiWrite,
    ShipCodeGithubHttpWrite,
    ShipCodePackagePublish,
    ShipCodeUnparsedWrapper,
    WinFloorDiskWipe,
    WinFloorDriveRootDelete,
    WinFloorSystemShutdown,
    WinFloorFetchThenRun,
    WinFloorEncodedPowershell,
    YoloEnable,
    YoloDisable,
    YoloBypass,
    ProtectedCommand,
}

impl TargetDescriptor {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ShipCodeGitPush => "ship_code:git_push",
            Self::ShipCodeGhPrMerge => "ship_code:gh_pr_merge",
            Self::ShipCodeGhReleaseWrite => "ship_code:gh_release_write",
            Self::ShipCodeGhApiWrite => "ship_code:gh_api_write",
            Self::ShipCodeGithubHttpWrite => "ship_code:github_http_write",
            Self::ShipCodePackagePublish => "ship_code:package_publish",
            Self::ShipCodeUnparsedWrapper => "ship_code:unparsed_wrapper",
            Self::WinFloorDiskWipe => "win_floor:disk_wipe",
            Self::WinFloorDriveRootDelete => "win_floor:drive_root_delete",
            Self::WinFloorSystemShutdown => "win_floor:system_shutdown",
            Self::WinFloorFetchThenRun => "win_floor:fetch_then_run",
            Self::WinFloorEncodedPowershell => "win_floor:encoded_powershell",
            Self::YoloEnable => "yolo_enable",
            Self::YoloDisable => "yolo_disable",
            Self::YoloBypass => "yolo_bypass",
            Self::ProtectedCommand => "protected_command",
        }
    }
}

/// Closed policy rule identifier for authoritative decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyRule {
    UnattendedShipCode,
    UnattendedWindowsFloor,
    CommandApproval,
    InteractiveApproval,
    YoloUnattendedRefused,
    YoloAdminRequired,
    YoloPrivateDmRequired,
    YoloAdminPrivateDm,
    YoloDisableAlwaysAllowed,
}

impl PolicyRule {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UnattendedShipCode => "v1_1b:unattended_ship_code",
            Self::UnattendedWindowsFloor => "v1_1b:unattended_windows_floor",
            Self::CommandApproval => "v1_1b:command_approval",
            Self::InteractiveApproval => "v1_1b:interactive_approval",
            Self::YoloUnattendedRefused => "v1_1b:yolo_unattended_refused",
            Self::YoloAdminRequired => "v1_1b:yolo_admin_required",
            Self::YoloPrivateDmRequired => "v1_1b:yolo_private_dm_required",
            Self::YoloAdminPrivateDm => "v1_1b:yolo_admin_private_dm",
            Self::YoloDisableAlwaysAllowed => "v1_1b:yolo_disable_always_allowed",
        }
    }
}

/// Closed reason code for authoritative decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionReason {
    InteractiveApprovalRequired,
    YoloBypass,
    UserApproved,
    UserDenied,
    AuditSinkUnavailable,
    UnattendedOriginRefused,
    AdminPrivilegesRequired,
    SharedChatRefused,
    AdminEnabledYolo,
    SessionYoloDisabled,
}

impl DecisionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InteractiveApprovalRequired => "interactive_approval_required",
            Self::YoloBypass => "yolo_bypass",
            Self::UserApproved => "user_approved",
            Self::UserDenied => "user_denied",
            Self::AuditSinkUnavailable => "audit_sink_unavailable",
            Self::UnattendedOriginRefused => "unattended_origin_refused",
            Self::AdminPrivilegesRequired => "admin_privileges_required",
            Self::SharedChatRefused => "shared_chat_refused",
            Self::AdminEnabledYolo => "admin_enabled_yolo",
            Self::SessionYoloDisabled => "session_yolo_disabled",
        }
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

/// Closed-vocabulary decision event produced by `V1-1B` policy enforcement and consumed
/// by `C2C-3` audit sinks. Semantic fields use closed enums so raw commands, secrets,
/// and arbitrary URLs cannot be represented at the type level.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthorityDecision {
    request_id: String,
    principal: String,
    origin: ExecutionOrigin,
    profile_id: String,
    attendance: ExecutionAttendance,
    action_kind: ActionKind,
    target_descriptor: TargetDescriptor,
    decision: DecisionOutcome,
    policy_rule: PolicyRule,
    policy_revision: String,
    reason: DecisionReason,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAuthorityDecision {
    request_id: String,
    principal: String,
    origin: ExecutionOrigin,
    profile_id: String,
    attendance: ExecutionAttendance,
    action_kind: ActionKind,
    target_descriptor: TargetDescriptor,
    decision: DecisionOutcome,
    policy_rule: PolicyRule,
    policy_revision: String,
    reason: DecisionReason,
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
            ("policy_revision", raw.policy_revision.as_str()),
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
        target_descriptor: TargetDescriptor,
        decision: DecisionOutcome,
        policy_rule: PolicyRule,
        policy_revision: impl Into<String>,
        reason: DecisionReason,
    ) -> Result<Self, String> {
        let request_id = request_id.into();
        let policy_revision = policy_revision.into();
        validate_audit_token(&request_id).map_err(|e| format!("invalid request_id: {e}"))?;
        validate_audit_token(&policy_revision)
            .map_err(|e| format!("invalid policy_revision: {e}"))?;
        Ok(Self {
            request_id,
            principal: authority.principal().to_string(),
            origin: authority.origin(),
            profile_id: authority.profile_id().to_string(),
            attendance: authority.attendance(),
            action_kind,
            target_descriptor,
            decision,
            policy_rule,
            policy_revision,
            reason,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_authority(
        authority: &ExecutionAuthority,
        request_id: impl Into<String>,
        action_kind: ActionKind,
        target_descriptor: TargetDescriptor,
        decision: DecisionOutcome,
        policy_rule: PolicyRule,
        policy_revision: impl Into<String>,
        reason: DecisionReason,
    ) -> Self {
        let req = request_id.into();
        let rev = policy_revision.into();
        Self {
            request_id: sanitize_opaque_id(&req, "req:opaque"),
            principal: authority.principal().to_string(),
            origin: authority.origin(),
            profile_id: authority.profile_id().to_string(),
            attendance: authority.attendance(),
            action_kind,
            target_descriptor,
            decision,
            policy_rule,
            policy_revision: sanitize_opaque_id(&rev, "v1"),
            reason,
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
    pub fn target_descriptor(&self) -> TargetDescriptor {
        self.target_descriptor
    }
    pub fn decision(&self) -> DecisionOutcome {
        self.decision
    }
    pub fn policy_rule(&self) -> PolicyRule {
        self.policy_rule
    }
    pub fn policy_revision(&self) -> &str {
        &self.policy_revision
    }
    pub fn reason(&self) -> DecisionReason {
        self.reason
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
    use crate::authority::{ApprovalPolicy, NetworkPolicy};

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
    fn decision_event_uses_closed_descriptors_and_rejects_raw_text_in_json() {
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
            "sk-live-UPPERCASE-SECRET",
            ActionKind::ShipCode,
            TargetDescriptor::ShipCodeGitPush,
            DecisionOutcome::Denied,
            PolicyRule::UnattendedShipCode,
            "v1",
            DecisionReason::InteractiveApprovalRequired,
        )
        .is_err());

        let ok = AuthorityDecision::try_from_authority(
            &auth,
            "req-1",
            ActionKind::ShipCode,
            TargetDescriptor::ShipCodeGitPush,
            DecisionOutcome::Denied,
            PolicyRule::UnattendedShipCode,
            "v1",
            DecisionReason::InteractiveApprovalRequired,
        )
        .expect("valid closed decision");
        let encoded = serde_json::to_string(&ok).expect("serialize");
        let decoded: AuthorityDecision = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, ok);
        assert!(NoopDecisionSink.record(&decoded).is_ok());

        let bad_descriptor = encoded.replace("ship_code_git_push", "git push origin main");
        assert!(serde_json::from_str::<AuthorityDecision>(&bad_descriptor).is_err());
    }
}
