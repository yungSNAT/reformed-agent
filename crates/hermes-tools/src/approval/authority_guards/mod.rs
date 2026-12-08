//! Normalized command classification for unattended ship-code guards and the
//! Windows dangerous-command approval floor (V1-1B).

use hermes_core::authority::{
    ActionKind, AuthorityDecision, AuthorityDecisionSink, DecisionOutcome, DecisionReason,
    ExecutionAuthority, PolicyRule, TargetDescriptor,
};

use super::CommandGuardResult;

const MAX_WRAPPER_DEPTH: usize = 4;

pub(super) fn normalize_exe(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    let base = trimmed
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    for ext in [".exe", ".com", ".bat", ".cmd", ".ps1"] {
        if let Some(stem) = base.strip_suffix(ext) {
            return stem.to_string();
        }
    }
    base
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((k, _)) = tok.split_once('=') else {
        return false;
    };
    !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn split_segments(command: &str) -> Result<Vec<String>, &'static str> {
    let mut segments = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => {
                quote = None;
                cur.push(c);
            }
            Some(_) => cur.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                cur.push(c);
            }
            None if matches!(c, ';' | '\n' | '\r' | '|' | '&') => {
                if !cur.trim().is_empty() {
                    segments.push(cur.trim().to_string());
                }
                cur.clear();
                if (c == '|' || c == '&') && chars.peek() == Some(&c) {
                    chars.next();
                }
            }
            None => cur.push(c),
        }
    }
    if quote.is_some() {
        return Err("unclosed quote in command");
    }
    if !cur.trim().is_empty() {
        segments.push(cur.trim().to_string());
    }
    Ok(segments)
}

pub(super) fn tokenize_segment(segment: &str) -> Result<Vec<String>, &'static str> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for c in segment.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c.is_whitespace() => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            None => cur.push(c),
        }
    }
    if quote.is_some() {
        return Err("unclosed quote in segment");
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    Ok(tokens)
}

/// Skips wrapper flags/options (like `sudo -u root -E` or `env -i FOO=1`) to reach the wrapped command.
fn strip_wrapper_prefix(exe: &str, tokens: &[String]) -> Option<String> {
    let mut i = 1;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "--" {
            i += 1;
            break;
        }
        if exe == "env" && is_env_assignment(tok) {
            i += 1;
            continue;
        }
        if exe == "sudo" && matches!(tok, "-u" | "-g" | "-C" | "-h" | "-p" | "-r" | "-t" | "-T") {
            i += 2;
            continue;
        }
        if exe == "env" && matches!(tok, "-u" | "-C" | "-S" | "--unset" | "--chdir") {
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    if i < tokens.len() {
        Some(tokens[i..].join(" "))
    } else {
        None
    }
}

struct ParsedCommandTree {
    invocations: Vec<Vec<String>>,
    raw_scripts: Vec<String>,
    uncertain: bool,
}

fn collect_command_tree(command: &str, depth: usize, tree: &mut ParsedCommandTree) {
    if depth > MAX_WRAPPER_DEPTH {
        tree.uncertain = true;
        return;
    }
    tree.raw_scripts.push(command.to_string());
    let Ok(segments) = split_segments(command) else {
        tree.uncertain = true;
        return;
    };
    for seg in segments {
        let Ok(mut tokens) = tokenize_segment(&seg) else {
            tree.uncertain = true;
            return;
        };
        while tokens.first().is_some_and(|t| is_env_assignment(t)) {
            tokens.remove(0);
        }
        if tokens.is_empty() {
            continue;
        }
        let exe = normalize_exe(&tokens[0]);
        if matches!(exe.as_str(), "env" | "sudo" | "nohup" | "time" | "command") {
            if let Some(rest) = strip_wrapper_prefix(&exe, &tokens) {
                collect_command_tree(&rest, depth + 1, tree);
            }
        } else if matches!(exe.as_str(), "sh" | "bash" | "zsh" | "dash" | "ash") {
            if let Some(pos) = tokens.iter().position(|t| {
                t == "-c"
                    || t == "-lc"
                    || t == "-ec"
                    || (t.starts_with('-') && !t.starts_with("--") && t.contains('c'))
            }) {
                if let Some(inner) = tokens.get(pos + 1) {
                    collect_command_tree(inner, depth + 1, tree);
                }
            }
        } else if exe == "cmd" {
            if let Some(pos) = tokens
                .iter()
                .position(|t| t.eq_ignore_ascii_case("/c") || t.eq_ignore_ascii_case("/k"))
            {
                let inner = tokens[pos + 1..].join(" ");
                if !inner.is_empty() {
                    collect_command_tree(&inner, depth + 1, tree);
                }
            }
        } else if matches!(exe.as_str(), "powershell" | "pwsh") {
            if let Some(pos) = tokens.iter().position(|t| {
                let l = t.to_ascii_lowercase();
                matches!(l.as_str(), "-c" | "-command" | "/c" | "/command")
            }) {
                let inner = tokens[pos + 1..].join(" ");
                if !inner.is_empty() {
                    collect_command_tree(&inner, depth + 1, tree);
                }
            }
        }
        tree.invocations.push(tokens);
    }
}

mod classify;
use classify::{
    classify_ship_code_tokens, classify_windows_floor_tokens, detect_fetch_then_run_in_script,
};

/// Detects ship-code commands across normalized segments and shell wrappers.
/// Fails closed on unclosed quotes or exceeded wrapper depth.
pub fn detect_ship_code_command(command: &str) -> Option<(TargetDescriptor, &'static str)> {
    let mut tree = ParsedCommandTree {
        invocations: Vec::new(),
        raw_scripts: Vec::new(),
        uncertain: false,
    };
    collect_command_tree(command, 0, &mut tree);
    if let Some(hit) = tree
        .invocations
        .iter()
        .find_map(|tokens| classify_ship_code_tokens(tokens))
    {
        return Some(hit);
    }
    if tree.uncertain {
        return Some((
            TargetDescriptor::ShipCodeUnparsedWrapper,
            "unparsed or deeply nested shell wrapper refused fail-closed",
        ));
    }
    None
}

/// Detects Windows destructive approval-floor patterns recursively across wrappers,
/// aliases, paths, and pipelines.
pub fn detect_windows_dangerous_command(command: &str) -> Option<(TargetDescriptor, &'static str)> {
    let mut tree = ParsedCommandTree {
        invocations: Vec::new(),
        raw_scripts: Vec::new(),
        uncertain: false,
    };
    collect_command_tree(command, 0, &mut tree);
    for script in &tree.raw_scripts {
        if let Some(hit) = detect_fetch_then_run_in_script(script) {
            return Some(hit);
        }
    }
    tree.invocations
        .iter()
        .find_map(|tokens| classify_windows_floor_tokens(tokens))
}

/// Evaluates V1-1B unattended ship-code guard (runs even when host guards are bypassed).
pub(super) fn evaluate_unattended_ship_code(
    command: &str,
    authority: Option<&ExecutionAuthority>,
    cron_session: bool,
    sink: Option<&dyn AuthorityDecisionSink>,
) -> Option<CommandGuardResult> {
    let unattended = authority.is_some_and(ExecutionAuthority::is_unattended) || cron_session;
    if !unattended {
        return None;
    }
    let (target, desc) = detect_ship_code_command(command)?;
    if let (Some(auth), Some(sink)) = (authority, sink) {
        let decision = AuthorityDecision::from_authority(
            auth,
            format!("cmd:{}", uuid::Uuid::new_v4()),
            ActionKind::ShipCode,
            target,
            DecisionOutcome::Denied,
            PolicyRule::UnattendedShipCode,
            "v1",
            DecisionReason::InteractiveApprovalRequired,
        );
        let _ = sink.record(&decision);
    }
    Some(CommandGuardResult::blocked(
        format!("BLOCKED: Unattended turn cannot execute ship-code action ({desc})."),
        Some(target.as_str().to_string()),
        Some(desc.to_string()),
    ))
}

/// Evaluates V1-1B unattended Windows approval floor before bypasses.
pub(super) fn evaluate_unattended_windows_floor(
    command: &str,
    authority: Option<&ExecutionAuthority>,
    cron_session: bool,
    sink: Option<&dyn AuthorityDecisionSink>,
) -> Option<CommandGuardResult> {
    let unattended = authority.is_some_and(ExecutionAuthority::is_unattended) || cron_session;
    if !unattended {
        return None;
    }
    let (target, desc) = detect_windows_dangerous_command(command)?;
    if let (Some(auth), Some(sink)) = (authority, sink) {
        let decision = AuthorityDecision::from_authority(
            auth,
            format!("cmd:{}", uuid::Uuid::new_v4()),
            ActionKind::CommandExec,
            target,
            DecisionOutcome::Denied,
            PolicyRule::UnattendedWindowsFloor,
            "v1",
            DecisionReason::InteractiveApprovalRequired,
        );
        let _ = sink.record(&decision);
    }
    Some(CommandGuardResult::blocked(
        format!("BLOCKED: Unattended turn cannot execute Windows approval-floor command ({desc})."),
        Some(target.as_str().to_string()),
        Some(desc.to_string()),
    ))
}

/// Records an authoritative decision; fails closed if a sink is configured without authority
/// or if the sink returns `Err`.
pub(super) fn record_protected_approval(
    authority: Option<&ExecutionAuthority>,
    sink: Option<&dyn AuthorityDecisionSink>,
    target_descriptor: TargetDescriptor,
    policy_rule: PolicyRule,
    outcome: DecisionOutcome,
    reason: DecisionReason,
) -> Result<(), String> {
    let Some(sink) = sink else {
        return Ok(());
    };
    let Some(auth) = authority else {
        return Err("missing execution authority for configured audit sink".to_string());
    };
    let decision = AuthorityDecision::from_authority(
        auth,
        format!("cmd:{}", uuid::Uuid::new_v4()),
        ActionKind::CommandExec,
        target_descriptor,
        outcome,
        policy_rule,
        "v1",
        reason,
    );
    sink.record(&decision)
}
