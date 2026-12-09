//! Coverage tests closing all V1-1B approval, authority_guards and terminal branches.

use std::sync::Arc;

use hermes_core::authority::{
    ApprovalPolicy, AuthorityDecision, AuthorityDecisionSink, ExecutionAttendance,
    ExecutionAuthority, ExecutionOrigin, NetworkPolicy, PrincipalId, PrincipalKind, ProfileId,
};
use hermes_tools::approval::{
    check_all_command_guards_with_authority, resolve_authority_from_env, ApprovalChoice,
    ApprovalDecision, ApprovalManager, ApprovalPrompt, CommandGuardContext,
};

struct FailingSink;

impl AuthorityDecisionSink for FailingSink {
    fn record(&self, _decision: &AuthorityDecision) -> Result<(), String> {
        Err("simulated sink failure".to_string())
    }
}

fn unattended_authority() -> ExecutionAuthority {
    ExecutionAuthority::new(
        ExecutionOrigin::Webhook,
        PrincipalId::opaque(PrincipalKind::Webhook, "hook-1"),
        ProfileId::default_profile(),
        ExecutionAttendance::Unattended,
        ApprovalPolicy::Strict,
        NetworkPolicy::Restricted,
    )
}

fn interactive_yolo_authority() -> ExecutionAuthority {
    ExecutionAuthority::new(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(PrincipalKind::Cli, "cli-1"),
        ProfileId::default_profile(),
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Yolo,
        NetworkPolicy::Full,
    )
}

fn interactive_strict_authority() -> ExecutionAuthority {
    ExecutionAuthority::new(
        ExecutionOrigin::Cli,
        PrincipalId::opaque(PrincipalKind::Cli, "cli-2"),
        ProfileId::default_profile(),
        ExecutionAttendance::Interactive,
        ApprovalPolicy::Strict,
        NetworkPolicy::Full,
    )
}

#[test]
fn approval_guard_covers_env_resolution_and_failing_audit_sinks() {
    let prev = std::env::var_os("HERMES_WEBHOOK_SESSION");
    std::env::set_var("HERMES_WEBHOOK_SESSION", "1");
    let auth = resolve_authority_from_env(false, false);
    assert_eq!(auth.origin(), ExecutionOrigin::Webhook);
    let env_ctx = CommandGuardContext::from_env();
    assert!(env_ctx.authority.is_some());
    match prev {
        Some(v) => std::env::set_var("HERMES_WEBHOOK_SESSION", v),
        None => std::env::remove_var("HERMES_WEBHOOK_SESSION"),
    }

    let sink: Arc<dyn AuthorityDecisionSink> = Arc::new(FailingSink);

    // 1. ApprovalManager without explicit authority + configured sink fails closed (line 1478).
    let mgr_no_auth = ApprovalManager::new().with_decision_sink(Arc::clone(&sink));
    assert_eq!(
        mgr_no_auth.check_approval_with_context("echo hi", "local", false, false),
        ApprovalDecision::Denied
    );

    // 2. Interactive strict authority hitting Windows floor returns RequiresConfirmation (line 1597).
    let strict = interactive_strict_authority();
    let mgr = ApprovalManager::new();
    assert_eq!(
        mgr.check_approval_with_authority(
            "powershell -EncodedCommand ZQBjAGgAbwA=",
            "local",
            false,
            false,
            &strict
        ),
        ApprovalDecision::RequiresConfirmation
    );

    // 3. check_all_command_guards_with_authority YOLO bypass with failing sink -> audit_sink_unavailable (lines 1154-1167).
    let yolo_ctx = CommandGuardContext {
        interactive: true,
        yolo_mode: true,
        authority: Some(interactive_yolo_authority()),
        ..CommandGuardContext::default()
    };
    let yolo_res = check_all_command_guards_with_authority(
        "rm -rf /tmp/v11b-cov-test",
        "local",
        yolo_ctx,
        None,
        Some(sink.as_ref()),
    )
    .unwrap();
    assert_eq!(
        yolo_res.pattern_key.as_deref(),
        Some("audit_sink_unavailable")
    );

    // 4. check_all_command_guards_with_authority interactive prompt approval with failing sink (lines 1321-1325).
    let prompt_ctx = CommandGuardContext {
        interactive: true,
        authority: Some(interactive_strict_authority()),
        ..CommandGuardContext::default()
    };
    let mut approve_once = |_p: ApprovalPrompt| ApprovalChoice::Once;
    let prompt_res = check_all_command_guards_with_authority(
        "rm -rf /tmp/v11b-cov-prompt",
        "local",
        prompt_ctx,
        Some(&mut approve_once),
        Some(sink.as_ref()),
    )
    .unwrap();
    assert_eq!(
        prompt_res.pattern_key.as_deref(),
        Some("audit_sink_unavailable")
    );

    // 5. Missing authority with configured sink hits record_protected_approval error (mod.rs:425).
    let no_auth_ctx = CommandGuardContext {
        interactive: true,
        authority: None,
        ..CommandGuardContext::default()
    };
    let mut approve_once_2 = |_p: ApprovalPrompt| ApprovalChoice::Once;
    let no_auth_res = check_all_command_guards_with_authority(
        "rm -rf /tmp/v11b-cov-no-auth",
        "local",
        no_auth_ctx,
        Some(&mut approve_once_2),
        Some(sink.as_ref()),
    )
    .unwrap();
    assert_eq!(
        no_auth_res.pattern_key.as_deref(),
        Some("audit_sink_unavailable")
    );
}

#[test]
fn unattended_ship_code_and_wrapper_parsing_cover_all_classifier_branches() {
    let mgr = ApprovalManager::new();
    let auth = unattended_authority();

    let denied_commands = [
        // git flag-with-value before subcommand (classify.rs:17-18)
        "git -C /tmp/repo push origin main",
        // gh api write variants (classify.rs:64-98)
        "gh api repos/o/r/issues -f title=hi",
        "gh api repos/o/r/issues -F count=1",
        "gh api repos/o/r/issues -ftitle=hi",
        "gh api repos/o/r/issues -Fcount=1",
        "gh api repos/o/r/issues --field=title=hi",
        "gh api repos/o/r/issues --raw-field=title=hi",
        "gh api repos/o/r/issues --input=body.json",
        "gh api repos/o/r/issues -X POST",
        "gh api repos/o/r/issues --method DELETE",
        "gh api repos/o/r/issues --method=PATCH",
        "gh api repos/o/r/issues -XPUT",
        // curl/http write with -X POST (classify.rs:142-146)
        "curl -X POST https://api.github.com/repos/o/r/pulls",
        // Windows shutdown floor (classify.rs:238-241)
        "shutdown /s /t 0",
        "shutdown -r now",
        // Escaped quote inside double quotes + wrapper flags (mod.rs:88, 131-188)
        r#"echo "a\"b" && env -- git push origin main"#,
        "sudo -u",
        "env -u",
        "env -u FOO git push origin main",
        "env -i git push origin main",
        "command -p git push origin main",
        "nohup -z git push origin main",
        "nohup git push origin main",
        // Wrapper depth exceeded (mod.rs:205-206)
        "env env env env env env env env env env git push",
        // Shell/cmd/pwsh uncertain & multi-arg forms (mod.rs:234-268)
        "sh -c",
        "cmd /c",
        r#"cmd /c "git push""#,
        "cmd /q",
        "pwsh -c",
        "pwsh -c git push",
        "pwsh -File deploy.ps1",
        // Nested sh -c depth exceeded (mod.rs:275-276)
        "sh -c 'sh -c \"sh -c \\\"sh -c a\\\"\"'",
        // Heredoc edge cases (classify.rs:326-395, 427-452)
        "cat <<EOF <<EOF2\nhi\nEOF",
        "cat <<'EOF\nhi\nEOF",
        "cat <<123!\nhi",
        "cat <<EOF extra\nhi\nEOF",
        "FOO=1 sudo -u root cat <<-EOF\n\thello\n\tEOF",
        "echo 'single quoted' && cat <<-EOF\n\tline\n\tEOF",
    ];

    for cmd in denied_commands {
        let decision = mgr.check_approval_with_authority(cmd, "local", false, false, &auth);
        assert_ne!(
            decision,
            ApprovalDecision::Approved,
            "expected non-Approved for unattended command: {cmd}"
        );
    }

    // Benign git with flag-with-arg and no subcommand (classify.rs:22) + gh api GET (classify.rs:26)
    assert_eq!(
        mgr.check_approval_with_authority("git -C /tmp/repo", "local", false, false, &auth),
        ApprovalDecision::Approved
    );
    assert_eq!(
        mgr.check_approval_with_authority(
            "gh api repos/o/r/issues -X GET",
            "local",
            false,
            false,
            &auth
        ),
        ApprovalDecision::Approved
    );
}
