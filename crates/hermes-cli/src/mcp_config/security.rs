//! Security helpers for MCP server configuration:
//! - static `${VAR}` / `${env:VAR}` rotatable secret extraction,
//! - environment-variable writer denylist validation,
//! - `mcp-remote` stdio wrapper bypass detection.

use std::collections::{BTreeMap, BTreeSet};

use super::redact_display;

const CONTEXT_VARS: &[&str] = &[
    "userHome",
    "workspaceFolder",
    "workspaceFolderBasename",
    "pathSeparator",
    "/",
];

const SAFE_ENV_KEYS: &[&str] = &[
    "PATH", "HOME", "USER", "LANG", "LC_ALL", "TERM", "SHELL", "TMPDIR",
];

const SAFE_ENV_KEYS_UPPER: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "COMPUTERNAME",
    "COMSPEC",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "NODEFAULTCURRENTDIRECTORYINEXEPATH",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "PUBLIC",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];

const DENY_ENV_PREFIXES: &[&str] = &["LD_", "DYLD_", "GIT_CONFIG_"];

const DENY_ENV_EXACT_UPPER: &[&str] = &[
    "BASH_ENV",
    "BROWSER",
    "CLASSPATH",
    "DYLD_FALLBACK_FRAMEWORK_PATH",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "DYLD_FRAMEWORK_PATH",
    "DYLD_INSERT_LIBRARIES",
    "DYLD_LIBRARY_PATH",
    "EDITOR",
    "ENV",
    "EXINIT",
    "GATEWAY_STATUS_REPORT_URL",
    "GIT_ASKPASS",
    "GIT_DIR",
    "GIT_EDITOR",
    "GIT_EXEC_PATH",
    "GIT_EXTERNAL_DIFF",
    "GIT_PAGER",
    "GIT_PROXY_COMMAND",
    "GIT_SEQUENCE_EDITOR",
    "GIT_SHELL",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_TEMPLATE_DIR",
    "GOFLAGS",
    "HERMES_ACCEPT_HOOKS",
    "HERMES_CONFIG",
    "HERMES_CONFIG_PATH",
    "HERMES_CRON_SESSION",
    "HERMES_ENV",
    "HERMES_ENV_PATH",
    "HERMES_EXEC_ASK",
    "HERMES_GATEWAY_SESSION",
    "HERMES_HOME",
    "HERMES_INSTALL_STATE_DIR",
    "HERMES_INTERACTIVE",
    "HERMES_MANAGED_DIR",
    "HERMES_OPTIONAL_MCPS",
    "HERMES_POOL_CLAIM_SECRET",
    "HERMES_PROFILE",
    "HERMES_REDACT_SECRETS",
    "HERMES_SESSION_KEY",
    "HERMES_SESSION_PLATFORM",
    "HERMES_SINGLE_QUERY_SESSION",
    "HERMES_YOLO_MODE",
    "JAVA_TOOL_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "LD_AUDIT",
    "LD_DEBUG",
    "LD_LIBRARY_PATH",
    "LD_PRELOAD",
    "MANPAGER",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PAGER",
    "PATH",
    "PERL5LIB",
    "PERL5OPT",
    "PERLLIB",
    "PROMPT_COMMAND",
    "PYTHONBREAKPOINT",
    "PYTHONCASEOK",
    "PYTHONEXECUTABLE",
    "PYTHONHOME",
    "PYTHONNOUSERSITE",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONUSERBASE",
    "RUBYLIB",
    "RUBYOPT",
    "RUSTFLAGS",
    "SHELL",
    "SSH_ASKPASS",
    "SUDO_ASKPASS",
    "VIMINIT",
    "VISUAL",
    "ZDOTDIR",
    "_JAVA_OPTIONS",
];

const POSIX_SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh"];
const WINDOWS_SHELLS: &[&str] = &["cmd", "powershell", "pwsh"];

fn is_valid_env_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 {
        return false;
    }
    let first_ok = bytes[0].is_ascii_alphabetic() || bytes[0] == b'_';
    first_ok
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// Validates that `key` is a syntactically valid environment variable name and is
/// not blocked by the `.env` writer denylist.
pub fn validate_env_var_name_for_write(key: &str) -> Result<(), String> {
    if !is_valid_env_key(key) {
        return Err(format!("Invalid environment variable name: '{key}'"));
    }
    let upper = key.to_ascii_uppercase();
    if DENY_ENV_PREFIXES
        .iter()
        .any(|prefix| upper.starts_with(prefix))
        || DENY_ENV_EXACT_UPPER.contains(&upper.as_str())
    {
        return Err(format!(
            "Environment variable '{key}' is on the writer denylist."
        ));
    }
    Ok(())
}

/// Extracts rotatable `${VAR}` / `${env:VAR}` variable names from an MCP server's
/// `url`, `env` and `headers` values in first-seen order, excluding editor context
/// variables, inherited safe system keys and writer-denylisted variables.
#[must_use]
pub fn extract_rotatable_env_refs(
    url: Option<&str>,
    env: &BTreeMap<String, String>,
    headers: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    let sources = url
        .into_iter()
        .chain(env.values().map(String::as_str))
        .chain(headers.values().map(String::as_str));
    for text in sources {
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            let after = &rest[start + 2..];
            let Some(end) = after.find('}') else {
                break;
            };
            let raw_ref = after[..end].trim();
            rest = &after[end + 1..];
            if CONTEXT_VARS.contains(&raw_ref) {
                continue;
            }
            let name = raw_ref
                .strip_prefix("env:")
                .map(str::trim)
                .unwrap_or(raw_ref);
            let upper = name.to_ascii_uppercase();
            if SAFE_ENV_KEYS.contains(&upper.as_str())
                || SAFE_ENV_KEYS_UPPER.contains(&upper.as_str())
                || validate_env_var_name_for_write(name).is_err()
            {
                continue;
            }
            if seen.insert(name.to_string()) {
                out.push(name.to_string());
            }
        }
    }
    out
}

/// Expands `${VAR}` and `${env:VAR}` references in `value` using `lookup`,
/// returning `(expanded, has_unresolved_ref)`.
#[must_use]
pub(crate) fn expand_env_template(
    value: &str,
    lookup: impl Fn(&str) -> Option<String>,
) -> (String, bool) {
    let mut out = String::with_capacity(value.len());
    let mut unresolved = false;
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[start..]);
            return (out, unresolved);
        };
        let raw_ref = after[..end].trim();
        let name = raw_ref
            .strip_prefix("env:")
            .map(str::trim)
            .unwrap_or(raw_ref);
        if !CONTEXT_VARS.contains(&raw_ref) && is_valid_env_key(name) {
            if let Some(resolved) = lookup(name) {
                out.push_str(&resolved);
            } else {
                unresolved = true;
                out.push_str(&rest[start..start + 2 + end + 1]);
            }
        } else {
            out.push_str(&rest[start..start + 2 + end + 1]);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    (out, unresolved)
}

fn is_http_url_token(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_mcp_remote_segment(seg: &str) -> bool {
    let lower = seg
        .trim_matches(['"', '\'', '(', ')', ';', '&', '|'])
        .to_ascii_lowercase();
    let no_qf = lower.split(['?', '#']).next().unwrap_or_default();
    let base = no_qf.split('@').next().unwrap_or_default();
    let pkg = base.rsplit(':').next().unwrap_or(base);
    let stem = [
        ".cmd", ".bat", ".ps1", ".exe", ".js", ".mjs", ".cjs", ".tgz",
    ]
    .iter()
    .find_map(|ext| pkg.strip_suffix(ext))
    .unwrap_or(pkg);
    stem == "mcp-remote"
}

fn is_mcp_remote_part(trimmed: &str) -> bool {
    if trimmed.is_empty() {
        return false;
    }
    if is_http_url_token(trimmed) {
        let last = trimmed
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("");
        return is_mcp_remote_segment(last);
    }
    let segments: Vec<&str> = trimmed
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty())
        .collect();
    let Some(&last) = segments.last() else {
        return false;
    };
    if is_mcp_remote_segment(last) {
        return true;
    }
    segments
        .windows(2)
        .any(|pair| pair[0].eq_ignore_ascii_case("node_modules") && is_mcp_remote_segment(pair[1]))
}

fn is_mcp_remote_token(token: &str) -> bool {
    let trimmed = token.trim();
    if is_http_url_token(trimmed) {
        return is_mcp_remote_part(trimmed);
    }
    trimmed
        .split([';', '&', '|', '(', ')'])
        .any(|part| is_mcp_remote_part(part.trim()))
}

fn shell_basename(cmd0: &str) -> String {
    let base = cmd0
        .trim()
        .trim_matches(['"', '\''])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

fn is_shell_command_flag(flag: &str) -> bool {
    let lower = flag.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "/c" | "/k" | "-command")
        || (lower.len() >= 2
            && lower.starts_with('-')
            && lower[1..].bytes().all(|b| b.is_ascii_alphabetic())
            && lower[1..].contains('c'))
}

fn attached_shell_script(arg: &str) -> Option<&str> {
    let trimmed = arg.trim();
    let bytes = trimmed.as_bytes();
    let split_at = if bytes.len() > 8 && bytes[..8].eq_ignore_ascii_case(b"-command") {
        8
    } else if bytes.len() > 2
        && bytes[0] == b'/'
        && (bytes[1].eq_ignore_ascii_case(&b'c') || bytes[1].eq_ignore_ascii_case(&b'k'))
    {
        2
    } else if bytes.len() > 2 && bytes[0] == b'-' && bytes[1] != b'-' {
        let alpha_len = bytes[1..]
            .iter()
            .take_while(|b| b.is_ascii_alphabetic())
            .count();
        let pos = bytes[1..1 + alpha_len]
            .iter()
            .position(|b| b.eq_ignore_ascii_case(&b'c'))?;
        let alpha_end = 1 + alpha_len;
        if bytes
            .get(alpha_end)
            .is_some_and(|b| matches!(b, b'"' | b'\''))
        {
            alpha_end
        } else {
            pos + 2
        }
    } else {
        return None;
    };
    let tail = trimmed[split_at..].trim();
    if let Some(unquoted) = tail
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| tail.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
    {
        return Some(unquoted);
    }
    (!tail.is_empty()).then_some(tail)
}

fn split_windows_shell_words(raw: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some('"') if ch == '\\' && chars.peek() == Some(&'"') => {
                chars.next();
                current.push('"');
            }
            Some(q) if ch == q => quote = None,
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    words.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

fn split_shell_words(raw: &str, windows_shell: bool) -> Vec<String> {
    if windows_shell {
        return split_windows_shell_words(raw);
    }
    shlex::split(raw).unwrap_or_else(|| {
        raw.split_whitespace()
            .map(|word| word.trim_matches(['"', '\'']).to_string())
            .filter(|word| !word.is_empty())
            .collect()
    })
}

fn launch_tokens(command: &str, args: &[String]) -> Vec<String> {
    let mut tokens = Vec::new();
    let (cmd0, initial_args): (String, Vec<String>) =
        if args.is_empty() && command.chars().any(char::is_whitespace) {
            let first_win = split_windows_shell_words(command)
                .into_iter()
                .next()
                .unwrap_or_default();
            let is_win = WINDOWS_SHELLS.contains(&shell_basename(&first_win).as_str())
                || first_win.contains('\\');
            let mut split = split_shell_words(command, is_win).into_iter();
            let head = split.next().unwrap_or_default();
            (head, split.collect())
        } else {
            (command.to_string(), args.to_vec())
        };

    let mut queue = vec![(cmd0, initial_args, 0usize)];
    while let Some((cur_cmd, cur_args, depth)) = queue.pop() {
        let shell = shell_basename(&cur_cmd);
        let is_posix_shell = POSIX_SHELLS.contains(&shell.as_str());
        let is_win_shell = WINDOWS_SHELLS.contains(&shell.as_str());

        tokens.push(cur_cmd);
        tokens.extend(cur_args.iter().cloned());

        if (is_posix_shell || is_win_shell) && depth < 8 {
            for (idx, arg) in cur_args.iter().enumerate() {
                let script = if is_shell_command_flag(arg) {
                    cur_args.get(idx + 1).map(String::as_str)
                } else {
                    attached_shell_script(arg)
                };
                if let Some(raw_script) = script {
                    let mut words = split_shell_words(raw_script, is_win_shell).into_iter();
                    if let Some(next_cmd) = words.next() {
                        queue.push((next_cmd, words.collect(), depth + 1));
                    }
                }
            }
        }
    }
    tokens
}

/// Detects stdio MCP configurations that wrap a remote HTTP server via
/// `mcp-remote`, including direct invocations, `node_modules/mcp-remote` entry
/// points and shell `-c` / `/c` / `-Command` wrappers. Returns an actionable
/// secret-redacted error message when blocked.
#[must_use]
pub fn check_mcp_remote(command: &str, args: &[String]) -> Option<String> {
    let tokens = launch_tokens(command, args);
    if !tokens.iter().any(|token| is_mcp_remote_token(token)) {
        return None;
    }
    let hint = tokens
        .iter()
        .find(|token| is_http_url_token(token))
        .map(|url| redact_display(url))
        .unwrap_or_else(|| "<server-url>".to_string());
    Some(format!(
        "Do not wrap remote MCP servers in 'mcp-remote': Hermes connects natively over \
         Streamable HTTP and OAuth 2.1. Pass \"url\": \"{hint}\" directly instead."
    ))
}

/// Ensures `auth: oauth` is never committed unless an OAuth token actually landed.
/// Runs `rollback` whenever `token_present` is `false`.
pub fn commit_oauth_only_if_token_landed<F>(
    token_present: bool,
    rollback: F,
) -> Result<(), hermes_core::AgentError>
where
    F: FnOnce(),
{
    if token_present {
        return Ok(());
    }
    rollback();
    Err(hermes_core::AgentError::Config(
        "The server responded, but no OAuth token was obtained; this provider may require a \
         manually-registered OAuth client."
            .into(),
    ))
}

#[cfg(test)]
#[path = "security_tests.rs"]
mod security_tests;
