// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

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
        source_base_url: None,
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
        supports_pdf: true,
        supports_other_attachments: true,
    }
}

fn base_history() -> Vec<HistoryEntry> {
    vec![HistoryEntry::UserMessage {
        text: "Summarize auth flow".into(),
    }]
}

fn att(kind: AttachmentKind, tokens: u64) -> AttachmentBudgetSpec {
    AttachmentBudgetSpec {
        kind,
        provider_tokens: Some(tokens),
        supported_by_destination: true,
    }
}

fn handoff_input<'a>(
    trigger: HandoffTrigger,
    session: &'a SessionInvariants,
    destination: &'a DestinationCapabilities,
    attachments: &'a [AttachmentBudgetSpec],
    history: &'a [HistoryEntry],
) -> ProviderHandoffInput<'a> {
    ProviderHandoffInput {
        trigger,
        session,
        destination,
        cloud_policy: CloudEscalationPolicy::Allow,
        handoff_cap_tokens: 16_384,
        system_overhead_tokens: 1_024,
        original_objective: "Ship T3C",
        new_user_prompt: "Continue",
        attachments,
        history,
    }
}

fn prep(
    trigger: HandoffTrigger,
    session: &SessionInvariants,
    dest: &DestinationCapabilities,
    attachments: &[AttachmentBudgetSpec],
) -> Result<PreparedProviderHandoff, HandoffSwitchError> {
    let hist = base_history();
    prepare_provider_handoff(&handoff_input(trigger, session, dest, attachments, &hist))
}

#[test]
fn enforces_active_tools_consent_cloud_policy_and_retries() {
    let mut sess = base_session();
    let dest_openai = base_dest("openai", None);
    let consented = HandoffTrigger::ProviderOrModelSwitch {
        explicit_cross_provider_consent: true,
    };
    let unconsented = HandoffTrigger::ProviderOrModelSwitch {
        explicit_cross_provider_consent: false,
    };
    sess.active_tool_calls = 1;
    assert_eq!(
        prep(consented, &sess, &dest_openai, &[]),
        Err(HandoffSwitchError::ActiveToolExecutionInProgress {
            active_tool_calls: 1,
        })
    );
    sess.active_tool_calls = 0;
    assert!(matches!(
        prep(unconsented, &sess, &dest_openai, &[]),
        Err(HandoffSwitchError::CrossProviderConsentRequired { .. })
    ));
    let other_ep = base_dest("anthropic", Some("https://proxy.example.test/TenantA"));
    let ctx_0 = HandoffTrigger::ContextExhaustion { prior_attempts: 0 };
    assert_eq!(
        prep(ctx_0, &sess, &other_ep, &[]),
        Err(HandoffSwitchError::CrossProviderConsentRequired {
            from: "anthropic".into(),
            to: "anthropic@https://proxy.example.test/TenantA".into(),
        })
    );
    let mut sess_ep = base_session();
    sess_ep.source_base_url = Some("https://proxy.example.test/TenantA".into());
    let lower_ep = base_dest("anthropic", Some("https://proxy.example.test/tenanta"));
    assert_eq!(
        prep(unconsented, &sess_ep, &lower_ep, &[]),
        Err(HandoffSwitchError::CrossProviderConsentRequired {
            from: "anthropic@https://proxy.example.test/TenantA".into(),
            to: "anthropic@https://proxy.example.test/tenanta".into(),
        })
    );
    let ctx_1 = HandoffTrigger::ContextExhaustion { prior_attempts: 1 };
    assert_eq!(
        prep(ctx_1, &sess, &base_dest("anthropic", Some("  ")), &[]),
        Err(HandoffSwitchError::ExhaustionRetryLimitReached { prior_attempts: 1 })
    );
    let hist = base_history();
    let mut blocked = handoff_input(consented, &sess, &dest_openai, &[], &hist);
    blocked.cloud_policy = CloudEscalationPolicy::Never;
    assert!(matches!(
        prepare_provider_handoff(&blocked),
        Err(HandoffSwitchError::CloudEscalationBlocked { .. })
    ));
}

#[test]
fn enforces_attachment_and_pdf_capabilities_fail_closed() {
    let sess = base_session();
    let ctx_0 = HandoffTrigger::ContextExhaustion { prior_attempts: 0 };
    let img = [att(AttachmentKind::Image, 512)];
    let other = [att(AttachmentKind::Other, 256)];

    let mut no_img = base_dest("anthropic", None);
    no_img.supports_images = false;
    assert!(matches!(
        prep(ctx_0, &sess, &no_img, &img),
        Err(HandoffSwitchError::UnsupportedAttachment { kind: "image", .. })
    ));

    let mut no_other = base_dest("anthropic", None);
    no_other.supports_other_attachments = false;
    assert!(matches!(
        prep(ctx_0, &sess, &no_other, &other),
        Err(HandoffSwitchError::UnsupportedAttachment { kind: "other", .. })
    ));

    let mut no_pdf = base_dest("anthropic", None);
    no_pdf.supports_pdf = false;
    assert_eq!(
        prep(ctx_0, &sess, &no_pdf, &other),
        Err(HandoffSwitchError::UnsupportedPdfAttachment {
            provider: "anthropic".into(),
            model: "test-model".into(),
        })
    );
    assert!(prep(ctx_0, &sess, &no_pdf, &img).is_ok());
    assert!(prep(ctx_0, &sess, &base_dest("anthropic", None), &other).is_ok());
    assert!(matches!(
        prep(
            ctx_0,
            &sess,
            &no_img,
            &[
                att(AttachmentKind::Other, 256),
                att(AttachmentKind::Image, 512),
            ],
        ),
        Err(HandoffSwitchError::UnsupportedAttachment { kind: "image", .. })
    ));
    assert!(validate_pdf_support(&no_pdf, false).is_ok());
    assert!(matches!(
        validate_pdf_support(&no_pdf, true),
        Err(HandoffSwitchError::UnsupportedPdfAttachment { .. })
    ));
    assert!(validate_pdf_support(&base_dest("anthropic", None), true).is_ok());
    assert!(is_pdf_attachment(Some("application/pdf"), None));
    assert!(is_pdf_attachment(
        Some("APPLICATION/PDF; charset=utf-8"),
        None
    ));
    assert!(is_pdf_attachment(None, Some("docs/report.PDF")));
    assert!(!is_pdf_attachment(Some("text/plain"), Some("notes.txt")));
    assert!(!is_pdf_attachment(None, Some(".pdf")));
    assert!(!is_pdf_attachment(None, Some("docs/.pdf")));
    assert!(!is_pdf_attachment(None, Some("doc.pdf.bak")));
    assert!(!is_pdf_attachment(None, Some("caf\u{00e9}.pd")));
}

#[test]
fn preserves_authority_and_normalized_endpoint_on_switch() {
    let sess = base_session();
    let hist = base_history();
    let atts = [att(AttachmentKind::Image, 512)];
    let dest = base_dest("openai", Some("HTTPS://API.Example.Test/TenantA/"));
    let trigger = HandoffTrigger::ProviderOrModelSwitch {
        explicit_cross_provider_consent: true,
    };
    let mut input = handoff_input(trigger, &sess, &dest, &atts, &hist);
    input.new_user_prompt = "Continue on new model";
    let out = prepare_provider_handoff(&input).expect("consented switch succeeds");
    assert!(out.cross_provider());
    assert_eq!(out.target_provider(), "openai");
    assert_eq!(out.target_model(), "test-model");
    assert_eq!(out.session_id(), "sess-1");
    assert_eq!(out.trigger(), trigger);
    assert_eq!(
        out.target_base_url(),
        Some("https://api.example.test/TenantA/")
    );
    assert_eq!(out.authority(), &sess.authority);
    assert_eq!((out.spent_usd(), out.max_spend_usd()), (1.25, Some(5.0)));
    assert_eq!(out.session_generation(), 3);
    assert!(!out.plan().selected_messages.is_empty());
}

#[test]
fn enforces_context_exhaustion_retry_counter_on_commit() {
    let sess = base_session();
    let ctx_0 = HandoffTrigger::ContextExhaustion { prior_attempts: 0 };
    let same = prep(ctx_0, &sess, &base_dest("anthropic", None), &[])
        .expect("same-provider exhaustion succeeds");
    assert!(!same.cross_provider());

    let mut bypass = base_session();
    assert!(matches!(
        same.apply_to_session(&mut bypass, None),
        Err(HandoffSwitchError::ExecutionBoundaryChanged { .. })
    ));
    assert_eq!(bypass, base_session());

    let mut exh = base_session();
    let mut retries = 0u8;
    same.apply_to_session(&mut exh, Some(&mut retries))
        .expect("exhaustion applies");
    assert_eq!((retries, exh.session_generation), (1, 4));

    let mut capped = base_session();
    let mut max_r = 1u8;
    assert_eq!(
        same.apply_to_session(&mut capped, Some(&mut max_r)),
        Err(HandoffSwitchError::ExhaustionRetryLimitReached { prior_attempts: 1 })
    );
    assert_eq!(capped, base_session());
}

#[test]
fn enforces_switch_commit_and_active_tool_guard() {
    let sess = base_session();
    let dest = base_dest("openai", Some("HTTPS://API.Example.Test/TenantA/"));
    let trigger = HandoffTrigger::ProviderOrModelSwitch {
        explicit_cross_provider_consent: true,
    };
    let out = prep(trigger, &sess, &dest, &[]).expect("switch prepares");

    let mut live = base_session();
    out.apply_to_session(&mut live, None)
        .expect("switch applies");
    assert_eq!(live.source_provider, "openai");
    assert_eq!(
        live.source_base_url.as_deref(),
        Some("https://api.example.test/TenantA/")
    );
    assert_eq!(live.session_generation, 4);

    let mut with_counter = base_session();
    let mut available = 0u8;
    out.apply_to_session(&mut with_counter, Some(&mut available))
        .expect("keeps retries");
    assert_eq!((available, &with_counter), (0, &live));

    let mut capped = base_session();
    let mut spent = 1u8;
    assert_eq!(
        out.apply_to_session(&mut capped, Some(&mut spent)),
        Err(HandoffSwitchError::ExhaustionRetryLimitReached { prior_attempts: 1 })
    );

    let mut active = base_session();
    active.active_tool_calls = 1;
    assert_eq!(
        out.apply_to_session(&mut active, Some(&mut available)),
        Err(HandoffSwitchError::ActiveToolExecutionInProgress {
            active_tool_calls: 1,
        })
    );
    assert_eq!(active.session_generation, 3);
}

#[test]
fn rejects_boundary_drift_with_zero_mutation() {
    let dest = base_dest("openai", Some("HTTPS://API.Example.Test/TenantA/"));
    let trigger = HandoffTrigger::ProviderOrModelSwitch {
        explicit_cross_provider_consent: true,
    };
    let out = prep(trigger, &base_session(), &dest, &[]).expect("switch prepares");
    let mutations: [fn(&mut SessionInvariants); 7] = [
        |s| s.session_generation = 4,
        |s| s.spent_usd = 2.0,
        |s| s.session_id = "other-session".into(),
        |s| s.source_provider = "openai".into(),
        |s| s.source_base_url = Some("https://other.example.test/v1".into()),
        |s| s.max_spend_usd = Some(999.0),
        |s| {
            s.authority = ExecutionAuthority::try_new_with_permissions(
                ExecutionOrigin::Cli,
                PrincipalId::opaque(PrincipalKind::Cli, "other-op"),
                ProfileId::default_profile(),
                ExecutionAttendance::Interactive,
                ApprovalPolicy::Strict,
                NetworkPolicy::Full,
                PermissionEnvelope::from_mode(PermissionMode::Supervised),
            )
            .expect("other authority");
        },
    ];
    for mutate in mutations {
        let mut s = base_session();
        mutate(&mut s);
        let before = s.clone();
        let mut r = 0u8;
        assert!(matches!(
            out.apply_to_session(&mut s, Some(&mut r)),
            Err(HandoffSwitchError::ExecutionBoundaryChanged { .. })
        ));
        assert_eq!((s, r), (before, 0));
    }
}

#[test]
fn rejects_generation_overflow_and_execution_boundary_drift() {
    let ctx_0 = HandoffTrigger::ContextExhaustion { prior_attempts: 0 };
    let mut max_sess = base_session();
    max_sess.session_generation = u64::MAX;
    let max_h =
        prep(ctx_0, &max_sess, &base_dest("anthropic", None), &[]).expect("prepare at u64::MAX");
    let before = max_sess.clone();
    let mut retries = 0u8;
    assert!(matches!(
        max_h.apply_to_session(&mut max_sess, Some(&mut retries)),
        Err(HandoffSwitchError::ExecutionBoundaryChanged { .. })
    ));
    assert_eq!((max_sess, retries), (before, 0));
    assert!(max_h.validate_execution_boundary(u64::MAX, 0, 1.25).is_ok());
    assert!(matches!(
        max_h.validate_execution_boundary(u64::MAX, 1, 1.25),
        Err(HandoffSwitchError::ActiveToolExecutionInProgress {
            active_tool_calls: 1,
        })
    ));
    assert!(matches!(
        max_h.validate_execution_boundary(0, 0, 1.25),
        Err(HandoffSwitchError::ExecutionBoundaryChanged { .. })
    ));
    assert!(matches!(
        max_h.validate_execution_boundary(u64::MAX, 0, 2.0),
        Err(HandoffSwitchError::ExecutionBoundaryChanged { .. })
    ));
}

#[test]
fn rejects_malformed_and_userinfo_endpoints() {
    for bad_url in [
        "https://TenantA@proxy.example.test/v1",
        "https://@proxy.example.test/v1",
        "https://\t/@proxy.example.test/v1",
        "\thttps://proxy.example.test/v1",
        "\n",
        "https:///user@proxy.example.test/v1",
        "https:///proxy.example.test/v1",
        "https:\\\\proxy.example.test/v1",
        "https:a\u{00e9}xample.test",
        "https:a",
        "ftp://proxy.example.test/v1",
        "bare-endpoint",
    ] {
        assert!(matches!(
            normalize_endpoint(Some(bad_url)),
            Err(HandoffSwitchError::CloudEscalationBlocked { .. })
        ));
    }
}

#[test]
fn validates_prompt_budget_overflow_and_error_display() {
    let sess = base_session();
    let hist = base_history();
    let huge_prompt = "token ".repeat(4_000);
    let tight_ctx = DestinationCapabilities {
        context_window_tokens: 6_000,
        reserved_output_tokens: 1_000,
        safety_margin_tokens: 500,
        ..base_dest("anthropic", None)
    };
    let ctx_0 = HandoffTrigger::ContextExhaustion { prior_attempts: 0 };
    let mut big = handoff_input(ctx_0, &sess, &tight_ctx, &[], &hist);
    big.system_overhead_tokens = 1_000;
    big.new_user_prompt = &huge_prompt;
    let prompt_err = prepare_provider_handoff(&big).expect_err("large prompt overflows");
    assert!(matches!(
        prompt_err,
        HandoffSwitchError::Handoff(HandoffError::MandatoryContentExceedsContext { .. })
    ));
    let errors = [
        HandoffSwitchError::ActiveToolExecutionInProgress {
            active_tool_calls: 2,
        },
        HandoffSwitchError::ExecutionBoundaryChanged {
            reason: "drifted".into(),
        },
        HandoffSwitchError::ExhaustionRetryLimitReached { prior_attempts: 1 },
        HandoffSwitchError::CrossProviderConsentRequired {
            from: "anthropic".into(),
            to: "openai".into(),
        },
        HandoffSwitchError::CloudEscalationBlocked {
            reason: "blocked".into(),
        },
        HandoffSwitchError::UnsupportedAttachment {
            provider: "anthropic".into(),
            model: "test-model".into(),
            kind: "image",
        },
        HandoffSwitchError::UnsupportedPdfAttachment {
            provider: "anthropic".into(),
            model: "test-model".into(),
        },
        prompt_err,
    ];
    assert!(errors.iter().all(|err| !err.to_string().is_empty()));
}

#[path = "handoff_switch_quota_tests.rs"]
mod quota_tests;
