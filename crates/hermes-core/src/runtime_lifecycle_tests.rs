use super::*;
use crate::authority::{
    ApprovalPolicy, ExecutionAttendance, ExecutionOrigin, NetworkPolicy, PrincipalId,
    PrincipalKind, ProfileId,
};

fn cron_authority() -> ExecutionAuthority {
    ExecutionAuthority::try_new(
        ExecutionOrigin::Cron,
        PrincipalId::opaque(PrincipalKind::Cron, "nightly-job"),
        ProfileId::default_profile(),
        ExecutionAttendance::Unattended,
        ApprovalPolicy::Strict,
        NetworkPolicy::LocalOnly,
    )
    .expect("cron authority")
}

#[test]
fn trusted_osc_formatting_validates_bounds_controls_secrets_and_paths() {
    let s = format_trusted_osc_7501(&TrustedOscEvent::Status {
        label: "ready".into(),
    })
    .expect("7501 status");
    assert_eq!(s, "\x1b]7501;status;ready\x1b\\");

    let p = format_trusted_osc_7577(&TrustedOscEvent::Progress {
        percent: 42,
        label: "indexing".into(),
    })
    .expect("7577 progress");
    assert_eq!(p, "\x1b]7577;progress;42;indexing\x1b\\");

    let t = format_trusted_osc_7501(&TrustedOscEvent::SessionTitle {
        title: "Session A".into(),
    })
    .expect("7501 title");
    assert_eq!(t, "\x1b]7501;title;Session A\x1b\\");

    assert_eq!(
        format_trusted_osc_7501(&TrustedOscEvent::Status {
            label: "   ".into()
        }),
        Err(OscError::EmptyPayload)
    );
    assert_eq!(
        format_trusted_osc_7501(&TrustedOscEvent::Progress {
            percent: 101,
            label: "bad".into()
        }),
        Err(OscError::InvalidPercent(101))
    );
    assert!(matches!(
        format_trusted_osc_7501(&TrustedOscEvent::Status {
            label: "x".repeat(MAX_OSC_PAYLOAD_BYTES + 1)
        }),
        Err(OscError::PayloadTooLarge { .. })
    ));
    assert!(matches!(
        format_trusted_osc_7501(&TrustedOscEvent::Status {
            label: "x".repeat(MAX_OSC_PAYLOAD_BYTES - 2)
        }),
        Err(OscError::PayloadTooLarge { .. })
    ));
    assert_eq!(
        format_trusted_osc_7501(&TrustedOscEvent::Status {
            label: "bad\x1b]0;pwn\x07".into()
        }),
        Err(OscError::ControlCharacter)
    );
    assert_eq!(
        format_trusted_osc_7501(&TrustedOscEvent::Status {
            label: "Bearer secret".into()
        }),
        Err(OscError::SecretMaterial)
    );
    assert_eq!(
        format_trusted_osc_7501(&TrustedOscEvent::Status {
            label: "https://user:pass@example.com/hook".into()
        }),
        Err(OscError::SecretMaterial)
    );
    assert_eq!(
        format_trusted_osc_7501(&TrustedOscEvent::Status {
            label: "https://example.com/ok".into()
        }),
        Ok("\x1b]7501;status;https://example.com/ok\x1b\\".into())
    );
    assert_eq!(
        format_trusted_osc_7501(&TrustedOscEvent::Status {
            label: r"C:\Users\secret".into()
        }),
        Err(OscError::LocalPathMaterial)
    );
}

#[test]
fn strip_untrusted_osc_removes_bel_st_and_unterminated_sequences() {
    let raw =
        "hello \x1b]7501;status;spoof\x07mid \x1b]7577;progress;99;fake\x1b\\ok \x1b]7501;dangling";
    assert_eq!(strip_untrusted_osc_sequences(raw), "hello mid ok ");
    assert_eq!(
        strip_untrusted_osc_sequences("plain utf8 ✓ text"),
        "plain utf8 ✓ text"
    );
}

#[test]
fn cron_run_policy_preserves_authority_and_handles_flags() {
    let auth = cron_authority();
    let keep = CronRunPolicy {
        no_wrap_response: false,
        fresh_thread_per_run: false,
    };
    let p1 = keep.plan_run("cron-daily", 1, &auth).expect("plan 1");
    assert_eq!(p1.session_id, "cron-daily");
    assert!(p1.wrap_response);
    assert_eq!(p1.authority, auth);

    let fresh = CronRunPolicy {
        no_wrap_response: true,
        fresh_thread_per_run: true,
    };
    let p2 = fresh.plan_run("cron-daily", 7, &auth).expect("plan 2");
    assert_eq!(p2.session_id, "cron-daily::run-7");
    assert!(!p2.wrap_response);
    assert_eq!(p2.authority, auth);

    assert!(fresh.plan_run("  ", 1, &auth).is_err());

    let cli_auth = ExecutionAuthority::try_new(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(PrincipalKind::Cli, "op"),
        ProfileId::default_profile(),
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::LocalOnly,
    )
    .expect("cli");
    assert!(fresh.plan_run("cron-daily", 1, &cli_auth).is_err());
}

#[test]
fn update_force_policy_alters_draining_only_and_enforces_safety_invariants() {
    let normal = UpdateDrainPolicy::from_force_flag(false);
    assert!(!normal.force_shutdown);
    assert!(normal.drain_active_sessions);
    assert_eq!(normal.grace_period_secs, 30);
    assert!(normal.verify_invariants().is_ok());

    let forced = UpdateDrainPolicy::from_force_flag(true);
    assert!(forced.force_shutdown);
    assert!(!forced.drain_active_sessions);
    assert_eq!(forced.grace_period_secs, 0);
    assert!(forced.verify_invariants().is_ok());

    let mut bad = forced;
    bad.require_signature_verification = false;
    assert!(bad.verify_invariants().is_err());

    let mut bad2 = forced;
    bad2.require_ownership_and_symlink_guards = false;
    assert!(bad2.verify_invariants().is_err());

    let mut bad3 = forced;
    bad3.preserve_state_database = false;
    assert!(bad3.verify_invariants().is_err());

    let mut bad4 = forced;
    bad4.require_rollback_snapshot = false;
    assert!(bad4.verify_invariants().is_err());
}
