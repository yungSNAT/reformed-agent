// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Environment and `config.yaml` resolution for dashboard basic authentication.

use std::fmt;
use std::path::Path;
use std::sync::OnceLock;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use zeroize::Zeroizing;

use super::scrypt::{hash_password, validate_password_hash};

/// Default access-token lifetime (12 hours).
pub const DEFAULT_TTL_SECONDS: i64 = 12 * 60 * 60;
/// Refresh-token lifetime (30 days).
pub const REFRESH_TTL_SECONDS: i64 = 30 * 24 * 60 * 60;
/// Minimum access-token lifetime in seconds.
pub const MIN_TTL_SECONDS: i64 = 60;
/// Minimum token-signing secret length in bytes.
pub const MIN_SECRET_BYTES: usize = 16;

const UNEXPANDED_SHELL_MARKERS: [&str; 4] = ["${", "$(", "`", "openssl rand"];

const ENV_USERNAME: &str = "HERMES_DASHBOARD_BASIC_AUTH_USERNAME";
const ENV_PASSWORD_HASH: &str = "HERMES_DASHBOARD_BASIC_AUTH_PASSWORD_HASH";
const ENV_PASSWORD: &str = "HERMES_DASHBOARD_BASIC_AUTH_PASSWORD";
const ENV_SECRET: &str = "HERMES_DASHBOARD_BASIC_AUTH_SECRET";
const ENV_TTL_SECONDS: &str = "HERMES_DASHBOARD_BASIC_AUTH_TTL_SECONDS";
const ENV_COOKIE_SECURE: &str = "HERMES_DASHBOARD_COOKIE_SECURE";

/// Resolved inputs ready to construct a `BasicAuthProvider`.
#[derive(Clone)]
pub struct ResolvedBasicAuthSettings {
    pub username: String,
    pub password_hash: String,
    pub secret: Zeroizing<Vec<u8>>,
    pub ttl_seconds: i64,
    pub credential_id: String,
    pub cookie_secure: bool,
}

impl fmt::Debug for ResolvedBasicAuthSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedBasicAuthSettings")
            .field("username", &self.username)
            .field("password_hash", &"<redacted>")
            .field("secret", &"<redacted>")
            .field("ttl_seconds", &self.ttl_seconds)
            .field("credential_id", &"<redacted>")
            .field("cookie_secure", &self.cookie_secure)
            .finish()
    }
}

/// Environment overrides supplied to settings resolution.
#[derive(Debug, Default, Clone)]
pub struct BasicAuthEnvOverrides {
    pub username: Option<String>,
    pub password_hash: Option<String>,
    pub password: Option<String>,
    pub secret: Option<String>,
    pub ttl_seconds: Option<String>,
    pub cookie_secure: Option<String>,
}

/// Raw configuration values from `dashboard.basic_auth` in `config.yaml`.
#[derive(Debug, Default, Clone)]
pub struct BasicAuthYamlSection {
    pub username: Option<String>,
    pub password_hash: Option<String>,
    pub password: Option<String>,
    pub secret: Option<String>,
    pub session_ttl_seconds: Option<String>,
}

/// Returns whether basic-auth username is configured via env or `<hermes_home>/config.yaml`.
pub(crate) fn basic_username_configured() -> bool {
    env_trim(ENV_USERNAME).is_some()
        || load_config_section(&hermes_config::paths::hermes_home())
            .username
            .is_some()
}

fn has_unresolved_env_ref(value: &str) -> bool {
    value.split("${").skip(1).any(|after| {
        after.find('}').is_some_and(|end| {
            let name = &after[..end];
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
    })
}

fn env_trim(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn trim_non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToString::to_string)
}

fn yaml_scalar_string(value: &serde_yaml::Value) -> Option<String> {
    let text = match value {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Number(n) => n.to_string(),
        _ => return None,
    };
    trim_non_empty(Some(&text))
}

/// Reads `dashboard.basic_auth` from `<hermes_home>/config.yaml`, falling back to empty.
pub(super) fn load_config_section(hermes_home: &Path) -> BasicAuthYamlSection {
    let path = hermes_home.join("config.yaml");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return BasicAuthYamlSection::default();
    };
    let Ok(mut root) = serde_yaml::from_str::<serde_yaml::Value>(
        hermes_config::loader::skip_byte_order_mark(&raw),
    ) else {
        return BasicAuthYamlSection::default();
    };
    hermes_config::loader::expand_env_vars_in_yaml(&mut root);
    let Some(section) = root
        .get("dashboard")
        .and_then(|dash| dash.get("basic_auth"))
        .and_then(serde_yaml::Value::as_mapping)
    else {
        return BasicAuthYamlSection::default();
    };
    let field = |name: &str| section.get(name).and_then(yaml_scalar_string);
    BasicAuthYamlSection {
        username: field("username"),
        password_hash: field("password_hash"),
        password: field("password"),
        secret: field("secret"),
        session_ttl_seconds: field("session_ttl_seconds"),
    }
}

fn per_process_fallback_secret() -> Vec<u8> {
    static FALLBACK: OnceLock<[u8; 32]> = OnceLock::new();
    FALLBACK
        .get_or_init(|| {
            let mut key = [0u8; 32];
            getrandom::fill(&mut key).expect("OS CSPRNG available for fallback secret");
            key
        })
        .to_vec()
}

/// Decodes a configured signing secret (base64, hex, or raw UTF-8) or returns a
/// random per-process fallback when unset or containing unexpanded shell syntax.
pub fn resolve_secret_bytes(raw: Option<&str>) -> Zeroizing<Vec<u8>> {
    let Some(trimmed) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        tracing::info!("dashboard-auth-basic: no signing secret configured; using per-process key");
        return Zeroizing::new(per_process_fallback_secret());
    };
    if UNEXPANDED_SHELL_MARKERS
        .iter()
        .any(|marker| trimmed.contains(marker))
    {
        tracing::error!("dashboard-auth-basic: ignoring shell-syntax secret");
        return Zeroizing::new(per_process_fallback_secret());
    }
    if let Ok(decoded) = STANDARD.decode(trimmed.as_bytes()) {
        if decoded.len() >= MIN_SECRET_BYTES {
            return Zeroizing::new(decoded);
        }
    }
    if let Ok(decoded) = hex::decode(trimmed) {
        if decoded.len() >= MIN_SECRET_BYTES {
            return Zeroizing::new(decoded);
        }
    }
    Zeroizing::new(trimmed.as_bytes().to_vec())
}

fn env_or_cfg(env_val: Option<&str>, cfg_val: Option<&str>) -> Option<String> {
    trim_non_empty(env_val).or_else(|| trim_non_empty(cfg_val))
}

fn resolve_password_material(
    env: &BasicAuthEnvOverrides,
    cfg: &BasicAuthYamlSection,
) -> Result<(String, String), String> {
    if let Some(plain) = trim_non_empty(env.password.as_deref()) {
        return Ok((hash_password(&plain), plain));
    }
    let env_hash = trim_non_empty(env.password_hash.as_deref());
    let cfg_hash = trim_non_empty(cfg.password_hash.as_deref());
    if let Some(hash) = env_hash.clone().or(cfg_hash) {
        if !validate_password_hash(&hash) {
            let source = if env_hash.is_some() {
                ENV_PASSWORD_HASH
            } else {
                "dashboard.basic_auth.password_hash"
            };
            return Err(format!(
                "{source} is malformed; expected scrypt$n$r$p$<salt_b64>$<dk_b64> (single-quote '$' in shell)"
            ));
        }
        return Ok((hash, String::new()));
    }
    if let Some(plain) = trim_non_empty(cfg.password.as_deref()) {
        return Ok((hash_password(&plain), plain));
    }
    Err(
        "dashboard.basic_auth.username is set but neither password_hash nor password is configured"
            .to_string(),
    )
}

fn parse_ttl_seconds(raw: Option<&str>) -> i64 {
    raw.and_then(|value| value.trim().parse::<i64>().ok())
        .unwrap_or(DEFAULT_TTL_SECONDS)
        .max(MIN_TTL_SECONDS)
}

fn parse_cookie_secure(raw: Option<&str>) -> bool {
    raw.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Resolves settings from explicit environment overrides and a parsed YAML section.
pub fn resolve_settings(
    env: &BasicAuthEnvOverrides,
    cfg: &BasicAuthYamlSection,
) -> Result<ResolvedBasicAuthSettings, String> {
    for (name, val) in [
        ("username", &cfg.username),
        ("password", &cfg.password),
        ("password_hash", &cfg.password_hash),
        ("secret", &cfg.secret),
    ] {
        if val.as_deref().is_some_and(has_unresolved_env_ref) {
            return Err(format!(
                "dashboard.basic_auth.{name} contains an unresolved ${{VAR}} placeholder"
            ));
        }
    }
    let Some(username) = env_or_cfg(env.username.as_deref(), cfg.username.as_deref()) else {
        return Err(format!(
            "dashboard.basic_auth.username is not set (and {ENV_USERNAME} is empty)"
        ));
    };
    let (password_hash, credential_id) = resolve_password_material(env, cfg)?;
    let secret_raw = env_or_cfg(env.secret.as_deref(), cfg.secret.as_deref());
    let secret = resolve_secret_bytes(secret_raw.as_deref());
    let ttl_raw = env_or_cfg(
        env.ttl_seconds.as_deref(),
        cfg.session_ttl_seconds.as_deref(),
    );
    Ok(ResolvedBasicAuthSettings {
        username,
        password_hash,
        secret,
        ttl_seconds: parse_ttl_seconds(ttl_raw.as_deref()),
        credential_id,
        cookie_secure: parse_cookie_secure(env.cookie_secure.as_deref()),
    })
}

/// Resolves settings from process environment variables and `<hermes_home>/config.yaml`.
pub fn resolve_settings_from_env_in(
    hermes_home: &Path,
) -> Result<ResolvedBasicAuthSettings, String> {
    let cfg = load_config_section(hermes_home);
    let env = BasicAuthEnvOverrides {
        username: env_trim(ENV_USERNAME),
        password_hash: env_trim(ENV_PASSWORD_HASH),
        password: env_trim(ENV_PASSWORD),
        secret: env_trim(ENV_SECRET),
        ttl_seconds: env_trim(ENV_TTL_SECONDS),
        cookie_secure: env_trim(ENV_COOKIE_SECURE),
    };
    resolve_settings(&env, &cfg)
}
