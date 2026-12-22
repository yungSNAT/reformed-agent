//! Configuration loading, redacted debug formatting and validation for the IRC adapter.

use std::collections::HashMap;
use std::fmt;

use serde::Deserialize;
use serde_json::Value;

use hermes_core::errors::GatewayError;

use crate::adapter::describe_secret;

use super::protocol::{is_valid_irc_token, DEFAULT_IRC_MAX_MESSAGE_LEN};

pub(super) const DEFAULT_IRC_PORT: u16 = 6697;

fn default_irc_port() -> u16 {
    DEFAULT_IRC_PORT
}

fn default_irc_nickname() -> String {
    "hermes-bot".to_owned()
}

fn default_use_tls() -> bool {
    true
}

fn default_max_message_len() -> usize {
    DEFAULT_IRC_MAX_MESSAGE_LEN
}

/// Configuration for the pure-Rust IRC platform adapter.
#[derive(Clone, Deserialize)]
pub struct IrcConfig {
    /// IRC server hostname or IP address.
    pub server: String,
    /// IRC server port (default `6697`).
    #[serde(default = "default_irc_port")]
    pub port: u16,
    /// Bot nickname on IRC.
    #[serde(default = "default_irc_nickname")]
    pub nickname: String,
    /// Comma-separated channels to join (e.g. `#hermes` or `#a,#b`).
    pub channel: String,
    /// Wrap the TCP stream in TLS using the platform certificate verifier.
    #[serde(default = "default_use_tls")]
    pub use_tls: bool,
    /// Optional server `PASS` credential.
    #[serde(default)]
    pub server_password: Option<String>,
    /// Optional `NickServ IDENTIFY` credential.
    #[serde(default)]
    pub nickserv_password: Option<String>,
    /// Allowed IRC nicknames (case-insensitive; empty denies all unless `allow_all_users` is true).
    #[serde(default)]
    pub allowed_users: Vec<String>,
    /// Allow any nick to talk to the bot regardless of `allowed_users`.
    #[serde(default)]
    pub allow_all_users: bool,
    /// Maximum payload bytes per `PRIVMSG` line (clamped to RFC 1459 wire budget).
    #[serde(default = "default_max_message_len")]
    pub max_message_length: usize,
}

impl fmt::Debug for IrcConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IrcConfig")
            .field("server", &self.server)
            .field("port", &self.port)
            .field("nickname", &self.nickname)
            .field("channel", &self.channel)
            .field("use_tls", &self.use_tls)
            .field(
                "server_password",
                &self.server_password.as_deref().map(describe_secret),
            )
            .field(
                "nickserv_password",
                &self.nickserv_password.as_deref().map(describe_secret),
            )
            .field("allowed_users", &self.allowed_users)
            .field("allow_all_users", &self.allow_all_users)
            .field("max_message_length", &self.max_message_length)
            .finish()
    }
}

fn extra_str(extra: &HashMap<String, Value>, key: &str) -> Option<String> {
    extra
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn extra_or_env(extra: &HashMap<String, Value>, key: &str, env: &str) -> Option<String> {
    std::env::var(env)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| extra_str(extra, key))
}

/// Fail-closed TLS flag parser: only explicit `0`/`false`/`no` disables TLS.
pub(super) fn parse_use_tls(raw: &str) -> bool {
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no"
    )
}

fn parse_port(extra: &HashMap<String, Value>) -> u16 {
    extra_or_env(extra, "port", "IRC_PORT")
        .and_then(|v| v.parse::<u16>().ok())
        .or_else(|| {
            extra
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|v| u16::try_from(v).ok())
        })
        .unwrap_or(DEFAULT_IRC_PORT)
}

impl IrcConfig {
    /// Build an `IrcConfig` from `config.yaml` (`platforms.irc`) with `IRC_*` env overrides.
    #[must_use]
    pub fn from_platform_config(platform: &hermes_config::PlatformConfig) -> Self {
        let extra = &platform.extra;
        let use_tls = std::env::var("IRC_USE_TLS")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|s| parse_use_tls(&s))
            .or_else(|| extra.get("use_tls").and_then(Value::as_bool))
            .unwrap_or(true);
        let max_message_length = extra
            .get("max_message_length")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_IRC_MAX_MESSAGE_LEN);
        let server_password = extra_or_env(extra, "server_password", "IRC_SERVER_PASSWORD")
            .or_else(|| {
                platform
                    .token
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            });
        Self {
            server: extra_or_env(extra, "server", "IRC_SERVER").unwrap_or_default(),
            port: parse_port(extra),
            nickname: extra_or_env(extra, "nickname", "IRC_NICKNAME")
                .unwrap_or_else(default_irc_nickname),
            channel: extra_or_env(extra, "channel", "IRC_CHANNEL").unwrap_or_default(),
            use_tls,
            server_password,
            nickserv_password: extra_or_env(extra, "nickserv_password", "IRC_NICKSERV_PASSWORD"),
            allowed_users: platform
                .allowed_users
                .iter()
                .map(|u| u.trim().to_owned())
                .filter(|u| !u.is_empty())
                .collect(),
            allow_all_users: extra
                .get("allow_all_users")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            max_message_length,
        }
    }

    pub(super) fn parsed_channels(&self) -> Vec<String> {
        self.channel
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }
}

fn is_valid_irc_host(host: &str) -> bool {
    !host.is_empty()
        && !host.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b',')
        && !host.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub(super) fn validate_config(cfg: &IrcConfig) -> Result<(), GatewayError> {
    if !is_valid_irc_host(&cfg.server) {
        return Err(GatewayError::Platform("Invalid IRC server hostname".into()));
    }
    if cfg.port == 0 {
        return Err(GatewayError::Platform("IRC port must be non-zero".into()));
    }
    if !is_valid_irc_token(&cfg.nickname) {
        return Err(GatewayError::Platform("Invalid IRC nickname".into()));
    }
    let channels = cfg.parsed_channels();
    if channels.is_empty() || channels.iter().any(|c| !is_valid_irc_token(c)) {
        return Err(GatewayError::Platform("Invalid IRC channel list".into()));
    }
    for secret in [&cfg.server_password, &cfg.nickserv_password]
        .into_iter()
        .flatten()
    {
        if secret.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(GatewayError::Auth(
                "IRC password contains forbidden control characters".into(),
            ));
        }
    }
    Ok(())
}
