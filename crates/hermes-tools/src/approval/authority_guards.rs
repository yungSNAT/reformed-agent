//! Unattended ship-code guard and Windows approval-floor pattern matchers (V1-1B).

use std::sync::LazyLock;

use hermes_core::authority::{
    ActionKind, AuthorityDecision, AuthorityDecisionSink, DecisionOutcome, ExecutionAuthority,
};
use regex::Regex;

use super::CommandGuardResult;

struct PatternRule {
    key: &'static str,
    description: &'static str,
    regex: Regex,
}

fn compile_rules(defs: &[(&'static str, &'static str, &str)]) -> Vec<PatternRule> {
    defs.iter()
        .map(|(key, desc, pat)| PatternRule {
            key,
            description: desc,
            regex: Regex::new(pat).expect("valid static security regex"),
        })
        .collect()
}

static SHIP_CODE_RULES: LazyLock<Vec<PatternRule>> = LazyLock::new(|| {
    compile_rules(&[
        (
            "ship_code:git_push_protected",
            "git push to protected/default branch or force/mirror/tag push",
            r"(?i)(?:^|[;&|\n])\s*git\b[^\n;|&]*\bpush\b(?:\s*$|\s+[^\n;|&]*(?:\b(?:main|master)\b|:main\b|:master\b|refs/heads/(?:main|master)\b|--force\b|-f\b|--mirror\b|--tags\b))",
        ),
        (
            "ship_code:gh_pr_merge",
            "GitHub PR merge via gh CLI",
            r"(?i)(?:^|[;&|\n])\s*gh\s+pr\s+merge\b",
        ),
        (
            "ship_code:gh_release_write",
            "GitHub release mutation via gh CLI",
            r"(?i)(?:^|[;&|\n])\s*gh\s+release\s+(?:create|edit|delete|upload)\b",
        ),
        (
            "ship_code:gh_api_write",
            "GitHub write API call via gh api",
            r"(?i)(?:^|[;&|\n])\s*gh\s+api\b[^\n;|&]*(?:(?:-X|--method)\s*(?:POST|PUT|PATCH|DELETE)\b|(?:-f|-F|--field|--raw-field|--input)\b)",
        ),
        (
            "ship_code:github_http_write",
            "direct HTTP write request to GitHub API",
            r"(?i)(?:curl|Invoke-RestMethod|irm|Invoke-WebRequest|iwr)\b[^\n;|&]*(?:(?:-X|--request|-Method)\s*(?:POST|PUT|PATCH|DELETE)\b|-d\b|--data\b)[^\n;|&]*api\.github\.com",
        ),
        (
            "ship_code:github_http_write_rev",
            "direct HTTP write request to GitHub API",
            r"(?i)(?:curl|Invoke-RestMethod|irm|Invoke-WebRequest|iwr)\b[^\n;|&]*api\.github\.com[^\n;|&]*(?:(?:-X|--request|-Method)\s*(?:POST|PUT|PATCH|DELETE)\b|-d\b|--data\b)",
        ),
        (
            "ship_code:package_publish",
            "package registry publish command (cargo/npm)",
            r"(?i)(?:^|[;&|\n])\s*(?:cargo|npm|pnpm|yarn)\s+publish\b",
        ),
    ])
});

static WINDOWS_FLOOR_RULES: LazyLock<Vec<PatternRule>> = LazyLock::new(|| {
    compile_rules(&[
        (
            "win_floor:disk_wipe",
            "Windows disk wipe or formatting command",
            r"(?i)(?:^|[;&|\n])\s*(?:diskpart\b|format(?:\.com)?\s+[a-z]:|clear-disk\b|initialize-disk\b)",
        ),
        (
            "win_floor:drive_root_delete",
            "Windows recursive deletion of drive or system root",
            r#"(?i)(?:^|[;&|\n])\s*(?:(?:rd|rmdir)\s+[^\n;|&]*/s[^\n;|&]*|del\s+[^\n;|&]*/[fs][^\n;|&]*|remove-item\s+[^\n;|&]*-recurse[^\n;|&]*)\s+["']?(?:[a-z]:\\(?:["'\s]|$)|\\(?:["'\s]|$)|%systemroot%|%windir%|\$env:systemroot|\$env:windir)"#,
        ),
        (
            "win_floor:system_shutdown",
            "Windows system shutdown or reboot command",
            r"(?i)(?:^|[;&|\n])\s*(?:shutdown(?:\.exe)?\s+[^\n;|&]*(?:/[sr]|-[sr])\b|stop-computer\b|restart-computer\b)",
        ),
        (
            "win_floor:fetch_then_run",
            "fetch-then-execute remote script pipeline",
            r"(?i)(?:iwr|irm|invoke-webrequest|invoke-restmethod)\b[^\n]*\|\s*(?:iex|invoke-expression)\b|(?:curl|wget)\b[^\n]*\|\s*(?:sh|bash|pwsh|powershell)\b",
        ),
        (
            "win_floor:encoded_powershell",
            "encoded PowerShell command execution",
            r"(?i)(?:^|[;&|\n])\s*(?:powershell|pwsh)(?:\.exe)?\b[^\n;|&]*\s-(?:e|ec|enc|encodedcommand)\s+\S+",
        ),
    ])
});

/// Detects ship-code commands (push to main/master, PR merges, releases, GitHub write APIs).
pub fn detect_ship_code_command(command: &str) -> Option<(&'static str, &'static str)> {
    SHIP_CODE_RULES
        .iter()
        .find(|rule| rule.regex.is_match(command))
        .map(|rule| (rule.key, rule.description))
}

/// Detects Windows destructive approval-floor patterns (disk wipes, drive-root deletes,
/// shutdowns, fetch-then-run, encoded PowerShell), including after heredoc terminators.
pub fn detect_windows_dangerous_command(command: &str) -> Option<(&'static str, &'static str)> {
    WINDOWS_FLOOR_RULES
        .iter()
        .find(|rule| rule.regex.is_match(command))
        .map(|rule| (rule.key, rule.description))
}

/// Evaluates V1-1B unattended authority guards before any `yolo_mode` / `approval_mode_off` bypass.
pub(super) fn evaluate_unattended_authority(
    command: &str,
    authority: Option<&ExecutionAuthority>,
    cron_session: bool,
    sink: Option<&dyn AuthorityDecisionSink>,
) -> Option<CommandGuardResult> {
    let unattended = authority.is_some_and(ExecutionAuthority::is_unattended) || cron_session;
    if !unattended {
        return None;
    }
    if let Some((rule_key, desc)) = detect_ship_code_command(command) {
        if let (Some(auth), Some(sink)) = (authority, sink) {
            let decision = AuthorityDecision::from_authority(
                auth,
                format!("cmd-{}", uuid::Uuid::new_v4()),
                ActionKind::ShipCode,
                rule_key,
                DecisionOutcome::Denied,
                "unattended_ship_code",
                "v1",
                "interactive_approval_required",
            );
            // Refusal stays refusal even if sink recording fails.
            let _ = sink.record(&decision);
        }
        return Some(CommandGuardResult::blocked(
            format!("BLOCKED: Unattended turn cannot execute ship-code action ({desc})."),
            Some(rule_key.to_string()),
            Some(desc.to_string()),
        ));
    }
    if let Some((rule_key, desc)) = detect_windows_dangerous_command(command) {
        if let (Some(auth), Some(sink)) = (authority, sink) {
            let decision = AuthorityDecision::from_authority(
                auth,
                format!("cmd-{}", uuid::Uuid::new_v4()),
                ActionKind::CommandExec,
                rule_key,
                DecisionOutcome::Denied,
                "unattended_windows_floor",
                "v1",
                "interactive_approval_required",
            );
            let _ = sink.record(&decision);
        }
        return Some(CommandGuardResult::blocked(
            format!(
                "BLOCKED: Unattended turn cannot execute Windows approval-floor command ({desc})."
            ),
            Some(rule_key.to_string()),
            Some(desc.to_string()),
        ));
    }
    None
}

/// Records an interactive command approval decision; fails closed if the sink returns `Err`.
pub(super) fn record_protected_approval(
    authority: Option<&ExecutionAuthority>,
    sink: Option<&dyn AuthorityDecisionSink>,
    target_descriptor: &str,
    policy_rule: &str,
    outcome: DecisionOutcome,
    reason: &str,
) -> Result<(), String> {
    let (Some(auth), Some(sink)) = (authority, sink) else {
        return Ok(());
    };
    let decision = AuthorityDecision::from_authority(
        auth,
        format!("cmd-{}", uuid::Uuid::new_v4()),
        ActionKind::CommandExec,
        target_descriptor,
        outcome,
        policy_rule,
        "v1",
        reason,
    );
    sink.record(&decision)
}
