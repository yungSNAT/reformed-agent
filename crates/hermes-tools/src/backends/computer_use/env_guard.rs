// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Subprocess environment scrubbing and pipe helpers for `cua-driver`.
//!
//! `cua-driver` is a desktop automation helper process that only needs OS
//! runtime, display/accessibility session, and non-secret `CUA_*` variables.
//! Parent process secrets (LLM provider keys, cloud credentials, gateway
//! tokens, GitHub tokens, vault sessions) are cleared before spawning.

use std::collections::BTreeMap;
use std::ffi::OsString;

use serde_json::Value;
use tokio::process::Command;

use hermes_core::ToolError;

/// Exact variable names (compared ASCII case-insensitively) preserved from the
/// parent environment when spawning `cua-driver`.
const ALLOWED_EXACT_KEYS: &[&str] = &[
    // POSIX / cross-platform runtime
    "HOME",
    "LANG",
    "LC_ALL",
    "LOGNAME",
    "PATH",
    "SHELL",
    "TERM",
    "TMPDIR",
    "TZ",
    "USER",
    // Desktop display, XDG, and accessibility buses
    "AT_SPI_BUS_ADDRESS",
    "DBUS_SESSION_BUS_ADDRESS",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_DIRS",
    "XDG_CONFIG_HOME",
    "XDG_CURRENT_DESKTOP",
    "XDG_DATA_DIRS",
    "XDG_DATA_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
    "XDG_STATE_HOME",
    // Windows runtime and desktop shell
    "APPDATA",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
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
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TMP",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];

const SECRET_MARKERS: &[&str] = &[
    "API_KEY",
    "AUTH",
    "COOKIE",
    "CREDENTIAL",
    "PASSWD",
    "PASSWORD",
    "PRIVATE_KEY",
    "SECRET",
    "TOKEN",
];

fn has_secret_marker(upper_key: &str) -> bool {
    SECRET_MARKERS
        .iter()
        .any(|marker| upper_key.contains(marker))
}

/// Returns whether `key` is safe to pass to `cua-driver`.
#[must_use]
pub(super) fn is_allowed_cua_env_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    if ALLOWED_EXACT_KEYS.contains(&upper.as_str()) {
        return true;
    }
    (upper.starts_with("CUA_") || upper.starts_with("LC_")) && !has_secret_marker(&upper)
}

/// Filters `vars` through the `cua-driver` allowlist and forces driver
/// telemetry off.
#[must_use]
pub(super) fn collect_scrubbed_env<I, K, V>(vars: I) -> BTreeMap<String, OsString>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<OsString>,
{
    let mut env = BTreeMap::new();
    for (raw_key, raw_val) in vars {
        let key = raw_key.into();
        if is_allowed_cua_env_key(&key) {
            env.insert(key, raw_val.into());
        }
    }
    env.retain(|key, _| {
        !key.eq_ignore_ascii_case("CUA_DRIVER_TELEMETRY")
            && !key.eq_ignore_ascii_case("CUA_DRIVER_DISABLE_TELEMETRY")
    });
    env.insert("CUA_DRIVER_TELEMETRY".to_string(), OsString::from("off"));
    env.insert(
        "CUA_DRIVER_DISABLE_TELEMETRY".to_string(),
        OsString::from("1"),
    );
    env
}

/// Clears `cmd`'s inherited environment and installs only the scrubbed
/// allowlisted environment plus telemetry opt-outs.
pub(super) fn apply_scrubbed_env(cmd: &mut Command) {
    let parent_vars =
        std::env::vars_os().filter_map(|(key, val)| Some((key.into_string().ok()?, val)));
    let scrubbed = collect_scrubbed_env(parent_vars);
    cmd.env_clear();
    cmd.envs(scrubbed);
}

/// Extracts a piped stdio handle without panicking in production paths.
pub(super) fn take_piped<T>(pipe: Option<T>, name: &str) -> Result<T, ToolError> {
    pipe.ok_or_else(|| ToolError::ExecutionFailed(format!("cua-driver {name} pipe unavailable")))
}

/// Parses `cua-driver manifest` stdout into `(command, args)`.
pub(super) fn parse_manifest_invocation(
    driver_cmd: &str,
    default_arg: &str,
    stdout: &[u8],
) -> Option<(String, Vec<String>)> {
    let manifest: Value = serde_json::from_slice(stdout).ok()?;
    let invocation = manifest.get("mcp_invocation")?.as_object()?;
    let args = invocation
        .get("args")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|items| !items.is_empty())
        .unwrap_or_else(|| vec![default_arg.to_string()]);
    let command = invocation
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(driver_cmd)
        .to_string();
    Some((command, args))
}
