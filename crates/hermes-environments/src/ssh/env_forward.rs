//! Validation, escaping, and opt-out gating for SSH passthrough environment variables.

use std::collections::{BTreeMap, BTreeSet};

use hermes_core::subprocess_env::{
    normalize_env_passthrough_name, parse_subprocess_env_passthrough,
};

use crate::shell::{quote, quote_path};

/// Validate an environment variable name for SSH passthrough forwarding.
///
/// Rejects empty strings, names starting with a digit, non-identifier
/// characters (preventing OpenSSH option or shell injection), and Tier-1
/// restricted secret or control variables enforced by `hermes-core`.
#[must_use]
pub fn validate_ssh_env_name(raw: &str) -> Option<String> {
    let normalized = normalize_env_passthrough_name(raw)?;
    let valid_start = normalized
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_');
    valid_start.then_some(normalized)
}

/// Parse a whitespace-, comma-, colon-, or semicolon-delimited list of SSH
/// passthrough environment variable names, dropping invalid and restricted entries.
#[must_use]
pub fn parse_ssh_env_names(raw: &str) -> BTreeSet<String> {
    parse_subprocess_env_passthrough(raw)
        .into_iter()
        .filter_map(|name| validate_ssh_env_name(&name))
        .collect()
}

pub(crate) fn sanitize_env_names<I, S>(names: I) -> BTreeSet<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut sanitized = BTreeSet::new();
    for raw in names {
        match validate_ssh_env_name(raw.as_ref()) {
            Some(valid) => {
                sanitized.insert(valid);
            }
            None => {
                tracing::warn!("Ignoring invalid or restricted SSH passthrough env var name");
            }
        }
    }
    sanitized
}

pub(crate) fn sanitize_env_vars<I, K, V>(vars: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut sanitized = BTreeMap::new();
    for (raw_key, raw_value) in vars {
        let Some(valid_key) = validate_ssh_env_name(raw_key.as_ref()) else {
            tracing::warn!("Ignoring invalid or restricted SSH passthrough env var name");
            continue;
        };
        let value = raw_value.as_ref();
        if value.contains('\0') {
            tracing::warn!("Ignoring SSH passthrough env var {valid_key} with NUL byte");
            continue;
        }
        sanitized.insert(valid_key, value.to_owned());
    }
    sanitized
}

pub(crate) fn append_send_env_args(
    args: &mut Vec<String>,
    passthrough_enabled: bool,
    names: &BTreeSet<String>,
) {
    if !passthrough_enabled {
        return;
    }
    for name in names {
        args.push("-o".to_string());
        args.push(format!("SendEnv={name}"));
    }
}

pub(crate) fn build_export_prefix(
    passthrough_enabled: bool,
    vars: &BTreeMap<String, String>,
) -> Option<String> {
    if !passthrough_enabled || vars.is_empty() {
        return None;
    }
    let mut prefix = String::from("export");
    for (name, value) in vars {
        prefix.push(' ');
        prefix.push_str(name);
        prefix.push('=');
        prefix.push_str(&quote(value));
    }
    prefix.push_str("; ");
    Some(prefix)
}

pub(crate) fn build_remote_command(
    command: &str,
    workdir: Option<&str>,
    background: bool,
    background_shell_check: &str,
    export_prefix: Option<&str>,
) -> String {
    let mut remote_command = String::new();
    if background {
        remote_command.push_str(background_shell_check);
    }
    if let Some(prefix) = export_prefix {
        remote_command.push_str(prefix);
    }
    if let Some(dir) = workdir {
        remote_command.push_str("cd ");
        remote_command.push_str(&quote_path(dir));
        remote_command.push_str(" && ");
    }
    if background {
        // `-c` makes the whole command, not only its last part, the background
        // job; `$SHELL`, which sshd sets, keeps the login shell's syntax.
        remote_command.push_str("nohup \"$SHELL\" -c ");
        remote_command.push_str(&quote(command));
        remote_command.push_str(" >/dev/null 2>&1 &");
    } else {
        remote_command.push_str(command);
    }
    remote_command
}
