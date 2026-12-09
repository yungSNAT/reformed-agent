use hermes_core::authority::TargetDescriptor;

use super::{is_env_assignment, normalize_exe, strip_wrapper_prefix};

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

fn is_non_read_http_method(m: &str) -> bool {
    !matches!(
        m.trim().to_ascii_lowercase().as_str(),
        "get" | "head" | "options"
    )
}

pub(super) fn classify_ship_code_tokens(
    tokens: &[String],
) -> Option<(TargetDescriptor, &'static str)> {
    let exe = normalize_exe(tokens.first()?);
    let lower: Vec<String> = tokens.iter().map(|t| t.to_ascii_lowercase()).collect();

    if exe == "git" && git_subcommand(tokens).as_deref() == Some("push") {
        return Some((
            TargetDescriptor::ShipCodeGitPush,
            "git push mutation is prohibited in unattended turns",
        ));
    }
    if exe == "gh" {
        if lower.get(1).map(String::as_str) == Some("pr")
            && lower.get(2).map(String::as_str) == Some("merge")
        {
            return Some((
                TargetDescriptor::ShipCodeGhPrMerge,
                "GitHub PR merge via gh CLI",
            ));
        }
        if lower.get(1).map(String::as_str) == Some("release")
            && matches!(
                lower.get(2).map(String::as_str),
                Some("create" | "edit" | "delete" | "upload")
            )
        {
            return Some((
                TargetDescriptor::ShipCodeGhReleaseWrite,
                "GitHub release mutation via gh CLI",
            ));
        }
        if lower.get(1).map(String::as_str) == Some("api") {
            let mut has_write = false;
            for (idx, tok) in lower.iter().enumerate().skip(2) {
                if matches!(tok.as_str(), "-f" | "--field" | "--raw-field" | "--input")
                    || tokens[idx] == "-F"
                    || tok.starts_with("-f")
                    || tokens[idx].starts_with("-F")
                    || tok.starts_with("--field=")
                    || tok.starts_with("--raw-field=")
                    || tok.starts_with("--input=")
                {
                    has_write = true;
                }
                if matches!(tok.as_str(), "-x" | "--method") {
                    if let Some(m) = lower.get(idx + 1) {
                        if is_non_read_http_method(m) {
                            has_write = true;
                        }
                    }
                } else if let Some(m) = tok
                    .strip_prefix("--method=")
                    .or_else(|| tok.strip_prefix("-x"))
                {
                    if !m.is_empty() && is_non_read_http_method(m) {
                        has_write = true;
                    }
                }
            }
            if has_write {
                return Some((
                    TargetDescriptor::ShipCodeGhApiWrite,
                    "GitHub write API call via gh api",
                ));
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
            TargetDescriptor::ShipCodePackagePublish,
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
            ) || tok.starts_with("-d")
                || tok.starts_with("-t")
                || tok.starts_with("--data")
                || tok.starts_with("--json=")
                || tok.starts_with("--body=")
                || tok.starts_with("--upload-file=")
            {
                is_write = true;
            }
            if matches!(tok.as_str(), "-x" | "--request" | "-method" | "--method") {
                if let Some(m) = lower.get(idx + 1) {
                    if is_non_read_http_method(m) {
                        is_write = true;
                    }
                }
            } else if let Some(m) = tok
                .strip_prefix("--request=")
                .or_else(|| tok.strip_prefix("--method="))
                .or_else(|| tok.strip_prefix("-method="))
                .or_else(|| tok.strip_prefix("-x"))
            {
                if !m.is_empty() && is_non_read_http_method(m) {
                    is_write = true;
                }
            }
        }
        if is_write {
            return Some((
                TargetDescriptor::ShipCodeGithubHttpWrite,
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

pub(super) fn classify_windows_floor_tokens(
    tokens: &[String],
) -> Option<(TargetDescriptor, &'static str)> {
    let exe = normalize_exe(tokens.first()?);
    let lower: Vec<String> = tokens.iter().map(|t| t.to_ascii_lowercase()).collect();

    if matches!(exe.as_str(), "diskpart" | "clear-disk" | "initialize-disk") {
        return Some((
            TargetDescriptor::WinFloorDiskWipe,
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
            TargetDescriptor::WinFloorDiskWipe,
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
                TargetDescriptor::WinFloorDriveRootDelete,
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
            TargetDescriptor::WinFloorSystemShutdown,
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
            TargetDescriptor::WinFloorEncodedPowershell,
            "encoded PowerShell command execution",
        ));
    }
    None
}

fn ends_with_line_continuation(trimmed: &str) -> bool {
    let trailing_bs = trimmed.bytes().rev().take_while(|&b| b == b'\\').count();
    trailing_bs % 2 == 1
}

fn line_has_unquoted_heredoc(trimmed: &str) -> bool {
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            break;
        }
        if b == b'<'
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'<'
            && bytes.get(i + 2) != Some(&b'<')
        {
            return true;
        }
        i += 1;
    }
    false
}

fn is_safe_heredoc_data_sink_line(line: &str) -> bool {
    let mut quote: Option<u8> = None;
    for b in line.bytes() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            continue;
        }
        if matches!(b, b'|' | b';' | b'&' | b'`' | b'$' | b'(' | b')') {
            return false;
        }
    }
    let first = line
        .split_whitespace()
        .find(|tok| !is_env_assignment(tok))
        .unwrap_or("");
    matches!(
        normalize_exe(first).as_str(),
        "cat" | "tee" | "echo" | "printf"
    )
}

/// Strips POSIX heredoc bodies ONLY when provably literal (quoted/escaped delimiter such as
/// `<<'EOF'`, `<<"EOF"` or `<<\EOF`) on a non-continued safe data-sink line (`cat`/`tee`/`echo`/`printf`
/// without pipes/expansions). Fails closed on heredoc line continuations or unterminated bodies.
pub(super) fn strip_heredoc_bodies(script: &str) -> Result<String, &'static str> {
    let mut out = String::with_capacity(script.len());
    let mut pending_delims: Vec<(String, bool, bool)> = Vec::new();
    let mut prev_line_continued = false;
    for line in script.split_inclusive('\n') {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if let Some((delim, strip_tabs, is_literal)) = pending_delims.first() {
            let candidate = if *strip_tabs {
                trimmed.trim_start_matches('\t')
            } else {
                trimmed
            };
            if candidate == delim {
                pending_delims.remove(0);
                continue;
            }
            if !*is_literal {
                if trimmed.contains("$(") || trimmed.contains('`') {
                    return Err("unquoted heredoc contains command substitution");
                }
                out.push_str(line);
            }
            continue;
        }
        let cur_continued = ends_with_line_continuation(trimmed);
        if line_has_unquoted_heredoc(trimmed) {
            if prev_line_continued || cur_continued {
                return Err("heredoc introducer uses line continuation");
            }
            out.push_str(line);
            if is_safe_heredoc_data_sink_line(trimmed) {
                let bytes = trimmed.as_bytes();
                let mut i = 0;
                let mut quote: Option<u8> = None;
                while i < bytes.len() {
                    let b = bytes[i];
                    if let Some(q) = quote {
                        if b == q {
                            quote = None;
                        }
                        i += 1;
                        continue;
                    }
                    if b == b'\'' || b == b'"' {
                        quote = Some(b);
                        i += 1;
                        continue;
                    }
                    if b == b'#' && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
                        break;
                    }
                    if b == b'<'
                        && i + 1 < bytes.len()
                        && bytes[i + 1] == b'<'
                        && bytes.get(i + 2) != Some(&b'<')
                    {
                        i += 2;
                        let strip_tabs = if bytes.get(i) == Some(&b'-') {
                            i += 1;
                            true
                        } else {
                            false
                        };
                        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        let start = i;
                        while i < bytes.len()
                            && !bytes[i].is_ascii_whitespace()
                            && !matches!(bytes[i], b';' | b'|' | b'&' | b')')
                        {
                            i += 1;
                        }
                        let raw_tok = &trimmed[start..i];
                        let is_literal = raw_tok.contains('\'')
                            || raw_tok.contains('"')
                            || raw_tok.contains('\\');
                        let delim = raw_tok.replace(['\'', '"', '\\'], "");
                        if !delim.is_empty() {
                            pending_delims.push((delim, strip_tabs, is_literal));
                        }
                        continue;
                    }
                    i += 1;
                }
            }
            prev_line_continued = false;
            continue;
        }
        out.push_str(line);
        prev_line_continued = cur_continued;
    }
    if !pending_delims.is_empty() {
        return Err("unterminated literal heredoc");
    }
    Ok(out)
}

fn unwrap_stage_exe(mut tokens: &[String]) -> Option<String> {
    for _ in 0..=4 {
        let mut start = 0;
        while start < tokens.len() && is_env_assignment(&tokens[start]) {
            start += 1;
        }
        tokens = &tokens[start..];
        let exe = normalize_exe(tokens.first()?);
        if matches!(exe.as_str(), "env" | "sudo" | "nohup" | "time" | "command") {
            match strip_wrapper_prefix(&exe, tokens) {
                Ok(inner) if !inner.is_empty() => {
                    tokens = inner;
                    continue;
                }
                _ => return Some(exe),
            }
        }
        return Some(exe);
    }
    tokens.first().map(|t| normalize_exe(t))
}

/// Classifies parsed pipeline stages (recursively unwrapping wrapper prefixes) for fetch-then-run.
pub(super) fn classify_pipeline_fetch_then_run(
    pipeline: &[Vec<String>],
) -> Option<(TargetDescriptor, &'static str)> {
    for pair in pipeline.windows(2) {
        let (Some(lexe), Some(rexe)) = (unwrap_stage_exe(&pair[0]), unwrap_stage_exe(&pair[1]))
        else {
            continue;
        };
        if matches!(
            lexe.as_str(),
            "iwr" | "irm" | "invoke-webrequest" | "invoke-restmethod" | "curl" | "wget"
        ) && matches!(
            rexe.as_str(),
            "iex" | "invoke-expression" | "sh" | "bash" | "zsh" | "dash" | "pwsh" | "powershell"
        ) {
            return Some((
                TargetDescriptor::WinFloorFetchThenRun,
                "fetch-then-execute remote script pipeline",
            ));
        }
    }
    None
}
