//! Opt-out configuration controls for SSH terminal environments.

/// Primary environment variable controlling automatic SSH file synchronization.
pub const TERMINAL_SSH_SYNC_FILES_ENV: &str = "TERMINAL_SSH_SYNC_FILES";
/// Fallback environment variable controlling automatic SSH file synchronization.
pub const HERMES_SSH_SYNC_FILES_ENV: &str = "HERMES_SSH_SYNC_FILES";
/// Primary environment variable controlling SSH passthrough environment forwarding.
pub const TERMINAL_SSH_PASSTHROUGH_ENV_VAR: &str = "TERMINAL_SSH_PASSTHROUGH_ENV";
/// Fallback environment variable controlling SSH passthrough environment forwarding.
pub const HERMES_SSH_PASSTHROUGH_ENV_VAR: &str = "HERMES_SSH_PASSTHROUGH_ENV";

const fn default_true() -> bool {
    true
}

/// Explicit opt-out controls for SSH terminal environments.
///
/// Both knobs default to `true` so existing SSH setups retain current behavior
/// unless an operator disables file synchronization or environment passthrough
/// explicitly via config, builder methods, or environment variables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub struct SshOptions {
    /// Whether automatic local/remote file synchronization is enabled.
    #[serde(default = "default_true")]
    pub ssh_sync_files: bool,
    /// Whether host/caller passthrough environment variables are forwarded over SSH.
    #[serde(default = "default_true")]
    pub ssh_passthrough_env: bool,
}

impl Default for SshOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl SshOptions {
    /// Create default SSH options with both file sync and env passthrough enabled.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ssh_sync_files: true,
            ssh_passthrough_env: true,
        }
    }

    /// Resolve SSH opt-out controls from process environment variables.
    ///
    /// `TERMINAL_SSH_SYNC_FILES` takes precedence over `HERMES_SSH_SYNC_FILES`,
    /// and `TERMINAL_SSH_PASSTHROUGH_ENV` takes precedence over
    /// `HERMES_SSH_PASSTHROUGH_ENV`. Unset or invalid values preserve the
    /// `true` default.
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_env_with(|key| std::env::var(key).ok())
    }

    pub(crate) fn from_env_with(lookup: impl Fn(&str) -> Option<String>) -> Self {
        let ssh_sync_files = resolve_bool_env(
            TERMINAL_SSH_SYNC_FILES_ENV,
            HERMES_SSH_SYNC_FILES_ENV,
            true,
            &lookup,
        );
        let ssh_passthrough_env = resolve_bool_env(
            TERMINAL_SSH_PASSTHROUGH_ENV_VAR,
            HERMES_SSH_PASSTHROUGH_ENV_VAR,
            true,
            &lookup,
        );
        Self {
            ssh_sync_files,
            ssh_passthrough_env,
        }
    }

    /// Return updated options with `ssh_sync_files` set to `enabled`.
    #[must_use]
    pub const fn with_sync_files(mut self, enabled: bool) -> Self {
        self.ssh_sync_files = enabled;
        self
    }

    /// Return updated options with `ssh_passthrough_env` set to `enabled`.
    #[must_use]
    pub const fn with_passthrough_env(mut self, enabled: bool) -> Self {
        self.ssh_passthrough_env = enabled;
        self
    }

    /// Set `ssh_sync_files` in place.
    pub fn set_sync_files(&mut self, enabled: bool) {
        self.ssh_sync_files = enabled;
    }

    /// Set `ssh_passthrough_env` in place.
    pub fn set_passthrough_env(&mut self, enabled: bool) {
        self.ssh_passthrough_env = enabled;
    }

    /// Whether automatic SSH file synchronization is enabled.
    #[must_use]
    pub const fn sync_files_enabled(&self) -> bool {
        self.ssh_sync_files
    }

    /// Whether SSH passthrough environment forwarding is enabled.
    #[must_use]
    pub const fn passthrough_env_enabled(&self) -> bool {
        self.ssh_passthrough_env
    }
}

fn parse_bool_flag(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn resolve_bool_env(
    primary: &str,
    fallback: &str,
    default: bool,
    lookup: &impl Fn(&str) -> Option<String>,
) -> bool {
    for name in [primary, fallback] {
        let Some(raw) = lookup(name) else {
            continue;
        };
        if raw.trim().is_empty() {
            continue;
        }
        if let Some(parsed) = parse_bool_flag(&raw) {
            return parsed;
        }
        tracing::warn!("Ignoring invalid boolean {name}; keeping default {default}");
        return default;
    }
    default
}
