use super::{normalize_exe, tokenize_segment};
use hermes_core::authority::TargetDescriptor;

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

pub(super) fn detect_fetch_then_run_in_script(
    script: &str,
) -> Option<(TargetDescriptor, &'static str)> {
    let parts: Vec<&str> = script.split('|').collect();
    for pair in parts.windows(2) {
        let Ok(left_tokens) = tokenize_segment(pair[0]) else {
            continue;
        };
        let Ok(right_tokens) = tokenize_segment(pair[1]) else {
            continue;
        };
        let (Some(l0), Some(r0)) = (left_tokens.first(), right_tokens.first()) else {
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
                TargetDescriptor::WinFloorFetchThenRun,
                "fetch-then-execute remote script pipeline",
            ));
        }
    }
    None
}
