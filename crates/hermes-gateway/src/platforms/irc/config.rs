// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Configuration loading, redacted debug formatting and validation for the IRC adapter.

use std::collections::HashMap;
use std::fmt;

use serde::Deserialize;
use serde_json::Value;

use hermes_core::errors::GatewayError;

use crate::adapter::describe_secret;

use super::protocol::{is_channel, is_valid_irc_token, DEFAULT_IRC_MAX_MESSAGE_LEN};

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
    /// Comma-separated channels to join (e.g. `#hermes` or `#a,&b`). Each must start
    /// with `#` or `&`.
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
    /// Local sender filter: `nick!user@host` masks such as `alice!*@staff.example.org`,
    /// where `*` matches any run of characters and `?` matches one. Letter case is
    /// ignored. Empty denies all unless `allow_all_users` is true. Anyone can take an
    /// unused nickname, so a bare nickname matches nothing unless
    /// `allow_unverified_nicks` is true.
    ///
    /// The gateway also checks its own access policy, which `IRC_ALLOWED_USERS` and
    /// `IRC_ALLOW_ALL_USERS` cannot override. That policy sees only the nickname, so the
    /// sender's nickname must be allowed or paired there as well as matching a mask here.
    #[serde(default)]
    pub allowed_users: Vec<String>,
    /// Let bare nicknames in `allowed_users` admit whoever holds the nickname (default
    /// `false`; `IRC_ALLOW_UNVERIFIED_NICKS`). Use this only where the server stops
    /// strangers from taking a registered nickname.
    #[serde(default)]
    pub allow_unverified_nicks: bool,
    /// Skip the local sender filter without bypassing gateway access checks.
    #[serde(default)]
    pub allow_all_users: bool,
    /// Maximum payload bytes per `PRIVMSG` line, reduced where needed so that the line
    /// still fits once the server adds the sender prefix.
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
            .field("allow_unverified_nicks", &self.allow_unverified_nicks)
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

/// Fail-closed TLS flag parser: only explicit `0`/`false`/`no` disables TLS.
pub(super) fn parse_use_tls(raw: &str) -> bool {
    !matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no"
    )
}

fn parse_port(extra: &HashMap<String, Value>, port: Option<String>, use_tls: bool) -> u16 {
    port.and_then(|v| v.parse::<u16>().ok())
        .or_else(|| {
            extra
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|v| u16::try_from(v).ok())
        })
        .unwrap_or(if use_tls { DEFAULT_IRC_PORT } else { 6667 })
}

fn allowed_users(
    platform: &hermes_config::PlatformConfig,
    override_list: Option<String>,
) -> Vec<String> {
    let users = override_list.map(|s| s.split(',').map(str::to_owned).collect::<Vec<_>>());
    users
        .as_ref()
        .unwrap_or(&platform.allowed_users)
        .iter()
        .map(|u| u.trim().to_owned())
        .filter(|u| !u.is_empty())
        .collect()
}

impl IrcConfig {
    /// Build an `IrcConfig` from `config.yaml` (`platforms.irc`) with `IRC_*` env overrides.
    #[must_use]
    pub fn from_platform_config(platform: &hermes_config::PlatformConfig) -> Self {
        Self::with_env(platform, |key| std::env::var(key).ok())
    }

    pub(super) fn with_env(
        platform: &hermes_config::PlatformConfig,
        read: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let extra = &platform.extra;
        let env = |name: &str| {
            read(name)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        let setting = |key: &str, name: &str| env(name).or_else(|| extra_str(extra, key));
        let opt_in = |key: &str, name: &str| {
            env(name)
                .map(|s| matches!(s.to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
                .or_else(|| extra.get(key).and_then(Value::as_bool))
                .unwrap_or(false)
        };
        let use_tls = env("IRC_USE_TLS")
            .map(|s| parse_use_tls(&s))
            .or_else(|| extra.get("use_tls").and_then(Value::as_bool))
            .unwrap_or(true);
        let max_message_length = extra
            .get("max_message_length")
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_IRC_MAX_MESSAGE_LEN);
        let server_password = setting("server_password", "IRC_SERVER_PASSWORD").or_else(|| {
            platform
                .token
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        });
        Self {
            server: setting("server", "IRC_SERVER").unwrap_or_default(),
            port: parse_port(extra, setting("port", "IRC_PORT"), use_tls),
            nickname: setting("nickname", "IRC_NICKNAME").unwrap_or_else(default_irc_nickname),
            channel: setting("channel", "IRC_CHANNEL").unwrap_or_default(),
            use_tls,
            server_password,
            nickserv_password: setting("nickserv_password", "IRC_NICKSERV_PASSWORD"),
            allowed_users: allowed_users(platform, env("IRC_ALLOWED_USERS")),
            allow_unverified_nicks: opt_in("allow_unverified_nicks", "IRC_ALLOW_UNVERIFIED_NICKS"),
            allow_all_users: opt_in("allow_all_users", "IRC_ALLOW_ALL_USERS"),
            max_message_length,
        }
    }

    pub(super) fn parsed_channels(&self) -> impl Iterator<Item = &str> {
        self.channel
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
    }
}

fn is_valid_irc_host(host: &str) -> bool {
    !host.is_empty()
        && !host.contains(',')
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
    let mut channels = cfg.parsed_channels().peekable();
    if channels.peek().is_none() || channels.any(|c| !is_valid_irc_token(c) || !is_channel(c)) {
        return Err(GatewayError::Platform(
            "Invalid IRC channel list: each channel must start with # or &".into(),
        ));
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
