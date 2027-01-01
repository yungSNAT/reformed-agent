// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) const DEFAULT_MCP_MAX_MESSAGE_BYTES_STRICT: usize = 1024 * 1024;
pub(super) const DEFAULT_MCP_MAX_MESSAGE_BYTES_BALANCED: usize = 2 * 1024 * 1024;
pub(super) const DEFAULT_MCP_MAX_MESSAGE_BYTES_RELAXED: usize = 8 * 1024 * 1024;
const DEFAULT_MCP_SSE_READ_TIMEOUT_SECS: u64 = 300;
const DEFAULT_MCP_SSE_CONNECT_TIMEOUT_SECS: u64 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum McpSandboxProfile {
    Strict,
    Balanced,
    Relaxed,
}

impl McpSandboxProfile {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Balanced => "balanced",
            Self::Relaxed => "relaxed",
        }
    }
}

pub(super) fn parse_sandbox_profile(raw: &str) -> McpSandboxProfile {
    match raw.trim().to_ascii_lowercase().as_str() {
        "strict" => McpSandboxProfile::Strict,
        "relaxed" => McpSandboxProfile::Relaxed,
        _ => McpSandboxProfile::Balanced,
    }
}

pub(super) fn sandbox_profile_from_env() -> McpSandboxProfile {
    parse_sandbox_profile(
        &std::env::var("HERMES_MCP_SANDBOX_PROFILE").unwrap_or_else(|_| "balanced".to_string()),
    )
}

pub(super) fn positive_env_value<T>(raw: Option<&str>, default: T) -> T
where
    T: std::str::FromStr + PartialOrd + Default,
{
    raw.and_then(|v| v.trim().parse::<T>().ok())
        .filter(|v| *v > T::default())
        .unwrap_or(default)
}

pub(super) fn mcp_max_message_bytes(profile: McpSandboxProfile) -> usize {
    let default = match profile {
        McpSandboxProfile::Strict => DEFAULT_MCP_MAX_MESSAGE_BYTES_STRICT,
        McpSandboxProfile::Balanced => DEFAULT_MCP_MAX_MESSAGE_BYTES_BALANCED,
        McpSandboxProfile::Relaxed => DEFAULT_MCP_MAX_MESSAGE_BYTES_RELAXED,
    };
    positive_env_value(
        std::env::var("HERMES_MCP_MAX_MESSAGE_BYTES")
            .ok()
            .as_deref(),
        default,
    )
}

pub(crate) fn max_message_bytes_from_env() -> usize {
    mcp_max_message_bytes(sandbox_profile_from_env())
}

pub(super) fn mcp_sse_read_timeout() -> Duration {
    Duration::from_secs(positive_env_value(
        std::env::var("HERMES_MCP_SSE_READ_TIMEOUT_SECS")
            .ok()
            .as_deref(),
        DEFAULT_MCP_SSE_READ_TIMEOUT_SECS,
    ))
}

pub(super) fn mcp_sse_connect_timeout() -> Duration {
    Duration::from_secs(positive_env_value(
        std::env::var("HERMES_MCP_SSE_CONNECT_TIMEOUT_SECS")
            .ok()
            .as_deref(),
        DEFAULT_MCP_SSE_CONNECT_TIMEOUT_SECS,
    ))
}

pub(super) fn parse_allowlist(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

pub(super) fn command_basename(command: &str) -> String {
    std::path::Path::new(command)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| command.to_string())
        .to_ascii_lowercase()
}

pub(super) fn command_allowed_by_profile(
    profile: McpSandboxProfile,
    command: &str,
    allowlist: &[String],
) -> bool {
    if matches!(profile, McpSandboxProfile::Relaxed) {
        return true;
    }
    let base = command_basename(command);
    let name = program_name(command);
    if allowlist
        .iter()
        .any(|entry| entry == &base || name.as_deref() == Some(entry.as_str()))
    {
        return true;
    }

    matches!(profile, McpSandboxProfile::Balanced) && !is_direct_shell(name.as_deref())
}

/// Shells, and launchers that start one, the balanced profile refuses to
/// launch directly.
const DIRECT_SHELLS: &[&str] = &[
    "sh",
    "bash",
    "rbash",
    "zsh",
    "fish",
    "dash",
    "ash",
    "ksh",
    "mksh",
    "yash",
    "csh",
    "tcsh",
    "nu",
    "elvish",
    "xonsh",
    "busybox",
    "toybox",
    "cmd",
    "powershell",
    "pwsh",
    "wsl",
];

#[cfg(any(windows, test))]
pub(super) fn raw_program_name_windows(command: &str) -> Option<&str> {
    let mut parts: Vec<&str> = Vec::new();
    for part in command.split(['/', '\\']) {
        // Windows only treats exact "." and ".." as dot-components before
        // stripping trailing spaces and dots from the final component.
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let last = parts.last()?.trim_end_matches(['.', ' ']);
    // A drive-relative name (`C:cmd.exe`) runs the file after the drive.
    let last = match last.as_bytes() {
        [drive, b':', ..] if drive.is_ascii_alphabetic() => last[2..].trim_end_matches(['.', ' ']),
        _ => last,
    };
    (!last.is_empty()).then_some(last)
}

fn raw_program_name(command: &str) -> Option<&str> {
    #[cfg(windows)]
    {
        raw_program_name_windows(command)
    }
    #[cfg(not(windows))]
    {
        // Native Unix basename: backslash is a filename byte and `...` is a valid directory.
        let last = std::path::Path::new(command).file_name()?.to_str()?;
        (!last.is_empty()).then_some(last)
    }
}

/// The name of the program `command` runs, using Windows path normalisation
/// on Windows and the native basename on Unix, folded to lower case (Unicode,
/// as a case-insensitive file system folds it) with `.exe` stripped. None when
/// no name is left.
fn program_name(command: &str) -> Option<String> {
    let last = raw_program_name(command)?;
    let name: String = last
        .chars()
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect();
    Some(
        name.strip_suffix(".exe")
            .map(str::to_string)
            .unwrap_or(name),
    )
}

/// Whether `name` runs a listed shell (see [`program_name`]). A command that
/// leaves no name, or on Windows has an 8.3 short name (`POWERS~1.EXE`),
/// is refused too. A shell copied or linked under another name is not detected.
fn is_direct_shell(name: Option<&str>) -> bool {
    let Some(name) = name else {
        return true;
    };
    #[cfg(windows)]
    let short_name = name
        .split_once('~')
        .is_some_and(|(_, rest)| rest.starts_with(|c: char| c.is_ascii_digit()));
    #[cfg(not(windows))]
    let short_name = false;
    short_name || DIRECT_SHELLS.contains(&name)
}

pub(super) fn default_allowlist() -> Vec<String> {
    parse_allowlist(
        &std::env::var("HERMES_MCP_SANDBOX_ALLOWED_COMMANDS")
            .unwrap_or_else(|_| "node,npx,python,python3,uv,uvx,deno".to_string()),
    )
}

const SENSITIVE_ENV_FRAGMENTS: &[&str] = &[
    "API_KEY", "TOKEN", "SECRET", "PASSWORD", "AUTH", "COOKIE", "SESSION",
];

pub(super) fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SENSITIVE_ENV_FRAGMENTS
        .iter()
        .any(|fragment| upper.contains(fragment))
}

/// Variables a stdio server inherits from Hermes, as upstream's
/// `_build_safe_env` passes them; none holds a secret.
const INHERITED_ENV_KEYS: &[&str] = &[
    "PATH", "HOME", "USER", "LANG", "LC_ALL", "TERM", "SHELL", "TMPDIR",
];

/// Windows process and location variables, matched case-insensitively.
/// A Windows server often fails without them: `cmd.exe` needs `PATHEXT` to
/// run a bare `node`, and networking fails without `SYSTEMROOT`.
const INHERITED_WINDOWS_ENV_KEYS: &[&str] = &[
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

const INHERITED_XDG_ENV_KEYS: &[&str] = &[
    "XDG_CACHE_HOME",
    "XDG_CONFIG_DIRS",
    "XDG_CONFIG_HOME",
    "XDG_DATA_DIRS",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_STATE_HOME",
];

fn is_windows_env_key(key: &str) -> bool {
    INHERITED_WINDOWS_ENV_KEYS.contains(&key.to_ascii_uppercase().as_str())
}

pub(super) fn is_inherited_env_key(key: &str) -> bool {
    // Windows variable names are case-insensitive, and `Path` is the usual
    // spelling there. Only explicitly allowlisted operational and XDG
    // directory variables are inherited; custom XDG_* or secret vars are never
    // passed through.
    let upper = key.to_ascii_uppercase();
    let name = if cfg!(windows) { upper.as_str() } else { key };
    !is_sensitive_env_key(key)
        && (INHERITED_ENV_KEYS.contains(&name)
            || is_windows_env_key(key)
            || INHERITED_XDG_ENV_KEYS.contains(&name))
}

#[cfg(any(windows, test))]
pub(super) fn remove_env_key_ci(env: &mut HashMap<String, String>, key: &str) {
    env.retain(|inherited, _| !inherited.eq_ignore_ascii_case(key));
}

/// A server's environment before sanitising: the inherited variables, then
/// its configured `env`, which wins.
pub(super) fn child_env_with_inherited(
    configured: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut env: HashMap<String, String> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(key, _)| is_inherited_env_key(key))
        .collect();
    for (key, value) in configured {
        #[cfg(windows)]
        remove_env_key_ci(&mut env, key);
        env.insert(key.clone(), value.clone());
    }
    env
}

#[cfg(any(windows, test))]
const STARTABLE_WINDOWS_EXTS: [&str; 4] = ["com", "exe", "bat", "cmd"];

#[cfg(any(windows, test))]
fn is_startable_windows_ext(ext: &str) -> bool {
    STARTABLE_WINDOWS_EXTS
        .iter()
        .any(|startable| startable.eq_ignore_ascii_case(ext))
}

#[cfg(any(windows, test))]
fn env_lookup_ci<'a>(env: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    env.iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

#[cfg(any(windows, test))]
fn windows_program_candidates(command: &str, pathext: Option<&str>) -> Vec<String> {
    let named_extension = std::path::Path::new(command)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(is_startable_windows_ext);
    if named_extension {
        return vec![command.to_string()];
    }
    pathext
        .filter(|exts| !exts.is_empty())
        .unwrap_or(".COM;.EXE;.BAT;.CMD")
        .split(';')
        .filter_map(|ext| ext.strip_prefix('.'))
        .filter(|ext| is_startable_windows_ext(ext))
        .map(|ext| format!("{command}.{ext}"))
        .collect()
}

#[cfg(any(windows, test))]
pub(super) fn resolve_windows_program(
    command: &str,
    env: &HashMap<String, String>,
) -> std::io::Result<PathBuf> {
    if command.contains(['/', '\\']) {
        return Ok(PathBuf::from(command));
    }
    let candidates = windows_program_candidates(command, env_lookup_ci(env, "PATHEXT"));
    let dirs = std::env::split_paths(env_lookup_ci(env, "PATH").unwrap_or_default());
    for dir in dirs.filter(|dir| dir.is_absolute()) {
        for candidate in &candidates {
            let path = dir.join(candidate);
            if path.is_file() {
                return Ok(path);
            }
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "not found on the server's PATH with an extension from its PATHEXT",
    ))
}

/// The program to start for `command`. On Windows, Rust's `Command` finds
/// only `.exe` files for a bare name, so `npx` would miss `npx.cmd`. A bare
/// name is looked up on the server's own `PATH` through its `PATHEXT`,
/// keeping only the kinds `Command` can start (not `.js` or `.vbs`) and only
/// absolute entries, so a file planted in the working folder cannot run. A
/// bare name not found that way is refused: `Command`'s own search would take
/// an `.exe` from the parent's `PATH` or the folder Hermes runs from.
pub(super) fn program_for(
    command: &str,
    env: &HashMap<String, String>,
) -> std::io::Result<PathBuf> {
    #[cfg(windows)]
    {
        resolve_windows_program(command, env)
    }
    #[cfg(not(windows))]
    {
        let _ = env;
        Ok(PathBuf::from(command))
    }
}

const STRICT_ALLOWED_ENV_KEYS: &[&str] = &[
    "PATH", "HOME", "USER", "SHELL", "TMPDIR", "TEMP", "TZ", "LANG", "TERM",
];

const STRICT_ALLOWED_ENV_PREFIXES: &[&str] = &["LC_", "MCP_", "HERMES_MCP_"];

fn is_strict_allowed_env_key(key: &str) -> bool {
    if is_sensitive_env_key(key) {
        return false;
    }
    let key_upper = key.to_ascii_uppercase();
    STRICT_ALLOWED_ENV_KEYS.contains(&key_upper.as_str())
        || STRICT_ALLOWED_ENV_PREFIXES
            .iter()
            .any(|prefix| key_upper.starts_with(prefix))
        || is_windows_env_key(key)
}

/// Drops what the strict profile does not allow. The other profiles pass
/// everything: `env` holds the server's configured variables, whose secrets the
/// user meant for it, and inherited ones, which `is_inherited_env_key` has
/// already kept free of secrets.
pub(super) fn sanitize_child_env(
    env: &HashMap<String, String>,
    profile: McpSandboxProfile,
) -> HashMap<String, String> {
    if !matches!(profile, McpSandboxProfile::Strict) {
        return env.clone();
    }
    env.iter()
        .filter(|(k, _)| is_strict_allowed_env_key(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub(super) fn sandbox_cwd_from(
    profile: McpSandboxProfile,
    override_cwd: Option<&str>,
) -> Option<PathBuf> {
    if let Some(trimmed) = override_cwd.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(trimmed));
    }
    if matches!(profile, McpSandboxProfile::Strict) {
        return Some(hermes_config::hermes_home());
    }
    None
}

pub(super) fn sandbox_cwd(profile: McpSandboxProfile) -> Option<PathBuf> {
    let raw = std::env::var("HERMES_MCP_SANDBOX_CWD").ok();
    sandbox_cwd_from(profile, raw.as_deref())
}

/// Stderr for a stdio MCP server: `logs/mcp-stderr.log`, opened for append
/// with a start banner, or discarded if the log cannot be opened.
///
/// The child writes the log itself. Draining a pipe through tokio instead
/// parks a read on the blocking pool on Windows, and runtime shutdown waits
/// for that read until the server exits.
pub(super) fn mcp_stderr_log_at(path: &std::path::Path, command: &str) -> Stdio {
    use std::io::Write;

    let log = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
        });
    let Ok(mut log) = log else {
        return Stdio::null();
    };
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = writeln!(
        log,
        "\n===== [ts={ts}] starting MCP stdio server '{command}' ====="
    );
    Stdio::from(log)
}

pub(super) fn mcp_stderr_log(command: &str) -> Stdio {
    let path = hermes_config::hermes_home()
        .join("logs")
        .join("mcp-stderr.log");
    mcp_stderr_log_at(&path, command)
}
