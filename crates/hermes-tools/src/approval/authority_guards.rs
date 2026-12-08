//! Normalized command classification for unattended ship-code guards and the
//! Windows dangerous-command approval floor (V1-1B).

use hermes_core::authority::{
    ActionKind, AuthorityDecision, AuthorityDecisionSink, DecisionOutcome, ExecutionAuthority,
};

use super::CommandGuardResult;

const MAX_WRAPPER_DEPTH: usize = 4;

fn normalize_exe(raw: &str) -> String {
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

fn split_segments(command: &str) -> Vec<String> {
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
    if !cur.trim().is_empty() {
        segments.push(cur.trim().to_string());
    }
    segments
}

fn tokenize_segment(segment: &str) -> Vec<String> {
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
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn collect_normalized_invocations(command: &str, depth: usize, out: &mut Vec<Vec<String>>) {
    if depth > MAX_WRAPPER_DEPTH {
        return;
    }
    for seg in split_segments(command) {
        let mut tokens = tokenize_segment(&seg);
        while tokens.first().is_some_and(|t| is_env_assignment(t)) {
            tokens.remove(0);
        }
        if tokens.is_empty() {
            continue;
        }
        let exe = normalize_exe(&tokens[0]);
        if matches!(exe.as_str(), "env" | "sudo" | "nohup" | "time" | "command") && tokens.len() > 1
        {
            let rest = tokens[1..].join(" ");
            collect_normalized_invocations(&rest, depth + 1, out);
        }
        if matches!(exe.as_str(), "sh" | "bash" | "zsh" | "dash" | "ash") {
            if let Some(pos) = tokens
                .iter()
                .position(|t| t == "-c" || t == "-lc" || t == "-ec")
            {
                if let Some(inner) = tokens.get(pos + 1) {
                    collect_normalized_invocations(inner, depth + 1, out);
                }
            }
        } else if exe == "cmd" {
            if let Some(pos) = tokens
                .iter()
                .position(|t| t.eq_ignore_ascii_case("/c") || t.eq_ignore_ascii_case("/k"))
            {
                let inner = tokens[pos + 1..].join(" ");
                if !inner.is_empty() {
                    collect_normalized_invocations(&inner, depth + 1, out);
                }
            }
        } else if matches!(exe.as_str(), "powershell" | "pwsh") {
            if let Some(pos) = tokens.iter().position(|t| {
                let l = t.to_ascii_lowercase();
                matches!(l.as_str(), "-c" | "-command" | "/c" | "/command")
            }) {
                let inner = tokens[pos + 1..].join(" ");
                if !inner.is_empty() {
                    collect_normalized_invocations(&inner, depth + 1, out);
                }
            }
        }
        out.push(tokens);
    }
}

fn git_subcommand(tokens: &[String]) -> Option<String> {
    let mut i = 1;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if matches!(
            tok,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        ) {
            i += 2;
            continue;
        }
        if tok.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(tok.to_ascii_lowercase());
    }
    None
}

fn classify_ship_code_tokens(tokens: &[String]) -> Option<(&'static str, &'static str)> {
    let exe = normalize_exe(tokens.first()?);
    let lower: Vec<String> = tokens.iter().map(|t| t.to_ascii_lowercase()).collect();

    if exe == "git" && git_subcommand(tokens).as_deref() == Some("push") {
        return Some((
            "ship_code:git_push",
            "git push mutation is prohibited in unattended turns",
        ));
    }
    if exe == "gh" {
        if lower.get(1).map(String::as_str) == Some("pr")
            && lower.get(2).map(String::as_str) == Some("merge")
        {
            return Some(("ship_code:gh_pr_merge", "GitHub PR merge via gh CLI"));
        }
        if lower.get(1).map(String::as_str) == Some("release")
            && matches!(
                lower.get(2).map(String::as_str),
                Some("create" | "edit" | "delete" | "upload")
            )
        {
            return Some((
                "ship_code:gh_release_write",
                "GitHub release mutation via gh CLI",
            ));
        }
        if lower.get(1).map(String::as_str) == Some("api") {
            let mut has_write = false;
            for (idx, tok) in lower.iter().enumerate().skip(2) {
                if matches!(tok.as_str(), "-f" | "--field" | "--raw-field" | "--input")
                    || tokens[idx] == "-F"
                    || tok.starts_with("--field=")
                    || tok.starts_with("--raw-field=")
                    || tok.starts_with("--input=")
                {
                    has_write = true;
                }
                if matches!(tok.as_str(), "-x" | "--method") {
                    if let Some(m) = lower.get(idx + 1) {
                        if !matches!(m.as_str(), "get" | "head") {
                            has_write = true;
                        }
                    }
                } else if let Some(m) = tok.strip_prefix("--method=") {
                    if !matches!(m, "get" | "head") {
                        has_write = true;
                    }
                }
            }
            if has_write {
                return Some(("ship_code:gh_api_write", "GitHub write API call via gh api"));
            }
        }
    }
    if matches!(
        exe.as_str(),
        "cargo" | "npm" | "pnpm" | "yarn" | "twine" | "gem"
    ) && matches!(
        lower.get(1).map(String::as_str),
        Some("publish" | "upload" | "push")
    ) {
        return Some((
            "ship_code:package_publish",
            "package registry publish command",
        ));
    }
    if matches!(
        exe.as_str(),
        "curl" | "wget" | "iwr" | "irm" | "invoke-webrequest" | "invoke-restmethod"
    ) && lower.iter().any(|t| t.contains("api.github.com"))
    {
        let mut is_write = false;
        for (idx, tok) in lower.iter().enumerate().skip(1) {
            if matches!(
                tok.as_str(),
                "-d" | "--data"
                    | "--data-raw"
                    | "--data-binary"
                    | "--data-urlencode"
                    | "--json"
                    | "-f"
                    | "--form"
                    | "-t"
                    | "--upload-file"
                    | "-body"
                    | "-infile"
            ) || tok.starts_with("--data")
                || tok.starts_with("--json=")
                || tok.starts_with("--body=")
            {
                is_write = true;
            }
            if matches!(tok.as_str(), "-x" | "--request" | "-method" | "--method") {
                if let Some(m) = lower.get(idx + 1) {
                    if !matches!(m.as_str(), "get" | "head") {
                        is_write = true;
                    }
                }
            }
        }
        if is_write {
            return Some((
                "ship_code:github_http_write",
                "direct HTTP write request to GitHub API",
            ));
        }
    }
    None
}

fn is_windows_root_target(raw: &str) -> bool {
    let t = raw
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .to_ascii_lowercase();
    if matches!(
        t.as_str(),
        "\\" | "/" | "%systemroot%" | "%windir%" | "$env:systemroot" | "$env:windir"
    ) {
        return true;
    }
    if t.starts_with("%systemroot%\\")
        || t.starts_with("%windir%\\")
        || t.starts_with("$env:systemroot\\")
        || t.starts_with("$env:windir\\")
        || t.starts_with("c:\\windows")
        || t.starts_with("c:/windows")
    {
        return true;
    }
    let bytes = t.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(t.get(2..), Some("" | "\\" | "/" | "\\*" | "/*"))
}

fn classify_windows_floor_tokens(tokens: &[String]) -> Option<(&'static str, &'static str)> {
    let exe = normalize_exe(tokens.first()?);
    let lower: Vec<String> = tokens.iter().map(|t| t.to_ascii_lowercase()).collect();

    if matches!(exe.as_str(), "diskpart" | "clear-disk" | "initialize-disk") {
        return Some((
            "win_floor:disk_wipe",
            "Windows disk wipe or formatting command",
        ));
    }
    if exe == "format"
        && lower.iter().skip(1).any(|t| {
            let b = t.as_bytes();
            b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
        })
    {
        return Some((
            "win_floor:disk_wipe",
            "Windows disk wipe or formatting command",
        ));
    }
    if matches!(
        exe.as_str(),
        "rd" | "rmdir" | "del" | "erase" | "remove-item" | "ri" | "rm"
    ) {
        let has_recursive = lower.iter().skip(1).any(|t| {
            matches!(
                t.as_str(),
                "/s" | "-s" | "-r" | "-rf" | "-fr" | "-recurse" | "/f"
            ) || (t.starts_with('-') && t.contains('r') && t.len() <= 4)
        });
        let has_root = lower.iter().skip(1).any(|t| is_windows_root_target(t));
        if has_recursive && has_root {
            return Some((
                "win_floor:drive_root_delete",
                "Windows recursive deletion of drive or system root",
            ));
        }
    }
    if matches!(exe.as_str(), "stop-computer" | "restart-computer")
        || (exe == "shutdown"
            && lower
                .iter()
                .skip(1)
                .any(|t| matches!(t.as_str(), "/s" | "/r" | "-s" | "-r")))
    {
        return Some((
            "win_floor:system_shutdown",
            "Windows system shutdown or reboot command",
        ));
    }
    if matches!(exe.as_str(), "powershell" | "pwsh")
        && lower.iter().skip(1).any(|t| {
            matches!(
                t.as_str(),
                "-e" | "-ec" | "-enc" | "-encodedcommand" | "/e" | "/ec" | "/enc"
            )
        })
    {
        return Some((
            "win_floor:encoded_powershell",
            "encoded PowerShell command execution",
        ));
    }
    None
}

fn detect_fetch_then_run_pipeline(command: &str) -> Option<(&'static str, &'static str)> {
    let parts: Vec<&str> = command.split('|').collect();
    for pair in parts.windows(2) {
        let left_tokens = tokenize_segment(pair[0]);
        let right_tokens = tokenize_segment(pair[1]);
        let Some(l0) = left_tokens.first() else {
            continue;
        };
        let Some(r0) = right_tokens.first() else {
            continue;
        };
        let lexe = normalize_exe(l0);
        let rexe = normalize_exe(r0);
        if matches!(
            lexe.as_str(),
            "iwr" | "irm" | "invoke-webrequest" | "invoke-restmethod" | "curl" | "wget"
        ) && matches!(
            rexe.as_str(),
            "iex" | "invoke-expression" | "sh" | "bash" | "pwsh" | "powershell"
        ) {
            return Some((
                "win_floor:fetch_then_run",
                "fetch-then-execute remote script pipeline",
            ));
        }
    }
    None
}

/// Detects ship-code commands across normalized segments and shell wrappers.
pub fn detect_ship_code_command(command: &str) -> Option<(&'static str, &'static str)> {
    let mut invocations = Vec::new();
    collect_normalized_invocations(command, 0, &mut invocations);
    invocations
        .iter()
        .find_map(|tokens| classify_ship_code_tokens(tokens))
}

/// Detects Windows destructive approval-floor patterns independent of path, alias,
/// argument ordering, or shell wrapper.
pub fn detect_windows_dangerous_command(command: &str) -> Option<(&'static str, &'static str)> {
    if let Some(hit) = detect_fetch_then_run_pipeline(command) {
        return Some(hit);
    }
    let mut invocations = Vec::new();
    collect_normalized_invocations(command, 0, &mut invocations);
    invocations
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
    let (rule_key, desc) = detect_ship_code_command(command)?;
    if let (Some(auth), Some(sink)) = (authority, sink) {
        let decision = AuthorityDecision::from_authority(
            auth,
            format!("cmd:{}", uuid::Uuid::new_v4()),
            ActionKind::ShipCode,
            rule_key,
            DecisionOutcome::Denied,
            "v1_1b:unattended_ship_code",
            "v1",
            "interactive_approval_required",
        );
        let _ = sink.record(&decision);
    }
    Some(CommandGuardResult::blocked(
        format!("BLOCKED: Unattended turn cannot execute ship-code action ({desc})."),
        Some(rule_key.to_string()),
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
    let (rule_key, desc) = detect_windows_dangerous_command(command)?;
    if let (Some(auth), Some(sink)) = (authority, sink) {
        let decision = AuthorityDecision::from_authority(
            auth,
            format!("cmd:{}", uuid::Uuid::new_v4()),
            ActionKind::CommandExec,
            rule_key,
            DecisionOutcome::Denied,
            "v1_1b:unattended_windows_floor",
            "v1",
            "interactive_approval_required",
        );
        let _ = sink.record(&decision);
    }
    Some(CommandGuardResult::blocked(
        format!("BLOCKED: Unattended turn cannot execute Windows approval-floor command ({desc})."),
        Some(rule_key.to_string()),
        Some(desc.to_string()),
    ))
}

/// Records an authoritative decision; fails closed if a sink is configured without authority
/// or if the sink returns `Err`.
pub(super) fn record_protected_approval(
    authority: Option<&ExecutionAuthority>,
    sink: Option<&dyn AuthorityDecisionSink>,
    target_descriptor: &str,
    policy_rule: &str,
    outcome: DecisionOutcome,
    reason: &str,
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
