// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Runtime availability checks for terminal-backed tools.
//!
//! These checks mirror the upstream terminal requirements gate without making
//! tool discovery crash or block indefinitely. They are deliberately scoped to
//! terminal-backed tools; Rust `execute_code` is local and withheld at registration.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use hermes_config::managed_gateway::{
    has_direct_modal_credentials, is_managed_tool_gateway_ready, managed_nous_tools_enabled,
    resolve_modal_backend_state, ModalMode, ResolveOptions, SelectedBackend,
};
use hermes_core::subprocess::CommandNoWindowExt;

const REQUIREMENT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const REQUIREMENT_CACHE_TTL: Duration = Duration::from_secs(5);

/// Minimal system and container-probe environment allowlist forwarded to
/// executable availability probes. Parent API keys, tokens, and cloud
/// credentials are never inherited.
const SAFE_PROBE_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "USERPROFILE",
    "SYSTEMROOT",
    "WINDIR",
    "PATHEXT",
    "TMP",
    "TEMP",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NUMERIC",
    "LC_TIME",
    "XDG_RUNTIME_DIR",
    "DOCKER_HOST",
    "DOCKER_TLS",
    "DOCKER_TLS_VERIFY",
    "DOCKER_CERT_PATH",
    "DOCKER_CONFIG",
    "DOCKER_CONTEXT",
    "CONTAINER_HOST",
    "SSH_AUTH_SOCK",
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "NO_PROXY",
    "no_proxy",
];

#[derive(Debug, Clone)]
struct CachedReport {
    fingerprint: String,
    checked_at: Instant,
    report: TerminalRequirementReport,
}

static REQUIREMENT_CACHE: OnceLock<Mutex<Option<CachedReport>>> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalRequirementReport {
    pub backend: String,
    pub available: bool,
    pub reason: Option<String>,
}

impl TerminalRequirementReport {
    fn ok(backend: impl Into<String>) -> Self {
        Self {
            backend: backend.into(),
            available: true,
            reason: None,
        }
    }

    fn unavailable(backend: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            backend: backend.into(),
            available: false,
            reason: Some(reason.into()),
        }
    }
}

pub fn check_terminal_requirements() -> bool {
    terminal_requirements_report().available
}

pub fn terminal_requirements_report() -> TerminalRequirementReport {
    let fingerprint = requirement_fingerprint();
    let cache = REQUIREMENT_CACHE.get_or_init(|| Mutex::new(None));
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.as_ref() {
            if cached.fingerprint == fingerprint
                && cached.checked_at.elapsed() < REQUIREMENT_CACHE_TTL
            {
                return cached.report.clone();
            }
        }
    }

    let report = terminal_requirements_report_uncached();
    *cache.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedReport {
        fingerprint,
        checked_at: Instant::now(),
        report: report.clone(),
    });
    report
}

fn terminal_requirements_report_uncached() -> TerminalRequirementReport {
    let backend = env_nonempty("TERMINAL_ENV")
        .unwrap_or_else(|| "local".to_string())
        .trim()
        .to_ascii_lowercase();
    match backend.as_str() {
        "" | "local" => TerminalRequirementReport::ok("local"),
        "docker" => check_command_backend(
            "docker",
            &["docker"],
            &["version"],
            "Docker executable not found in PATH or common install locations",
        ),
        "singularity" | "apptainer" => check_command_backend(
            "singularity",
            &["apptainer", "singularity"],
            &["--version"],
            "Apptainer/Singularity executable not found in PATH",
        ),
        "ssh" => check_ssh_requirements(),
        "modal" => check_modal_requirements(),
        "daytona" => check_daytona_requirements(),
        "chronovm" => check_chronovm_requirements(),
        "vercel_sandbox" => TerminalRequirementReport::unavailable(
            "vercel_sandbox",
            "Vercel Sandbox is not available in the Rust terminal runtime; choose local, docker, ssh, daytona, modal, singularity, or chronovm.",
        ),
        other => TerminalRequirementReport::unavailable(
            other,
            format!(
                "Unknown TERMINAL_ENV '{other}'. Use one of: local, docker, singularity, modal, daytona, chronovm, ssh."
            ),
        ),
    }
}

fn requirement_fingerprint() -> String {
    [
        "TERMINAL_ENV",
        "TERMINAL_MODAL_MODE",
        "TERMINAL_SSH_HOST",
        "TERMINAL_SSH_USER",
        "DAYTONA_API_KEY",
        "CHRONOVM_API_KEY",
        "CHRONOVM_SANDBOX_ID",
        "MODAL_TOKEN_ID",
        "MODAL_TOKEN_SECRET",
        "HOME",
        "USERPROFILE",
        "HERMES_ENABLE_NOUS_MANAGED_TOOLS",
        "TOOL_GATEWAY_USER_TOKEN",
        "TOOL_GATEWAY_DOMAIN",
        "TOOL_GATEWAY_SCHEME",
        "MODAL_GATEWAY_URL",
        "PATH",
        "DOCKER_CONTEXT",
        "DOCKER_HOST",
        "DOCKER_TLS",
        "DOCKER_TLS_VERIFY",
        "DOCKER_CERT_PATH",
        "DOCKER_CONFIG",
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "NO_PROXY",
        "no_proxy",
    ]
    .into_iter()
    .map(|key| format!("{key}={}", env::var(key).unwrap_or_default()))
    .collect::<Vec<_>>()
    .join("\n")
}

fn check_command_backend(
    backend: &str,
    executable_names: &[&str],
    probe_args: &[&str],
    missing_message: &str,
) -> TerminalRequirementReport {
    let Some(executable) = find_executable(executable_names) else {
        return TerminalRequirementReport::unavailable(backend, missing_message);
    };
    if command_success_with_timeout(&executable, probe_args, REQUIREMENT_COMMAND_TIMEOUT) {
        TerminalRequirementReport::ok(backend)
    } else {
        TerminalRequirementReport::unavailable(
            backend,
            format!(
                "{} requirement probe failed or timed out: {} {}",
                backend,
                executable.display(),
                probe_args.join(" ")
            ),
        )
    }
}

fn check_ssh_requirements() -> TerminalRequirementReport {
    let host = env_nonempty("TERMINAL_SSH_HOST");
    let user = env_nonempty("TERMINAL_SSH_USER");
    if host.is_none() || user.is_none() {
        return TerminalRequirementReport::unavailable(
            "ssh",
            "SSH backend selected but TERMINAL_SSH_HOST and TERMINAL_SSH_USER are not both set. Configure both or switch TERMINAL_ENV to 'local'.",
        );
    }
    TerminalRequirementReport::ok("ssh")
}

fn check_modal_requirements() -> TerminalRequirementReport {
    let modal_mode = env_nonempty("TERMINAL_MODAL_MODE");
    let has_direct = has_direct_modal_credentials();
    let managed_ready = is_managed_tool_gateway_ready("modal", ResolveOptions::default());
    let state = resolve_modal_backend_state(modal_mode.as_deref(), has_direct, managed_ready);

    if matches!(
        state.selected_backend,
        Some(SelectedBackend::Managed | SelectedBackend::Direct)
    ) {
        return TerminalRequirementReport::ok("modal");
    }
    let reason = modal_unavailable_reason(
        state.mode,
        state.managed_mode_blocked,
        managed_nous_tools_enabled(),
    );
    TerminalRequirementReport::unavailable("modal", reason)
}

fn modal_unavailable_reason(
    mode: ModalMode,
    managed_mode_blocked: bool,
    managed_enabled: bool,
) -> String {
    match mode {
        ModalMode::Managed if managed_mode_blocked => {
            "Modal backend selected with TERMINAL_MODAL_MODE=managed, but Nous Tool Gateway access is not currently available and no direct Modal credentials/config were found."
                .into()
        }
        ModalMode::Managed => {
            "Modal backend selected with TERMINAL_MODAL_MODE=managed, but the managed tool gateway is unavailable."
                .into()
        }
        ModalMode::Direct => {
            let hint = if managed_enabled { "managed/auto" } else { "auto" };
            format!(
                "Modal backend selected with TERMINAL_MODAL_MODE=direct, but no direct Modal credentials/config were found. Configure Modal or choose TERMINAL_MODAL_MODE={hint}."
            )
        }
        ModalMode::Auto if managed_enabled => {
            "Modal backend selected but no direct Modal credentials/config or managed tool gateway was found. Configure Modal, set up the managed gateway, or choose a different TERMINAL_ENV."
                .into()
        }
        ModalMode::Auto => {
            "Modal backend selected but no direct Modal credentials/config was found. Configure Modal or choose a different TERMINAL_ENV."
                .into()
        }
    }
}

fn check_daytona_requirements() -> TerminalRequirementReport {
    if env_nonempty("DAYTONA_API_KEY").is_some() {
        TerminalRequirementReport::ok("daytona")
    } else {
        TerminalRequirementReport::unavailable(
            "daytona",
            "Daytona backend selected but DAYTONA_API_KEY is not set.",
        )
    }
}

fn check_chronovm_requirements() -> TerminalRequirementReport {
    let has_key = env_nonempty("CHRONOVM_API_KEY").is_some();
    let has_sandbox = env_nonempty("CHRONOVM_SANDBOX_ID").is_some();
    if has_key && has_sandbox {
        TerminalRequirementReport::ok("chronovm")
    } else if !has_key {
        TerminalRequirementReport::unavailable(
            "chronovm",
            "ChronoVM backend selected but CHRONOVM_API_KEY is not set.",
        )
    } else {
        TerminalRequirementReport::unavailable(
            "chronovm",
            "ChronoVM backend selected but CHRONOVM_SANDBOX_ID is not set.",
        )
    }
}

/// The terminal backend the user chose (`TERMINAL_ENV`, then its alias
/// `TERMINAL_BACKEND`), or `None` for this machine.
pub fn non_local_terminal_backend() -> Option<String> {
    env_nonempty("TERMINAL_ENV")
        .or_else(|| env_nonempty("TERMINAL_BACKEND"))
        .map(|name| name.trim().to_string())
        .filter(|name| !name.eq_ignore_ascii_case("local"))
}

fn env_nonempty(key: &str) -> Option<String> {
    env::var(key).ok().filter(|value| !value.trim().is_empty())
}

fn find_executable(names: &[&str]) -> Option<PathBuf> {
    for name in names {
        let candidate = Path::new(name);
        if candidate.components().count() > 1 && is_executable(candidate) {
            return Some(candidate.to_path_buf());
        }

        if let Some(found) =
            find_on_path(name).or_else(|| first_executable(common_executable_locations(name)))
        {
            return Some(found);
        }
    }
    None
}

fn first_executable(candidates: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    candidates.into_iter().find(|path| is_executable(path))
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let paths = env::var_os("PATH")?;
    for dir in env::split_paths(&paths) {
        let candidate = dir.join(name);
        if is_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn common_executable_locations(name: &str) -> Vec<PathBuf> {
    match name {
        "docker" => vec![
            PathBuf::from("/usr/local/bin/docker"),
            PathBuf::from("/opt/homebrew/bin/docker"),
            PathBuf::from("/usr/bin/docker"),
            PathBuf::from("/Applications/Docker.app/Contents/Resources/bin/docker"),
            PathBuf::from("/Applications/OrbStack.app/Contents/MacOS/docker"),
        ],
        _ => Vec::new(),
    }
}

fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn env_key_matches(key: &str, allowed: &str, case_insensitive: bool) -> bool {
    if case_insensitive {
        key.eq_ignore_ascii_case(allowed)
    } else {
        key == allowed
    }
}

fn is_allowed_probe_env_key(key: &str, case_insensitive: bool) -> bool {
    SAFE_PROBE_ENV_KEYS
        .iter()
        .any(|allowed| env_key_matches(key, allowed, case_insensitive))
}

fn filter_probe_env<I>(vars: I, case_insensitive: bool) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (OsString, OsString)>,
{
    vars.into_iter()
        .filter(|(key, _)| {
            key.to_str()
                .is_some_and(|name| is_allowed_probe_env_key(name, case_insensitive))
        })
        .collect()
}

fn command_success_with_timeout(executable: &Path, args: &[&str], timeout: Duration) -> bool {
    let mut cmd = Command::new(executable);
    cmd.args(args)
        .env_clear()
        .envs(filter_probe_env(env::vars_os(), cfg!(windows)))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .suppress_windows_console();
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(_) => return false,
    };
    wait_child_with_timeout(&mut child, timeout)
}

fn wait_child_with_timeout(child: &mut Child, timeout: Duration) -> bool {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if started.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod parity_contract_tests {
    use super::tests;

    #[test]
    fn ssh_requires_host_and_user() {
        tests::verify_ssh_requires_host_and_user();
    }

    #[test]
    fn modal_managed_mode_requires_managed_gateway() {
        tests::verify_modal_managed_mode_requires_managed_gateway();
    }
}
