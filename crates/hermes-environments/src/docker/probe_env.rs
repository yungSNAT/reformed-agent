//! Minimal allowlisted environment for `docker` CLI invocations and probes.
//!
//! Docker commands and daemon probes need host paths, locale, XDG base
//! directories, and non-secret Docker daemon client configuration rather than
//! parent process API keys, tokens, or unrelated credentials.

use std::ffi::OsStr;
use std::ffi::OsString;

use tokio::process::Command as TokioCommand;

/// Base OS, locale, and XDG variables needed to run native binaries.
pub(super) const PROBE_BASE_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "TMP",
    "TEMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TERM",
    "USER",
    "LOGNAME",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_STATE_HOME",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    "COMSPEC",
    "PATHEXT",
    "PROGRAMDATA",
    "PROGRAMFILES",
];

/// Non-secret Docker CLI routing, trust policy and TLS settings.
///
/// Secret-bearing variables such as `DOCKER_AUTH_CONFIG`, `DOCKER_PASSWORD`,
/// `DOCKER_TOKEN`, content-trust passphrases and the SSH agent socket are
/// intentionally excluded. SSH contexts must authenticate without an agent.
pub(super) const DOCKER_CLIENT_ENV_KEYS: &[&str] = &[
    "DOCKER_HOST",
    "DOCKER_CONFIG",
    "DOCKER_CONTEXT",
    "DOCKER_TLS",
    "DOCKER_TLS_VERIFY",
    "DOCKER_CONTENT_TRUST",
    "DOCKER_CONTENT_TRUST_SERVER",
    "DOCKER_CERT_PATH",
    "DOCKER_API_VERSION",
    "DOCKER_DEFAULT_PLATFORM",
    "DOCKER_CLI_HINTS",
];

pub(super) fn env_key_matches(key: &str, allowed: &str, ignore_ascii_case: bool) -> bool {
    if ignore_ascii_case {
        key.eq_ignore_ascii_case(allowed)
    } else {
        key == allowed
    }
}

/// Returns whether `key` is permitted in the minimal `docker` subprocess environment.
pub(super) fn is_allowed_docker_probe_env_key(key: &str, ignore_ascii_case: bool) -> bool {
    PROBE_BASE_ENV_KEYS
        .iter()
        .chain(DOCKER_CLIENT_ENV_KEYS.iter())
        .any(|allowed| env_key_matches(key, allowed, ignore_ascii_case))
}

fn is_allowed_os_key(key: &OsStr, ignore_ascii_case: bool) -> bool {
    key.to_str()
        .is_some_and(|name| is_allowed_docker_probe_env_key(name, ignore_ascii_case))
}

/// Filters `vars` down to the minimal allowlisted environment for `docker` invocations.
pub(super) fn docker_probe_env_from<I, K, V>(
    vars: I,
    ignore_ascii_case: bool,
) -> Vec<(OsString, OsString)>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<OsString>,
    V: Into<OsString>,
{
    vars.into_iter()
        .map(|(key, value)| (key.into(), value.into()))
        .filter(|(key, _)| is_allowed_os_key(key, ignore_ascii_case))
        .collect()
}

/// Collects the minimal allowlisted `docker` environment from the current process.
pub(super) fn docker_probe_base_env() -> Vec<(OsString, OsString)> {
    docker_probe_env_from(std::env::vars_os(), cfg!(windows))
}

/// Clears inherited parent variables on `command` and applies only the minimal
/// allowlisted `docker` environment.
pub(super) fn apply_docker_probe_env(command: &mut TokioCommand) {
    let preserved = docker_probe_base_env();
    command.env_clear().envs(preserved);
}
