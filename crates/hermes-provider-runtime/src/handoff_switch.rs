//! Provider-switch and context-exhaustion handoff orchestration (`T3C-2`).
//!
//! Coordinates destination capability checks, cloud-escalation enforcement,
//! explicit cross-provider disclosure consent, active-tool-boundary checks,
//! bounded context-exhaustion retries and deterministic handoff construction
//! without resetting session authority or spending budgets.

use std::fmt;

use hermes_agent::handoff::{
    build_handoff, AttachmentBudgetSpec, AttachmentKind, HandoffBudgetInput, HandoffError,
    HandoffPlan, HandoffRequest, HistoryEntry,
};
use hermes_core::authority::ExecutionAuthority;

use crate::{normalize_runtime_provider_name, validate_cloud_escalation, CloudEscalationPolicy};

/// Maximum automatic context-exhaustion reconstruction attempts before failing.
pub const MAX_CONTEXT_EXHAUSTION_RETRIES: u8 = 1;

/// Reason a portable handoff is being prepared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffTrigger {
    /// Operator-initiated provider or model switch.
    ProviderOrModelSwitch {
        /// Must be `true` when the normalized destination provider differs from the source.
        explicit_cross_provider_consent: bool,
    },
    /// Automatic single-shot recovery after destination context exhaustion.
    ContextExhaustion {
        /// Number of reconstruction attempts already performed for this turn.
        prior_attempts: u8,
    },
}

/// Destination model/provider capabilities resolved by the provider runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestinationCapabilities {
    pub provider: String,
    pub model: String,
    pub base_url: Option<String>,
    pub context_window_tokens: u64,
    pub reserved_output_tokens: u64,
    pub safety_margin_tokens: u64,
    pub supports_images: bool,
    pub supports_other_attachments: bool,
}

/// Immutable session invariants carried across every handoff without reset.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInvariants {
    pub session_id: String,
    pub session_generation: u64,
    pub source_provider: String,
    pub active_tool_calls: usize,
    pub authority: ExecutionAuthority,
    pub spent_usd: f64,
    pub max_spend_usd: Option<f64>,
}

/// Input to [`prepare_provider_handoff`].
#[derive(Debug, Clone)]
pub struct ProviderHandoffInput<'a> {
    pub trigger: HandoffTrigger,
    pub session: &'a SessionInvariants,
    pub destination: &'a DestinationCapabilities,
    pub cloud_policy: CloudEscalationPolicy,
    pub handoff_cap_tokens: u64,
    pub system_overhead_tokens: u64,
    pub original_objective: &'a str,
    pub new_user_prompt: &'a str,
    pub attachments: &'a [AttachmentBudgetSpec],
    pub history: &'a [HistoryEntry],
}

/// Verified handoff output preserving session authority and spend state.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedProviderHandoff {
    pub plan: HandoffPlan,
    pub authority: ExecutionAuthority,
    pub spent_usd: f64,
    pub max_spend_usd: Option<f64>,
    pub session_generation: u64,
    pub target_provider: String,
    pub target_model: String,
    pub cross_provider: bool,
}

/// Explicit failure reasons when preparing a provider or exhaustion handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffSwitchError {
    ActiveToolExecutionInProgress {
        active_tool_calls: usize,
    },
    ExhaustionRetryLimitReached {
        prior_attempts: u8,
    },
    CrossProviderConsentRequired {
        from: String,
        to: String,
    },
    CloudEscalationBlocked {
        reason: String,
    },
    UnsupportedAttachment {
        provider: String,
        model: String,
        kind: &'static str,
    },
    Handoff(HandoffError),
}

impl fmt::Display for HandoffSwitchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ActiveToolExecutionInProgress { active_tool_calls } => write!(
                f,
                "cannot switch provider or rebuild handoff while {active_tool_calls} tool call(s) are still active"
            ),
            Self::ExhaustionRetryLimitReached { prior_attempts } => write!(
                f,
                "context-exhaustion handoff retry limit reached ({prior_attempts} prior attempt(s)); manual intervention required"
            ),
            Self::CrossProviderConsentRequired { from, to } => write!(
                f,
                "switching from provider '{from}' to '{to}' requires explicit cross-provider disclosure consent"
            ),
            Self::CloudEscalationBlocked { reason } => write!(f, "{reason}"),
            Self::UnsupportedAttachment {
                provider,
                model,
                kind,
            } => write!(
                f,
                "destination '{provider}/{model}' does not support {kind} attachments in this turn"
            ),
            Self::Handoff(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for HandoffSwitchError {}

impl From<HandoffError> for HandoffSwitchError {
    fn from(value: HandoffError) -> Self {
        Self::Handoff(value)
    }
}

/// Validates switch boundaries, cloud-escalation policy, attachment support and
/// builds a deterministic portable handoff without resetting authority or spend.
pub fn prepare_provider_handoff(
    input: &ProviderHandoffInput<'_>,
) -> Result<PreparedProviderHandoff, HandoffSwitchError> {
    if input.session.active_tool_calls > 0 {
        return Err(HandoffSwitchError::ActiveToolExecutionInProgress {
            active_tool_calls: input.session.active_tool_calls,
        });
    }

    let src_norm = normalize_runtime_provider_name(&input.session.source_provider);
    let dst_norm = normalize_runtime_provider_name(&input.destination.provider);
    let cross_provider = src_norm != dst_norm;

    match input.trigger {
        HandoffTrigger::ContextExhaustion { prior_attempts } => {
            if prior_attempts >= MAX_CONTEXT_EXHAUSTION_RETRIES {
                return Err(HandoffSwitchError::ExhaustionRetryLimitReached { prior_attempts });
            }
            if cross_provider {
                return Err(HandoffSwitchError::CrossProviderConsentRequired {
                    from: src_norm,
                    to: dst_norm,
                });
            }
        }
        HandoffTrigger::ProviderOrModelSwitch {
            explicit_cross_provider_consent,
        } => {
            if cross_provider && !explicit_cross_provider_consent {
                return Err(HandoffSwitchError::CrossProviderConsentRequired {
                    from: src_norm,
                    to: dst_norm,
                });
            }
        }
    }

    validate_cloud_escalation(
        input.cloud_policy,
        &input.destination.provider,
        &dst_norm,
        input.destination.base_url.as_deref(),
    )
    .map_err(|reason| HandoffSwitchError::CloudEscalationBlocked { reason })?;

    for att in input.attachments {
        match att.kind {
            AttachmentKind::Image if !input.destination.supports_images => {
                return Err(HandoffSwitchError::UnsupportedAttachment {
                    provider: input.destination.provider.clone(),
                    model: input.destination.model.clone(),
                    kind: "image",
                });
            }
            AttachmentKind::Other if !input.destination.supports_other_attachments => {
                return Err(HandoffSwitchError::UnsupportedAttachment {
                    provider: input.destination.provider.clone(),
                    model: input.destination.model.clone(),
                    kind: "other",
                });
            }
            _ => {}
        }
    }

    let request = HandoffRequest {
        session_id: input.session.session_id.clone(),
        original_objective: input.original_objective.to_string(),
        new_user_prompt: input.new_user_prompt.to_string(),
        current_attachments: input.attachments.to_vec(),
        history: input.history.to_vec(),
        budget: HandoffBudgetInput {
            handoff_cap: input.handoff_cap_tokens,
            destination_context_window: input.destination.context_window_tokens,
            system_overhead_tokens: input.system_overhead_tokens,
            new_prompt_tokens: 0,
            reserved_output_tokens: input.destination.reserved_output_tokens,
            safety_margin_tokens: input.destination.safety_margin_tokens,
        },
    };
    let plan = build_handoff(&request)?;

    Ok(PreparedProviderHandoff {
        plan,
        authority: input.session.authority.clone(),
        spent_usd: input.session.spent_usd,
        max_spend_usd: input.session.max_spend_usd,
        session_generation: input.session.session_generation,
        target_provider: dst_norm,
        target_model: input.destination.model.clone(),
        cross_provider,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::authority::{
        ApprovalPolicy, ExecutionAttendance, ExecutionOrigin, NetworkPolicy, PermissionEnvelope,
        PermissionMode, PrincipalId, PrincipalKind, ProfileId,
    };

    fn base_session() -> SessionInvariants {
        let authority = ExecutionAuthority::try_new_with_permissions(
            ExecutionOrigin::Cli,
            PrincipalId::opaque(PrincipalKind::Cli, "operator"),
            ProfileId::default_profile(),
            ExecutionAttendance::Interactive,
            ApprovalPolicy::Strict,
            NetworkPolicy::Full,
            PermissionEnvelope::from_mode(PermissionMode::AutoAcceptEdits),
        )
        .expect("authority");
        SessionInvariants {
            session_id: "sess-1".into(),
            session_generation: 3,
            source_provider: "anthropic".into(),
            active_tool_calls: 0,
            authority,
            spent_usd: 1.25,
            max_spend_usd: Some(5.0),
        }
    }

    fn base_dest(provider: &str, base_url: Option<&str>) -> DestinationCapabilities {
        DestinationCapabilities {
            provider: provider.into(),
            model: "test-model".into(),
            base_url: base_url.map(str::to_string),
            context_window_tokens: 32_768,
            reserved_output_tokens: 4_096,
            safety_margin_tokens: 1_024,
            supports_images: true,
            supports_other_attachments: true,
        }
    }

    fn base_history() -> Vec<HistoryEntry> {
        vec![HistoryEntry::UserMessage {
            text: "Summarize auth flow".into(),
        }]
    }

    #[test]
    fn enforces_active_tools_consent_cloud_policy_retries_and_attachments() {
        let mut sess = base_session();
        let hist = base_history();
        let dest_openai = base_dest("openai", None);

        // Active tool call blocks switch.
        sess.active_tool_calls = 1;
        let err = prepare_provider_handoff(&ProviderHandoffInput {
            trigger: HandoffTrigger::ProviderOrModelSwitch {
                explicit_cross_provider_consent: true,
            },
            session: &sess,
            destination: &dest_openai,
            cloud_policy: CloudEscalationPolicy::Allow,
            handoff_cap_tokens: 16_384,
            system_overhead_tokens: 1_024,
            original_objective: "Ship T3C",
            new_user_prompt: "Continue",
            attachments: &[],
            history: &hist,
        })
        .expect_err("active tool must block");
        assert_eq!(
            err,
            HandoffSwitchError::ActiveToolExecutionInProgress {
                active_tool_calls: 1
            }
        );

        // Cross-provider without consent rejected.
        sess.active_tool_calls = 0;
        let err = prepare_provider_handoff(&ProviderHandoffInput {
            trigger: HandoffTrigger::ProviderOrModelSwitch {
                explicit_cross_provider_consent: false,
            },
            session: &sess,
            destination: &dest_openai,
            cloud_policy: CloudEscalationPolicy::Allow,
            handoff_cap_tokens: 16_384,
            system_overhead_tokens: 1_024,
            original_objective: "Ship T3C",
            new_user_prompt: "Continue",
            attachments: &[],
            history: &hist,
        })
        .expect_err("missing consent must fail");
        assert!(matches!(
            err,
            HandoffSwitchError::CrossProviderConsentRequired { .. }
        ));

        // Context exhaustion cannot silently switch providers or exceed retry cap.
        assert!(matches!(
            prepare_provider_handoff(&ProviderHandoffInput {
                trigger: HandoffTrigger::ContextExhaustion { prior_attempts: 0 },
                session: &sess,
                destination: &dest_openai,
                cloud_policy: CloudEscalationPolicy::Allow,
                handoff_cap_tokens: 16_384,
                system_overhead_tokens: 1_024,
                original_objective: "Ship T3C",
                new_user_prompt: "Continue",
                attachments: &[],
                history: &hist,
            }),
            Err(HandoffSwitchError::CrossProviderConsentRequired { .. })
        ));
        assert_eq!(
            prepare_provider_handoff(&ProviderHandoffInput {
                trigger: HandoffTrigger::ContextExhaustion { prior_attempts: 1 },
                session: &sess,
                destination: &base_dest("anthropic", None),
                cloud_policy: CloudEscalationPolicy::Allow,
                handoff_cap_tokens: 16_384,
                system_overhead_tokens: 1_024,
                original_objective: "Ship T3C",
                new_user_prompt: "Continue",
                attachments: &[],
                history: &hist,
            }),
            Err(HandoffSwitchError::ExhaustionRetryLimitReached { prior_attempts: 1 })
        );

        // Cloud escalation blocked under Never.
        assert!(matches!(
            prepare_provider_handoff(&ProviderHandoffInput {
                trigger: HandoffTrigger::ProviderOrModelSwitch {
                    explicit_cross_provider_consent: true,
                },
                session: &sess,
                destination: &dest_openai,
                cloud_policy: CloudEscalationPolicy::Never,
                handoff_cap_tokens: 16_384,
                system_overhead_tokens: 1_024,
                original_objective: "Ship T3C",
                new_user_prompt: "Continue",
                attachments: &[],
                history: &hist,
            }),
            Err(HandoffSwitchError::CloudEscalationBlocked { .. })
        ));

        // Unsupported image or other attachment fails explicitly.
        let mut no_img = base_dest("anthropic", None);
        no_img.supports_images = false;
        let img = [AttachmentBudgetSpec {
            kind: AttachmentKind::Image,
            provider_tokens: Some(512),
            supported_by_destination: true,
        }];
        assert!(matches!(
            prepare_provider_handoff(&ProviderHandoffInput {
                trigger: HandoffTrigger::ContextExhaustion { prior_attempts: 0 },
                session: &sess,
                destination: &no_img,
                cloud_policy: CloudEscalationPolicy::Allow,
                handoff_cap_tokens: 16_384,
                system_overhead_tokens: 1_024,
                original_objective: "Ship T3C",
                new_user_prompt: "Continue",
                attachments: &img,
                history: &hist,
            }),
            Err(HandoffSwitchError::UnsupportedAttachment { kind: "image", .. })
        ));

        let mut no_other = base_dest("anthropic", None);
        no_other.supports_other_attachments = false;
        let other = [AttachmentBudgetSpec {
            kind: AttachmentKind::Other,
            provider_tokens: Some(256),
            supported_by_destination: true,
        }];
        assert!(matches!(
            prepare_provider_handoff(&ProviderHandoffInput {
                trigger: HandoffTrigger::ContextExhaustion { prior_attempts: 0 },
                session: &sess,
                destination: &no_other,
                cloud_policy: CloudEscalationPolicy::Allow,
                handoff_cap_tokens: 16_384,
                system_overhead_tokens: 1_024,
                original_objective: "Ship T3C",
                new_user_prompt: "Continue",
                attachments: &other,
                history: &hist,
            }),
            Err(HandoffSwitchError::UnsupportedAttachment { kind: "other", .. })
        ));
    }

    #[test]
    fn preserves_authority_and_spend_across_consented_switch_and_exhaustion() {
        let sess = base_session();
        let hist = base_history();
        let att = [AttachmentBudgetSpec {
            kind: AttachmentKind::Image,
            provider_tokens: Some(512),
            supported_by_destination: true,
        }];
        let out = prepare_provider_handoff(&ProviderHandoffInput {
            trigger: HandoffTrigger::ProviderOrModelSwitch {
                explicit_cross_provider_consent: true,
            },
            session: &sess,
            destination: &base_dest("openai", None),
            cloud_policy: CloudEscalationPolicy::Allow,
            handoff_cap_tokens: 16_384,
            system_overhead_tokens: 1_024,
            original_objective: "Ship T3C",
            new_user_prompt: "Continue on new model",
            attachments: &att,
            history: &hist,
        })
        .expect("consented switch succeeds");

        assert!(out.cross_provider);
        assert_eq!(out.target_provider, "openai");
        assert_eq!(out.authority, sess.authority);
        assert_eq!(out.spent_usd, 1.25);
        assert_eq!(out.max_spend_usd, Some(5.0));
        assert_eq!(out.session_generation, 3);
        assert!(!out.plan.selected_messages.is_empty());

        // Same-provider exhaustion recovery on attempt 0 succeeds.
        let same = prepare_provider_handoff(&ProviderHandoffInput {
            trigger: HandoffTrigger::ContextExhaustion { prior_attempts: 0 },
            session: &sess,
            destination: &base_dest("anthropic", None),
            cloud_policy: CloudEscalationPolicy::Allow,
            handoff_cap_tokens: 16_384,
            system_overhead_tokens: 1_024,
            original_objective: "Ship T3C",
            new_user_prompt: "Continue",
            attachments: &[],
            history: &hist,
        })
        .expect("same-provider exhaustion succeeds");
        assert!(!same.cross_provider);

        // Cover Display formatting for every error variant including From<HandoffError>.
        let tiny = DestinationCapabilities {
            context_window_tokens: 16,
            reserved_output_tokens: 16,
            safety_margin_tokens: 16,
            ..base_dest("anthropic", None)
        };
        let handoff_err = prepare_provider_handoff(&ProviderHandoffInput {
            trigger: HandoffTrigger::ContextExhaustion { prior_attempts: 0 },
            session: &sess,
            destination: &tiny,
            cloud_policy: CloudEscalationPolicy::Allow,
            handoff_cap_tokens: 16_384,
            system_overhead_tokens: 1_024,
            original_objective: "Ship T3C",
            new_user_prompt: "Continue",
            attachments: &[],
            history: &hist,
        })
        .expect_err("tiny context window must surface HandoffError");
        let msgs = [
            HandoffSwitchError::ActiveToolExecutionInProgress {
                active_tool_calls: 2,
            }
            .to_string(),
            HandoffSwitchError::ExhaustionRetryLimitReached { prior_attempts: 1 }.to_string(),
            HandoffSwitchError::CrossProviderConsentRequired {
                from: "anthropic".into(),
                to: "openai".into(),
            }
            .to_string(),
            HandoffSwitchError::CloudEscalationBlocked {
                reason: "blocked".into(),
            }
            .to_string(),
            HandoffSwitchError::UnsupportedAttachment {
                provider: "anthropic".into(),
                model: "test-model".into(),
                kind: "image",
            }
            .to_string(),
            handoff_err.to_string(),
        ];
        assert!(msgs.iter().all(|m| !m.is_empty()));
    }
}
