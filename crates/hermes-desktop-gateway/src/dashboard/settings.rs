// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Settings section on Status: 4 settings resolved between `config.yaml` and `.env` in the home
//! folder, plus whether either file was saved after `gateway.pid`.
//!
//! Never calls `load_config` or reads process variables for a setting: start-up copies file values
//! into this process's own environment. Only the 6 variable names in [`ENV_NAMES`] are kept from
//! `.env`; every other line is dropped here.

use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::Path;
use std::time::SystemTime;

use hermes_config::loader::{
    dotenv_assignment, sanitize_env_lines, strip_quotes, user_config_from_text,
};
use hermes_config::paths::gateway_pid_path_in;
use hermes_config::{GatewayConfig, TerminalBackendType};
use hermes_core::audit_ledger::open_regular_file_nonblocking;
use hermes_provider_runtime::DEFAULT_GATEWAY_MODEL;
use minijinja::{context, Value};
use serde::Serialize;

use super::jobs::one_line;

/// Maximum `config.yaml` size the Status page will read (1 MiB).
pub(super) const MAX_CONFIG_BYTES: u64 = 1 << 20;
/// Maximum `.env` size the Status page will read (64 KiB).
pub(super) const MAX_ENV_BYTES: u64 = 64 << 10;

/// The only `.env` variable names read into the Status page.
const ENV_NAMES: [&str; 6] = [
    "HERMES_MODEL",
    "TERMINAL_ENV",
    "TERMINAL_BACKEND",
    "TERMINAL_TIMEOUT",
    "HERMES_MAX_TURNS",
    "HERMES_MAX_TURNS_UNLIMITED",
];

#[derive(Serialize)]
struct SettingRow {
    label: &'static str,
    value: String,
    value_gateway_json: bool,
    source_kind: &'static str,
    env_name: Option<&'static str>,
    yaml_key: &'static str,
    yaml_value: Option<String>,
    invalid_number_env: Option<&'static str>,
    unused_terminal_backend: bool,
    always_note: Option<&'static str>,
}

impl SettingRow {
    fn new(
        label: &'static str,
        value: String,
        source_kind: &'static str,
        yaml_key: &'static str,
    ) -> Self {
        Self {
            label,
            value,
            value_gateway_json: false,
            source_kind,
            env_name: None,
            yaml_key,
            yaml_value: None,
            invalid_number_env: None,
            unused_terminal_backend: false,
            always_note: None,
        }
    }
}

/// Fail-closed existence check: treats `PermissionDenied` and broken symlinks as present.
pub(super) fn path_may_exist(path: &Path) -> bool {
    !matches!(path.symlink_metadata(), Err(err) if err.kind() == io::ErrorKind::NotFound)
}

/// Reads at most `limit` bytes from a regular file without blocking on pipes or devices.
/// Checks length before UTF-8 so a multi-byte character cut at `limit` reports `too_large`.
/// Returns the opened file's modified time to avoid re-statting by path.
pub(super) fn read_bounded(
    path: &Path,
    limit: u64,
) -> Result<(String, Option<SystemTime>), &'static str> {
    let file = match open_regular_file_nonblocking(path) {
        Ok(file) => file,
        Err(_) => {
            return if !path_may_exist(path) {
                Err("missing")
            } else {
                Err("unreadable")
            };
        }
    };
    let mtime = file.metadata().and_then(|meta| meta.modified()).ok();
    let mut buf = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut buf)
        .map_err(|_| "unreadable")?;
    if buf.len() as u64 > limit {
        return Err("too_large");
    }
    let text = String::from_utf8(buf).map_err(|_| "unreadable")?;
    Ok((text, mtime))
}

/// Reads and validates `config.yaml`, returning its unnormalised YAML value, typed config and mtime.
pub(super) fn read_config(
    home: &Path,
) -> Result<(serde_yaml::Value, GatewayConfig, Option<SystemTime>), &'static str> {
    let (text, mtime) = read_bounded(&home.join("config.yaml"), MAX_CONFIG_BYTES)?;
    let (raw, cfg) = user_config_from_text(&text).map_err(|_| "unreadable")?;
    Ok((raw, cfg, mtime))
}

/// Whether a managed settings directory contains `config.yaml` or `.env`.
pub(super) fn managed_dir_has_settings(dir: &Path) -> bool {
    path_may_exist(&dir.join("config.yaml")) || path_may_exist(&dir.join(".env"))
}

/// Matches the loader's key normalisation (`hermes_config::loader::env_name_key`).
fn canonical_env_key(key: &str) -> Option<&'static str> {
    let normalized = hermes_config::loader::env_name_key(key);
    ENV_NAMES.into_iter().find(|name| *name == normalized)
}

/// Extracts only [`ENV_NAMES`] from `.env` text. The last line for a name wins.
fn parse_env_settings(text: &str) -> BTreeMap<&'static str, String> {
    let sanitized = sanitize_env_lines(text);
    let mut out = BTreeMap::new();
    for line in sanitized.lines() {
        let Some((key, value)) = dotenv_assignment(line) else {
            continue;
        };
        let Some(name) = canonical_env_key(key) else {
            continue;
        };
        out.insert(name, strip_quotes(value.trim()).to_string());
    }
    out
}

fn yaml_non_null(raw: &serde_yaml::Value, path: &[&str]) -> bool {
    let mut cur = raw;
    for segment in path {
        let Some(next) = cur.as_mapping().and_then(|map| map.get(*segment)) else {
            return false;
        };
        cur = next;
    }
    !cur.is_null()
}

fn format_model(model: &str, gateway_json_hint: bool) -> (String, bool) {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        if gateway_json_hint {
            return ("Not set here. ".to_string(), true);
        }
        return (
            format!("None named. The gateway uses {DEFAULT_GATEWAY_MODEL}."),
            false,
        );
    }
    if trimmed.ends_with(':') {
        return ("A provider is named, but no model.".to_string(), false);
    }
    (one_line(model), false)
}

fn format_replaced_model(model: &str) -> String {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        "blank".to_string()
    } else if trimmed.ends_with(':') {
        "a provider with no model".to_string()
    } else {
        one_line(model)
    }
}

fn backend_label(backend: TerminalBackendType) -> &'static str {
    match backend {
        TerminalBackendType::Local => "Where the gateway runs (local)",
        TerminalBackendType::Docker => "In Docker (docker)",
        TerminalBackendType::Ssh => "On another computer, over SSH (ssh)",
        TerminalBackendType::Daytona => "In Daytona (daytona)",
        TerminalBackendType::Modal => "In Modal (modal)",
        TerminalBackendType::Singularity => "In Singularity (singularity)",
        TerminalBackendType::ChronoVm => "In ChronoVM (chronovm)",
    }
}

fn model_row(
    raw: &serde_yaml::Value,
    cfg: &GatewayConfig,
    env: &BTreeMap<&'static str, String>,
    gateway_json_exists: bool,
) -> SettingRow {
    const LABEL: &str = "Model";
    let yaml_set = yaml_non_null(raw, &["model"]);
    let yaml_model = cfg.model.as_deref();
    if let Some(env_model) = env.get("HERMES_MODEL") {
        // An explicit `HERMES_MODEL` overwrites `gateway.json`, so blank falls back to the default.
        let (value, value_gateway_json) = format_model(env_model, false);
        let replaces = yaml_set && yaml_model != Some(env_model.as_str());
        let mut row = SettingRow::new(
            LABEL,
            value,
            if replaces { "env_replaces" } else { "env" },
            "model",
        );
        row.value_gateway_json = value_gateway_json;
        row.env_name = Some("HERMES_MODEL");
        row.yaml_value = replaces.then(|| format_replaced_model(yaml_model.unwrap_or("")));
        row.always_note = Some("model_chat");
        return row;
    }
    // `gateway.json` can only supply a model when neither `.env` nor `config.yaml` sets one.
    let (value, value_gateway_json) = format_model(
        yaml_model.unwrap_or(""),
        gateway_json_exists && yaml_model.is_none(),
    );
    let mut row = SettingRow::new(
        LABEL,
        value,
        if yaml_set { "yaml" } else { "default" },
        "model",
    );
    row.value_gateway_json = value_gateway_json;
    row.always_note = Some("model_chat");
    row
}

fn trimmed_env<'a>(env: &'a BTreeMap<&'static str, String>, key: &str) -> Option<&'a str> {
    env.get(key).map(|s| s.trim()).filter(|s| !s.is_empty())
}

fn invalid_env_row(
    label: &'static str,
    yaml_key: &'static str,
    env_name: &'static str,
) -> SettingRow {
    let mut row = SettingRow::new(label, "Not valid".to_string(), "env_invalid", yaml_key);
    row.env_name = Some(env_name);
    row
}

fn backend_env_row(
    yaml_key: &'static str,
    env_name: &'static str,
    backend: TerminalBackendType,
    yaml_set: bool,
    yaml_backend: TerminalBackendType,
) -> SettingRow {
    let replaces = yaml_set && yaml_backend != backend;
    let mut row = SettingRow::new(
        "Where terminal commands run",
        backend_label(backend).to_string(),
        if replaces { "env_replaces" } else { "env" },
        yaml_key,
    );
    row.env_name = Some(env_name);
    row.yaml_value = replaces.then(|| backend_label(yaml_backend).to_string());
    row
}

fn backend_yaml_source(raw: &serde_yaml::Value) -> (&'static str, bool) {
    let has_backend = yaml_non_null(raw, &["terminal", "backend"]);
    let has_env_type = yaml_non_null(raw, &["terminal", "env_type"]);
    let key = if has_backend || !has_env_type {
        "terminal.backend"
    } else {
        "terminal.env_type"
    };
    (key, has_backend || has_env_type)
}

fn terminal_backend_row(
    raw: &serde_yaml::Value,
    cfg: &GatewayConfig,
    env: &BTreeMap<&'static str, String>,
) -> SettingRow {
    const LABEL: &str = "Where terminal commands run";
    let (yaml_key, yaml_set) = backend_yaml_source(raw);
    let parsed_tb = trimmed_env(env, "TERMINAL_BACKEND").map(TerminalBackendType::from_env_name);

    if let Some(raw_env) = trimmed_env(env, "TERMINAL_ENV") {
        let Some(backend) = TerminalBackendType::from_env_name(raw_env) else {
            return invalid_env_row(LABEL, yaml_key, "TERMINAL_ENV");
        };
        let mut row = backend_env_row(
            yaml_key,
            "TERMINAL_ENV",
            backend,
            yaml_set,
            cfg.terminal.backend,
        );
        row.unused_terminal_backend = parsed_tb.is_some_and(|tb| tb != Some(backend));
        return row;
    }

    // `bridge_terminal_config_to_env` fills `TERMINAL_ENV` before `check_terminal_backend_env`
    // runs, so a non-local `config.yaml` backend beats even an invalid `TERMINAL_BACKEND`.
    if cfg.terminal.backend != TerminalBackendType::Local {
        let val = backend_label(cfg.terminal.backend).to_string();
        let mut row = SettingRow::new(LABEL, val, "yaml", yaml_key);
        row.unused_terminal_backend = parsed_tb.is_some_and(|tb| tb != Some(cfg.terminal.backend));
        return row;
    }

    if let Some(parsed) = parsed_tb {
        return match parsed {
            Some(backend) => backend_env_row(
                yaml_key,
                "TERMINAL_BACKEND",
                backend,
                yaml_set,
                cfg.terminal.backend,
            ),
            None => invalid_env_row(LABEL, yaml_key, "TERMINAL_BACKEND"),
        };
    }

    let src = if yaml_set { "yaml" } else { "default" };
    SettingRow::new(
        LABEL,
        backend_label(TerminalBackendType::Local).to_string(),
        src,
        yaml_key,
    )
}

fn seconds_words(n: u64) -> String {
    if n == 1 {
        "1 second".to_string()
    } else {
        format!("{n} seconds")
    }
}

fn timeout_row(
    raw: &serde_yaml::Value,
    cfg: &GatewayConfig,
    env: &BTreeMap<&'static str, String>,
) -> SettingRow {
    const LABEL: &str = "Usual time limit for a command";
    const KEY: &str = "terminal.timeout";
    let yaml_set = yaml_non_null(raw, &["terminal", "timeout"]);
    let env_raw = env
        .get("TERMINAL_TIMEOUT")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let mut invalid_number_env = None;
    if let Some(text) = env_raw {
        match text.parse::<u64>() {
            Ok(0) => {
                let mut row = SettingRow::new(LABEL, "Not valid".to_string(), "env_invalid", KEY);
                row.env_name = Some("TERMINAL_TIMEOUT");
                row.always_note = Some("timeout_override");
                return row;
            }
            Ok(n) => {
                let replaces = yaml_set && cfg.terminal.timeout != n;
                let mut row = SettingRow::new(
                    LABEL,
                    seconds_words(n),
                    if replaces { "env_replaces" } else { "env" },
                    KEY,
                );
                row.env_name = Some("TERMINAL_TIMEOUT");
                row.yaml_value = replaces.then(|| seconds_words(cfg.terminal.timeout));
                row.always_note = Some("timeout_override");
                return row;
            }
            Err(_) => invalid_number_env = Some("TERMINAL_TIMEOUT"),
        }
    }
    let mut row = SettingRow::new(
        LABEL,
        seconds_words(cfg.terminal.timeout),
        if yaml_set { "yaml" } else { "default" },
        KEY,
    );
    row.invalid_number_env = invalid_number_env;
    row.always_note = Some("timeout_override");
    row
}

enum MaxTurnsEnv {
    Unset,
    Zero,
    Valid(u32),
    InvalidNumber,
}

fn parse_max_turns_env(env: &BTreeMap<&'static str, String>) -> MaxTurnsEnv {
    match env.get("HERMES_MAX_TURNS").map(|t| t.parse::<u32>()) {
        None => MaxTurnsEnv::Unset,
        Some(Ok(0)) => MaxTurnsEnv::Zero,
        Some(Ok(n)) => MaxTurnsEnv::Valid(n),
        Some(Err(_)) => MaxTurnsEnv::InvalidNumber,
    }
}

fn is_unlimited_turns(env: &BTreeMap<&'static str, String>) -> bool {
    trimmed_env(env, "HERMES_MAX_TURNS_UNLIMITED").is_some_and(|raw| {
        matches!(
            raw.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn max_turns_row(
    raw: &serde_yaml::Value,
    cfg: &GatewayConfig,
    env: &BTreeMap<&'static str, String>,
) -> SettingRow {
    const LABEL: &str = "Most steps for 1 message";
    let has_top = yaml_non_null(raw, &["max_turns"]);
    let yaml_key = if has_top {
        "max_turns"
    } else {
        "agent.max_turns"
    };
    let yaml_set = has_top || yaml_non_null(raw, &["agent", "max_turns"]);

    let parsed = parse_max_turns_env(env);
    if matches!(parsed, MaxTurnsEnv::Zero) {
        return invalid_env_row(LABEL, yaml_key, "HERMES_MAX_TURNS");
    }
    let bad_env = matches!(parsed, MaxTurnsEnv::InvalidNumber).then_some("HERMES_MAX_TURNS");

    if is_unlimited_turns(env) {
        let mut row = SettingRow::new(LABEL, "No limit".to_string(), "unlimited", yaml_key);
        row.env_name = Some("HERMES_MAX_TURNS_UNLIMITED");
        row.invalid_number_env = bad_env;
        return row;
    }
    if let MaxTurnsEnv::Valid(n) = parsed {
        let replaces = yaml_set && cfg.max_turns != n;
        let src = if replaces { "env_replaces" } else { "env" };
        let mut row = SettingRow::new(LABEL, n.to_string(), src, yaml_key);
        row.env_name = Some("HERMES_MAX_TURNS");
        row.yaml_value = replaces.then(|| cfg.max_turns.to_string());
        return row;
    }

    let src = if yaml_set { "yaml" } else { "default" };
    let mut row = SettingRow::new(LABEL, cfg.max_turns.to_string(), src, yaml_key);
    row.invalid_number_env = bad_env;
    row
}

pub(super) fn restart_state(
    home: &Path,
    config_mtime: Option<SystemTime>,
    env_present: bool,
    env_mtime: Option<SystemTime>,
    gateway: &io::Result<Option<u32>>,
) -> &'static str {
    match gateway {
        Err(_) => return "unknown",
        Ok(None) => return "off",
        Ok(Some(_)) => {}
    }
    let Ok(pid_time) = gateway_pid_path_in(home)
        .metadata()
        .and_then(|meta| meta.modified())
    else {
        return "unknown";
    };
    let Some(config_time) = config_mtime else {
        return "unknown";
    };
    let env_later = if env_present {
        let Some(mtime) = env_mtime else {
            return "unknown";
        };
        mtime > pid_time
    } else {
        false
    };
    let config_later = config_time > pid_time;
    match (config_later, env_later) {
        (false, false) => "none",
        (false, true) => "env",
        (true, false) => "config",
        (true, true) => "both",
    }
}

/// Builds the Settings section template context for Status.
/// Checks hiding reasons in order: `.env` problem, managed settings, `cli-config.yaml`.
pub(super) fn status_context(
    home: &Path,
    raw: &serde_yaml::Value,
    cfg: &GatewayConfig,
    config_mtime: Option<SystemTime>,
    gateway: &io::Result<Option<u32>>,
    managed_active: bool,
) -> Value {
    let (env_text, env_present, env_mtime) = match read_bounded(&home.join(".env"), MAX_ENV_BYTES) {
        Ok((text, mtime)) => (text, true, mtime),
        Err("missing") => (String::new(), false, None),
        Err(_) => {
            return context! {
                settings_hidden => "env",
                settings_rows => Vec::<SettingRow>::new(),
                restart_state => "",
            };
        }
    };
    if managed_active {
        return context! {
            settings_hidden => "managed",
            settings_rows => Vec::<SettingRow>::new(),
            restart_state => "",
        };
    }
    if path_may_exist(&home.join("cli-config.yaml")) {
        return context! {
            settings_hidden => "cli_config",
            settings_rows => Vec::<SettingRow>::new(),
            restart_state => "",
        };
    }
    let env = parse_env_settings(&env_text);
    let gateway_json_exists = path_may_exist(&home.join("gateway.json"));
    let rows = vec![
        model_row(raw, cfg, &env, gateway_json_exists),
        terminal_backend_row(raw, cfg, &env),
        timeout_row(raw, cfg, &env),
        max_turns_row(raw, cfg, &env),
    ];
    context! {
        settings_hidden => Option::<&str>::None,
        settings_rows => rows,
        restart_state => restart_state(home, config_mtime, env_present, env_mtime, gateway),
    }
}
