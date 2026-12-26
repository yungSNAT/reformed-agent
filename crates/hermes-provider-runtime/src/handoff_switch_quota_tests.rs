use super::*;

#[test]
fn quota_exhaustion_enforces_consent_retries_cloud_and_pdf_gates() {
    let sess = base_session();
    let dest_openai = base_dest("openai", None);
    let no_consent = HandoffTrigger::QuotaExhaustion {
        prior_attempts: 0,
        explicit_cross_provider_consent: false,
    };
    assert!(matches!(
        prep(no_consent, &sess, &dest_openai, &[]),
        Err(HandoffSwitchError::CrossProviderConsentRequired { .. })
    ));
    assert!(prep(no_consent, &sess, &base_dest("anthropic", None), &[]).is_ok());

    for prior in [MAX_CONTEXT_EXHAUSTION_RETRIES, 2] {
        let over_limit = HandoffTrigger::QuotaExhaustion {
            prior_attempts: prior,
            explicit_cross_provider_consent: true,
        };
        assert_eq!(
            prep(over_limit, &sess, &dest_openai, &[]),
            Err(HandoffSwitchError::ExhaustionRetryLimitReached {
                prior_attempts: prior,
            })
        );
    }

    let consented = HandoffTrigger::QuotaExhaustion {
        prior_attempts: 0,
        explicit_cross_provider_consent: true,
    };
    let hist = base_history();
    let mut blocked = handoff_input(consented, &sess, &dest_openai, &[], &hist);
    blocked.cloud_policy = CloudEscalationPolicy::Never;
    assert!(matches!(
        prepare_provider_handoff(&blocked),
        Err(HandoffSwitchError::CloudEscalationBlocked { .. })
    ));
    let mut no_pdf = base_dest("openai", None);
    no_pdf.supports_pdf = false;
    assert!(matches!(
        prep(
            consented,
            &sess,
            &no_pdf,
            &[att(AttachmentKind::Other, 512)]
        ),
        Err(HandoffSwitchError::UnsupportedPdfAttachment { .. })
    ));
}

fn sample_quota_context() -> QuotaFallbackContext {
    QuotaFallbackContext {
        completed_tool_call_ids: vec!["call-1".into(), "call-2".into()],
        active_delegations: 2,
        retry_after_secs: Some(30),
    }
}

#[test]
fn quota_fallback_handoff_preserves_continuity_authority_and_generation() {
    let sess = base_session();
    let hist = base_history();
    let ctx = sample_quota_context();
    let non_quota = HandoffTrigger::ContextExhaustion { prior_attempts: 0 };
    let anth = base_dest("anthropic", None);
    let bad_in = handoff_input(non_quota, &sess, &anth, &[], &hist);
    assert!(matches!(
        prepare_quota_fallback_handoff(&bad_in, ctx.clone()),
        Err(HandoffSwitchError::ExecutionBoundaryChanged { .. })
    ));

    let trigger = HandoffTrigger::QuotaExhaustion {
        prior_attempts: 0,
        explicit_cross_provider_consent: true,
    };
    let dest = base_dest("openai", None);
    let good_in = handoff_input(trigger, &sess, &dest, &[], &hist);
    let prepared = prepare_quota_fallback_handoff(&good_in, ctx).expect("quota fallback prepares");
    let h = prepared.handoff();
    assert_eq!(
        (h.trigger(), h.cross_provider(), h.authority()),
        (trigger, true, &sess.authority)
    );
    assert_eq!((h.spent_usd(), h.max_spend_usd()), (1.25, Some(5.0)));
    assert_eq!(
        prepared.context().completed_tool_call_ids,
        ["call-1", "call-2"]
    );
    assert_eq!(
        (
            prepared.context().active_delegations,
            prepared.context().retry_after_secs
        ),
        (2, Some(30))
    );
}

#[test]
fn quota_fallback_handoff_enforces_retry_cap_and_counter_presence() {
    let sess = base_session();
    let hist = base_history();
    let trigger = HandoffTrigger::QuotaExhaustion {
        prior_attempts: 0,
        explicit_cross_provider_consent: true,
    };
    let dest = base_dest("openai", None);
    let good_in = handoff_input(trigger, &sess, &dest, &[], &hist);
    let prepared = prepare_quota_fallback_handoff(&good_in, sample_quota_context())
        .expect("quota fallback prepares");

    let mut live = base_session();
    assert!(matches!(
        prepared.apply_to_session(&mut live, None),
        Err(HandoffSwitchError::ExecutionBoundaryChanged { .. })
    ));
    let mut retries = 0u8;
    prepared
        .apply_to_session(&mut live, Some(&mut retries))
        .expect("quota commits");
    assert_eq!((retries, live.session_generation), (1, 4));
    assert_eq!(
        (live.source_provider.as_str(), &live.authority),
        ("openai", &sess.authority)
    );

    for prior in [MAX_CONTEXT_EXHAUSTION_RETRIES, 2] {
        let mut capped = base_session();
        let mut spent = prior;
        assert_eq!(
            prepared.apply_to_session(&mut capped, Some(&mut spent)),
            Err(HandoffSwitchError::ExhaustionRetryLimitReached {
                prior_attempts: prior
            })
        );
        assert_eq!(capped, base_session());
    }
}
