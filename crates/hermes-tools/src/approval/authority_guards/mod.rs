// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Token-preserving command-tree classification for unattended ship-code guards and the
//! Windows dangerous-command approval floor (V1-1B).

mod classify;
mod flags;

use hermes_core::authority::{
    ActionKind, AuthorityDecision, AuthorityDecisionSink, DecisionOutcome, DecisionReason,
    ExecutionAuthority, PolicyRevision, PolicyRule, RequestId, RequestScope, TargetDescriptor,
};

use classify::{
    classify_pipeline_fetch_then_run, classify_ship_code_tokens, classify_windows_floor_tokens,
    strip_heredoc_bodies,
};
use flags::{before_script, is_powershell_command, is_powershell_file, is_powershell_flag};

use super::pipe_shell::command_lines::{command_lines, shell_code};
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

pub(super) fn is_env_assignment(tok: &str) -> bool {
    let Some((k, _)) = tok.split_once('=') else {
        return false;
    };
    !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Whether it is clear where the commands in `text` start and end, and whether 1 of them is a
/// danger already.
pub(super) fn reads_as_commands(text: &str) -> (bool, bool) {
    let mut tree = ParsedCommandTree::default();
    collect_command_tree(text, 0, &mut tree);
    (!tree.uncertain, tree.windows_danger().is_some())
}

/// Splits a script into statements (`;`, `\n`, `&&`, `||`), each statement into pipeline
/// stages (`|`), and each stage into quote-stripped tokens preserving argument boundaries.
fn parse_script_pipelines(script: &str) -> Result<Vec<Vec<Vec<String>>>, &'static str> {
    let cleaned = strip_heredoc_bodies(script)?;
    let mut statements: Vec<Vec<Vec<String>>> = Vec::new();
    let mut current_pipeline: Vec<Vec<String>> = Vec::new();
    let mut current_stage: Vec<String> = Vec::new();
    let mut cur_tok = String::new();
    let mut in_token = false;
    let mut quote: Option<char> = None;
    let mut chars = cleaned.chars().peekable();

    let flush_tok = |cur_tok: &mut String, in_token: &mut bool, stage: &mut Vec<String>| {
        if *in_token {
            stage.push(std::mem::take(cur_tok));
            *in_token = false;
        }
    };
    let flush_stage = |stage: &mut Vec<String>, pipeline: &mut Vec<Vec<String>>| {
        if !stage.is_empty() {
            pipeline.push(std::mem::take(stage));
        }
    };
    let flush_pipeline = |pipeline: &mut Vec<Vec<String>>, stmts: &mut Vec<Vec<Vec<String>>>| {
        if !pipeline.is_empty() {
            stmts.push(std::mem::take(pipeline));
        }
    };

    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => {
                quote = None;
                in_token = true;
            }
            Some(_) => {
                cur_tok.push(c);
                in_token = true;
            }
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                in_token = true;
            }
            None if c == '\\' && matches!(chars.peek(), Some('\n' | '\r')) => {
                // Line continuation: skip newline so `curl x \\\n| sh` stays one pipeline.
                if chars.next() == Some('\r') && chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            None if c == '|' && chars.peek() != Some(&'|') => {
                flush_tok(&mut cur_tok, &mut in_token, &mut current_stage);
                flush_stage(&mut current_stage, &mut current_pipeline);
            }
            None if matches!(c, ';' | '\n' | '\r' | '&' | '|') => {
                flush_tok(&mut cur_tok, &mut in_token, &mut current_stage);
                flush_stage(&mut current_stage, &mut current_pipeline);
                flush_pipeline(&mut current_pipeline, &mut statements);
                if (c == '|' || c == '&') && chars.peek() == Some(&c) {
                    chars.next();
                }
            }
            None if c.is_whitespace() => {
                flush_tok(&mut cur_tok, &mut in_token, &mut current_stage);
            }
            None => {
                cur_tok.push(c);
                in_token = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unclosed quote in command");
    }
    flush_tok(&mut cur_tok, &mut in_token, &mut current_stage);
    flush_stage(&mut current_stage, &mut current_pipeline);
    flush_pipeline(&mut current_pipeline, &mut statements);
    Ok(statements)
}

/// Strips recognized wrapper options while preserving exact token slice boundaries.
/// Returns `Err(())` on unrecognized wrapper flags or missing wrapped command (fail-closed).
pub(super) fn strip_wrapper_prefix<'a>(
    exe: &str,
    tokens: &'a [String],
) -> Result<&'a [String], ()> {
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
        if exe == "sudo" {
            if matches!(tok, "-u" | "-g" | "-C" | "-h" | "-p" | "-r" | "-t" | "-T") {
                if i + 1 >= tokens.len() {
                    return Err(());
                }
                i += 2;
                continue;
            }
            if matches!(
                tok,
                "-E" | "-n" | "-H" | "-S" | "-k" | "-A" | "-b" | "-s" | "-i"
            ) {
                i += 1;
                continue;
            }
            if tok.starts_with('-') {
                return Err(());
            }
            break;
        }
        if exe == "env" {
            if matches!(tok, "-u" | "-C" | "--unset" | "--chdir") {
                if i + 1 >= tokens.len() {
                    return Err(());
                }
                i += 2;
                continue;
            }
            if matches!(tok, "-i" | "-" | "--ignore-environment" | "-0" | "--null") {
                i += 1;
                continue;
            }
            if tok.starts_with('-') {
                return Err(());
            }
            break;
        }
        if exe == "command" && matches!(tok, "-v" | "-V") {
            return Ok(&[]);
        }
        if exe == "command" && matches!(tok, "-p") {
            i += 1;
            continue;
        }
        if tok.starts_with('-') {
            return Err(());
        }
        break;
    }
    if i < tokens.len() {
        Ok(&tokens[i..])
    } else {
        Err(())
    }
}

#[derive(Default)]
struct ParsedCommandTree {
    invocations: Vec<Vec<String>>,
    pipelines: Vec<Vec<Vec<String>>>,
    /// Where a command starts or ends is unclear.
    uncertain: bool,
    /// Every command was found, but not all the code that 1 of them runs.
    unread_code: bool,
}

impl ParsedCommandTree {
    /// Runs `read` on code whose own faults leave the commands around it clear.
    fn read_code(&mut self, read: impl FnOnce(&mut Self)) {
        let uncertain = std::mem::take(&mut self.uncertain);
        read(self);
        self.unread_code |= std::mem::replace(&mut self.uncertain, uncertain);
    }

    fn windows_danger(&self) -> Option<(TargetDescriptor, &'static str)> {
        let mut pipelines = self.pipelines.iter();
        let mut invocations = self.invocations.iter();
        pipelines
            .find_map(|pipeline| classify_pipeline_fetch_then_run(pipeline))
            .or_else(|| invocations.find_map(|tokens| classify_windows_floor_tokens(tokens)))
    }
}

fn process_tokens(tokens: &[String], depth: usize, tree: &mut ParsedCommandTree) {
    if depth > MAX_WRAPPER_DEPTH {
        tree.uncertain = true;
        return;
    }
    let mut start = 0;
    while start < tokens.len() && is_env_assignment(&tokens[start]) {
        start += 1;
    }
    let slice = &tokens[start..];
    if slice.is_empty() {
        return;
    }
    tree.invocations.push(slice.to_vec());
    let exe = normalize_exe(&slice[0]);

    if matches!(exe.as_str(), "env" | "sudo" | "nohup" | "time" | "command") {
        match strip_wrapper_prefix(&exe, slice) {
            Ok(inner_tokens) => process_tokens(inner_tokens, depth + 1, tree),
            Err(()) => tree.uncertain = true,
        }
    } else if matches!(exe.as_str(), "sh" | "bash" | "zsh" | "dash" | "ash") {
        if let Some(pos) = slice.iter().position(|t| {
            t == "-c"
                || t == "-lc"
                || t == "-ec"
                || (t.starts_with('-') && !t.starts_with("--") && t.contains('c'))
        }) {
            if let Some(inner) = slice.get(pos + 1) {
                collect_command_tree(inner, depth + 1, tree);
            } else {
                tree.uncertain = true;
            }
        }
        // Options may stand between `-c` and its code (`bash -c -- 'cmd'`).
        let args: Vec<&str> = slice[1..].iter().map(String::as_str).collect();
        if let (Some(code), _, _) = shell_code(&args) {
            tree.read_code(|tree| collect_command_tree(code, depth + 1, tree));
        }
    } else if exe == "cmd" {
        if let Some(pos) = slice
            .iter()
            .position(|t| t.eq_ignore_ascii_case("/c") || t.eq_ignore_ascii_case("/k"))
        {
            if pos + 1 == slice.len() {
                tree.uncertain = true;
            } else if pos + 2 == slice.len() {
                collect_command_tree(&slice[pos + 1], depth + 1, tree);
            } else {
                process_tokens(&slice[pos + 1..], depth + 1, tree);
            }
        } else if slice.len() > 1 {
            tree.uncertain = true;
        }
    } else if matches!(exe.as_str(), "powershell" | "pwsh") {
        // The words after `-File` belong to a script, which is not read.
        let host = before_script(slice);
        let first = host
            .iter()
            .find(|t| is_powershell_command(t) || is_powershell_flag(t, "file"))
            .or_else(|| {
                let mut words = slice.iter();
                words.find(|t| is_powershell_command(t) || is_powershell_file(t))
            });
        let named = slice.iter().position(|t| is_powershell_command(t));
        if first.is_some_and(|t| !is_powershell_command(t)) {
            tree.unread_code = true;
            tree.uncertain |= named.is_none() && slice[1..].iter().any(|t| is_powershell_file(t));
        }
        let read = |pos: usize, tree: &mut ParsedCommandTree| match &slice[pos + 1..] {
            [] => tree.uncertain = true,
            [code] => collect_command_tree(code, depth + 1, tree),
            words => process_tokens(words, depth + 1, tree),
        };
        if let Some(pos) = named {
            read(pos, tree);
        }
        // An abbreviation may also be another option's value (`-wd /co -c code`).
        let abbreviated =
            |t: &String| is_powershell_flag(t, "commandwithargs") || is_powershell_flag(t, "cwa");
        if let Some(pos) = host.iter().position(abbreviated) {
            tree.read_code(|tree| read(pos, tree));
        }
    }
}

fn collect_command_tree(command: &str, depth: usize, tree: &mut ParsedCommandTree) {
    if depth > MAX_WRAPPER_DEPTH {
        tree.uncertain = true;
        return;
    }
    let Ok(statements) = parse_script_pipelines(command) else {
        tree.uncertain = true;
        return;
    };
    for pipeline in statements {
        if pipeline.len() >= 2 {
            tree.pipelines.push(pipeline.clone());
        }
        for stage in pipeline {
            process_tokens(&stage, depth, tree);
        }
    }
}

/// Also inspects the simple commands a POSIX shell runs (unquoted escapes, `$(...)`,
/// backticks, subshells, brace groups, `bash -c -- ...`), which the reading that keeps
/// Windows backslashes misses. Returns whether the text could be read that way.
fn collect_posix_commands(command: &str, tree: &mut ParsedCommandTree) -> bool {
    let Ok(read) = command_lines(command) else {
        return false;
    };
    for args in read.commands {
        // A word with an expansion keeps its quotes, which would hide the code it holds.
        let tokens: Vec<String> = args
            .iter()
            .map(|arg| {
                let inner = arg.text.strip_prefix('"').and_then(|t| t.strip_suffix('"'));
                let inner = inner.filter(|_| arg.computed);
                inner.unwrap_or(&arg.text).to_string()
            })
            .collect();
        process_tokens(&tokens, 0, tree);
    }
    true
}

/// Detects ship-code commands across token-preserving wrappers and statements.
/// Fails closed on unclosed quotes, unsupported wrapper flags, or exceeded depth.
pub fn detect_ship_code_command(command: &str) -> Option<(TargetDescriptor, &'static str)> {
    detect_ship_code(command, true)
}

/// As [`detect_ship_code_command`], reading `command` as a POSIX shell does too only if `posix`.
pub(super) fn detect_ship_code(
    command: &str,
    posix: bool,
) -> Option<(TargetDescriptor, &'static str)> {
    let mut tree = ParsedCommandTree::default();
    collect_command_tree(command, 0, &mut tree);
    if posix && !collect_posix_commands(command, &mut tree) {
        tree.uncertain = true;
    }
    if let Some(hit) = tree
        .invocations
        .iter()
        .find_map(|tokens| classify_ship_code_tokens(tokens))
    {
        return Some(hit);
    }
    if tree.uncertain || tree.unread_code {
        return Some((
            TargetDescriptor::ShipCodeUnparsedWrapper,
            "unparsed or deeply nested shell wrapper refused fail-closed",
        ));
    }
    None
}

/// Detects Windows destructive approval-floor patterns recursively across parsed pipelines,
/// token-preserving wrappers, aliases, and paths. Fails closed on uncertain syntax.
pub fn detect_windows_dangerous_command(command: &str) -> Option<(TargetDescriptor, &'static str)> {
    detect_windows_floor(command, true)
}

/// As [`detect_windows_dangerous_command`], reading `command` as a POSIX shell does too only if
/// `posix`.
pub(super) fn detect_windows_floor(
    command: &str,
    posix: bool,
) -> Option<(TargetDescriptor, &'static str)> {
    let mut tree = ParsedCommandTree::default();
    collect_command_tree(command, 0, &mut tree);
    if posix {
        collect_posix_commands(command, &mut tree);
    }
    if let Some(hit) = tree.windows_danger() {
        return Some(hit);
    }
    if tree.uncertain || tree.unread_code {
        return Some((
            TargetDescriptor::WinFloorUnparsedCommand,
            "unparsed or ambiguous shell wrapper requires confirmation",
        ));
    }
    None
}

/// Evaluates V1-1B unattended ship-code guard (runs even when host guards are bypassed).
pub(super) fn evaluate_unattended_ship_code(
    command: &str,
    posix: bool,
    authority: Option<&ExecutionAuthority>,
    cron_session: bool,
    sink: Option<&dyn AuthorityDecisionSink>,
) -> Option<CommandGuardResult> {
    let unattended = authority.is_none_or(ExecutionAuthority::is_unattended) || cron_session;
    if !unattended {
        return None;
    }
    let (target, desc) = detect_ship_code(command, posix)?;
    if let (Some(auth), Some(sink)) = (authority, sink) {
        let decision = AuthorityDecision::from_authority(
            auth,
            RequestId::generate(RequestScope::Cmd),
            ActionKind::ShipCode,
            target,
            DecisionOutcome::Denied,
            PolicyRule::UnattendedShipCode,
            PolicyRevision::V1,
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
    posix: bool,
    authority: Option<&ExecutionAuthority>,
    cron_session: bool,
    sink: Option<&dyn AuthorityDecisionSink>,
) -> Option<CommandGuardResult> {
    let unattended = authority.is_none_or(ExecutionAuthority::is_unattended) || cron_session;
    if !unattended {
        return None;
    }
    let (target, desc) = detect_windows_floor(command, posix)?;
    if let (Some(auth), Some(sink)) = (authority, sink) {
        let decision = AuthorityDecision::from_authority(
            auth,
            RequestId::generate(RequestScope::Cmd),
            ActionKind::CommandExec,
            target,
            DecisionOutcome::Denied,
            PolicyRule::UnattendedWindowsFloor,
            PolicyRevision::V1,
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
        RequestId::generate(RequestScope::Cmd),
        ActionKind::CommandExec,
        target_descriptor,
        outcome,
        policy_rule,
        PolicyRevision::V1,
        reason,
    );
    sink.record(&decision)
}
