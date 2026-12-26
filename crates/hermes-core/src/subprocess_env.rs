// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Credential-safe environment construction for spawned subprocesses.
//!
//! Terminal execution paths may opt specific keys through a configured
//! passthrough. Non-terminal helper processes should use this module so they do
//! not blindly inherit high-value operator credentials.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

pub const SUBPROCESS_ENV_FORCE_PREFIX: &str = "_HERMES_FORCE_";
pub const SUBPROCESS_ENV_PASSTHROUGH_VAR: &str = "HERMES_SUBPROCESS_ENV_PASSTHROUGH";
pub const SUBPROCESS_ENV_FORCE_TARGETS_VAR: &str = "HERMES_SUBPROCESS_FORCE_TARGETS";

/// Prefix of a kanban worker's binding variables, which no child may receive
/// through a passthrough list or a force override.
pub const KANBAN_BINDING_ENV_PREFIX: &str = "HERMES_KANBAN_";

/// Prefix of 1Password CLI interactive session tokens (`OP_SESSION_<account>`).
/// Exact prefix only so look-alike names such as `OP_SESSIONX` still pass.
pub const OP_SESSION_ENV_PREFIX: &str = "OP_SESSION_";

const OP_VAULT_AUTH_EXACT_KEYS: &[&str] = &[
    "OP_CONNECT_HOST",
    "OP_CONNECT_TOKEN",
    "OP_SERVICE_ACCOUNT_TOKEN",
    "OP_SESSION",
];

fn env_key_eq(key: &str, expected: &str) -> bool {
    key == expected || (cfg!(windows) && key.eq_ignore_ascii_case(expected))
}

fn env_key_starts_with(key: &str, prefix: &str) -> bool {
    key.get(..prefix.len())
        .is_some_and(|head| head == prefix || (cfg!(windows) && head.eq_ignore_ascii_case(prefix)))
}

fn env_key_starts_with_ascii_folded(key: &str, prefix: &str) -> bool {
    key.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn matches_any_env_key(key: &str, keys: &[&str]) -> bool {
    keys.iter().any(|blocked| env_key_eq(key, blocked))
}

/// Whether `key` names a kanban binding; on Windows, in any ASCII case (the fold is ASCII only).
pub fn is_kanban_env_key(key: &str) -> bool {
    env_key_starts_with(key, KANBAN_BINDING_ENV_PREFIX)
}

/// Whether `key` names a 1Password vault credential (`OP_SERVICE_ACCOUNT_TOKEN`,
/// `OP_CONNECT_HOST`, `OP_CONNECT_TOKEN`, `OP_SESSION`, or `OP_SESSION_<account>`).
pub fn is_op_vault_auth_env_key(key: &str) -> bool {
    env_key_starts_with(key, OP_SESSION_ENV_PREFIX)
        || matches_any_env_key(key, OP_VAULT_AUTH_EXACT_KEYS)
}

/// Whether `key` is a Tier-1 secret withheld from every managed subprocess,
/// including `inherit_credentials = true` children.
pub fn is_always_strip_env_key(key: &str) -> bool {
    is_kanban_env_key(key)
        || env_key_starts_with(key, OP_SESSION_ENV_PREFIX)
        || matches_any_env_key(key, SUBPROCESS_ALWAYS_STRIP_KEYS)
}

/// Whether `key` is a subprocess-env control variable (`_HERMES_FORCE_*`,
/// `HERMES_SUBPROCESS_ENV_PASSTHROUGH`, or `HERMES_SUBPROCESS_FORCE_TARGETS`).
fn is_subprocess_env_control_key(key: &str) -> bool {
    env_key_starts_with(key, SUBPROCESS_ENV_FORCE_PREFIX)
        || env_key_eq(key, SUBPROCESS_ENV_PASSTHROUGH_VAR)
        || env_key_eq(key, SUBPROCESS_ENV_FORCE_TARGETS_VAR)
}

fn is_subprocess_env_control_key_ascii_folded(key: &str) -> bool {
    env_key_starts_with_ascii_folded(key, SUBPROCESS_ENV_FORCE_PREFIX)
        || key.eq_ignore_ascii_case(SUBPROCESS_ENV_PASSTHROUGH_VAR)
        || key.eq_ignore_ascii_case(SUBPROCESS_ENV_FORCE_TARGETS_VAR)
}

/// Whether `_HERMES_FORCE_<target>` may put `target` back into a child env:
/// only a stripped Tier-2 key, never a Tier-1 secret or control variable.
pub fn is_forceable_subprocess_env_key(target: &str) -> bool {
    !target.is_empty()
        && !is_always_strip_env_key(target)
        && !is_subprocess_env_control_key(target)
        && should_strip_subprocess_env_key(target, false)
}

/// Case-folded Tier-1 and control-var check for passthrough lists so a lowercased
/// or wrapper name cannot tunnel a Tier-1 secret or override sentinel.
fn is_passthrough_forbidden_key(key: &str) -> bool {
    is_subprocess_env_control_key_ascii_folded(key)
        || env_key_starts_with_ascii_folded(key, KANBAN_BINDING_ENV_PREFIX)
        || env_key_starts_with_ascii_folded(key, OP_SESSION_ENV_PREFIX)
        || SUBPROCESS_ALWAYS_STRIP_KEYS
            .iter()
            .any(|blocked| key.eq_ignore_ascii_case(blocked))
}

pub fn normalize_env_passthrough_name(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || is_passthrough_forbidden_key(trimmed)
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub fn parse_subprocess_env_passthrough(value: &str) -> BTreeSet<String> {
    value
        .split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ':' | ';'))
        .filter_map(normalize_env_passthrough_name)
        .collect()
}

/// `hermes_subprocess_env(false)` plus the keys in `passthrough` (the
/// configured and session lists) and in `HERMES_SUBPROCESS_ENV_PASSTHROUGH`,
/// and the `_HERMES_FORCE_<KEY>` overrides, as the terminal tool applies them.
/// For processes outside the terminal tool, such as gateway hooks and quick commands.
/// Tier-1 secrets (including kanban bindings and 1Password vault credentials)
/// are never forwarded through `passthrough` or `_HERMES_FORCE_`.
pub fn hermes_subprocess_env_with_passthrough(
    passthrough: &BTreeSet<String>,
) -> BTreeMap<String, String> {
    let mut env = hermes_subprocess_env(false);
    let mut keys = passthrough.clone();
    if let Ok(raw) = crate::runtime_env::var(SUBPROCESS_ENV_PASSTHROUGH_VAR) {
        keys.extend(parse_subprocess_env_passthrough(&raw));
    }
    for key in &keys {
        if is_passthrough_forbidden_key(key) {
            continue;
        }
        copy_runtime_key(&mut env, key);
    }
    for (key, value) in std::env::vars_os() {
        let (Some(key), Some(value)) = (key.to_str(), value.to_str()) else {
            continue;
        };
        if let Some(target) = key.strip_prefix(SUBPROCESS_ENV_FORCE_PREFIX) {
            if is_forceable_subprocess_env_key(target) {
                env.insert(target.to_string(), value.to_string());
            }
        } else if !keys.contains(key) {
            warn_withheld_by_pattern(key);
        }
    }
    env
}

/// Tier-1 secrets stripped from every managed subprocess, even when provider
/// credentials are intentionally inherited for a model-driving child.
pub const SUBPROCESS_ALWAYS_STRIP_KEYS: &[&str] = &[
    "DAYTONA_API_KEY",
    "DINGTALK_CLIENT_SECRET",
    "DISCORD_BOT_TOKEN",
    "EMAIL_PASSWORD",
    "GATEWAY_ALLOW_ALL_USERS",
    "GATEWAY_ALLOWED_USERS",
    "GH_TOKEN",
    "GITHUB_APP_ID",
    "GITHUB_APP_INSTALLATION_ID",
    "GITHUB_APP_PRIVATE_KEY_PATH",
    "GITHUB_TOKEN",
    "GOOGLE_CHAT_ACCESS_TOKEN",
    "HASS_TOKEN",
    "IRC_NICKSERV_PASSWORD",
    "IRC_SERVER_PASSWORD",
    "HERMES_DASHBOARD_SESSION_TOKEN",
    // A kanban worker's binding is its own process's alone: a terminal or
    // code child that inherited it could act as the worker.
    "HERMES_KANBAN_BOARD",
    "HERMES_KANBAN_RUN_ID",
    "HERMES_KANBAN_TASK",
    "HERMES_POLICY_ADMIN_TOKEN",
    "LINE_CHANNEL_ACCESS_TOKEN",
    "LINE_CHANNEL_SECRET",
    "MATRIX_ACCESS_TOKEN",
    "MATTERMOST_TOKEN",
    "MODAL_TOKEN_ID",
    "MODAL_TOKEN_SECRET",
    "NTFY_TOKEN",
    "OP_CONNECT_HOST",
    "OP_CONNECT_TOKEN",
    "OP_SERVICE_ACCOUNT_TOKEN",
    "OP_SESSION",
    "QQ_CLIENT_SECRET",
    // A supervised gateway's mark and its readiness proof: its tools are not its supervisor's
    // children.
    "REFORMED_SUPERVISOR_TOKEN",
    "SLACK_APP_TOKEN",
    "SLACK_BOT_TOKEN",
    "SLACK_SIGNING_SECRET",
    "TELEGRAM_BOT_TOKEN",
    "TELEGRAM_WEBHOOK_SECRET",
    "WEIXIN_TOKEN",
    "WHATSAPP_CLOUD_ACCESS_TOKEN",
    "WHATSAPP_CLOUD_APP_SECRET",
    "WHATSAPP_CLOUD_VERIFY_TOKEN",
];

/// Credential-like env vars stripped by default. Callers that legitimately
/// spawn a model-driving child can opt into retaining these while Tier-1 keys
/// remain stripped.
pub const SUBPROCESS_ENV_BLOCKLIST_EXACT: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_TOKEN",
    "AWS_BEARER_TOKEN_BEDROCK",
    "BF16_API_KEY",
    "BROWSERBASE_PROJECT_ID",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "COHERE_API_KEY",
    "COREWEAVE_API_KEY",
    "DAYTONA_API_KEY",
    "DEEPINFRA_API_KEY",
    "DEEPSEEK_API_KEY",
    "DISCORD_BOT_TOKEN",
    "DISCORD_FREE_RESPONSE_CHANNELS",
    "DISCORD_HOME_CHANNEL",
    "DISCORD_HOME_CHANNEL_NAME",
    "DISCORD_REQUIRE_MENTION",
    "EMAIL_ADDRESS",
    "EMAIL_HOME_ADDRESS",
    "EMAIL_HOME_ADDRESS_NAME",
    "EMAIL_IMAP_HOST",
    "EMAIL_PASSWORD",
    "EMAIL_SMTP_HOST",
    "ELEVENLABS_API_KEY",
    "FIRECRAWL_API_KEY",
    "FIREWORKS_API_KEY",
    "GATEWAY_ALLOW_ALL_USERS",
    "GATEWAY_ALLOWED_USERS",
    "GH_TOKEN",
    "GITHUB_APP_ID",
    "GITHUB_APP_INSTALLATION_ID",
    "GITHUB_APP_PRIVATE_KEY_PATH",
    "GITHUB_TOKEN",
    "GLM_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GROQ_API_KEY",
    "HASS_TOKEN",
    "HASS_URL",
    "HELICONE_API_KEY",
    // Each holds a whole `Authorization` value; the name pattern misses `HEADER`.
    "HERMES_CUSTOM_STT_AUTH_HEADER",
    "HERMES_CUSTOM_TTS_AUTH_HEADER",
    "HERMES_DASHBOARD_SESSION_TOKEN",
    "HERMES_ENABLE_NOUS_MANAGED_TOOLS",
    "HERMES_OPENAI_API_KEY",
    // As the headers above, for a trace collector: usually `Authorization=Bearer ...`.
    "HERMES_OTLP_HEADERS",
    "HERMES_POLICY_ADMIN_TOKEN",
    "KIMI_API_KEY",
    "LLM_MODEL",
    "MINIMAX_API_KEY",
    "MINIMAX_CN_API_KEY",
    "MISTRAL_API_KEY",
    "MODAL_TOKEN_ID",
    "MODAL_TOKEN_SECRET",
    "MSGRAPH_ACCESS_TOKEN",
    "MSGRAPH_CLIENT_SECRET",
    "NVIDIA_API_KEY",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENROUTER_API_KEY",
    "OP_CONNECT_HOST",
    "OP_CONNECT_TOKEN",
    "OP_SERVICE_ACCOUNT_TOKEN",
    "OP_SESSION",
    "OTEL_EXPORTER_OTLP_HEADERS",
    "PERPLEXITY_API_KEY",
    "REKA_API_KEY",
    "SIGNAL_ACCOUNT",
    "SIGNAL_ALLOWED_USERS",
    "SIGNAL_GROUP_ALLOWED_USERS",
    "SIGNAL_HOME_CHANNEL",
    "SIGNAL_HOME_CHANNEL_NAME",
    "SIGNAL_HTTP_URL",
    "SIGNAL_IGNORE_STORIES",
    "SLACK_ALLOWED_USERS",
    "SLACK_APP_TOKEN",
    "SLACK_BOT_TOKEN",
    "SLACK_HOME_CHANNEL",
    "SLACK_HOME_CHANNEL_NAME",
    "SLACK_SIGNING_SECRET",
    "TEAMS_GRAPH_ACCESS_TOKEN",
    "TELEGRAM_BOT_TOKEN",
    "TELEGRAM_HOME_CHANNEL",
    "TELEGRAM_HOME_CHANNEL_NAME",
    "TOGETHER_API_KEY",
    "UPSTAGE_API_KEY",
    "VERTEX_CREDENTIALS_PATH",
    "WHATSAPP_ALLOWED_USERS",
    "WHATSAPP_ENABLED",
    "WHATSAPP_MODE",
    "XAI_API_KEY",
    "ZAI_API_KEY",
    "Z_AI_API_KEY",
];

pub const SUBPROCESS_ENV_BLOCKLIST_PREFIXES: &[&str] = &[
    "TOOL_GATEWAY_",
    "HERMES_MANAGED_TOOL_GATEWAY_",
    "HERMES_GATEWAY_",
    "HERMES_HTTP_",
    OP_SESSION_ENV_PREFIX,
];

/// Names the credential pattern matches that children still receive: the general AWS
/// credentials the AWS tools read, and a setting that holds no secret.
pub const CREDENTIAL_PATTERN_EXCEPTIONS: &[&str] = &[
    "AWS_CONTAINER_AUTHORIZATION_TOKEN",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SECURITY_TOKEN",
    "AWS_SESSION_TOKEN",
    "HERMES_TOKEN_STORE_CREDENTIAL_STORE",
];

#[cfg(unix)]
const SANE_PATH_ENTRIES: &[&str] = &[
    "/usr/local/bin",
    "/usr/bin",
    "/bin",
    "/usr/sbin",
    "/sbin",
    "/opt/homebrew/bin",
    "/opt/homebrew/sbin",
];

/// Whether `key` is shaped like a credential name. Lowercase letters count only on Windows,
/// where names ignore case.
fn is_credential_pattern_env_key(key: &str) -> bool {
    (cfg!(windows) || !key.bytes().any(|b| b.is_ascii_lowercase()))
        && crate::secret_values::is_secret_name(key)
        && !matches_any_env_key(key, CREDENTIAL_PATTERN_EXCEPTIONS)
}

/// Warns, once per name, that only the credential pattern kept `key` from a child, and names
/// the setting that passes it. Silent when a `_HERMES_FORCE_<KEY>` override passes it anyway.
pub fn warn_withheld_by_pattern(key: &str) {
    static WARNED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    if !is_credential_pattern_env_key(key)
        || should_strip_subprocess_env_key(key, true)
        || matches_any_env_key(key, SUBPROCESS_ENV_BLOCKLIST_EXACT)
        || std::env::var_os(format!("{SUBPROCESS_ENV_FORCE_PREFIX}{key}")).is_some()
    {
        return;
    }
    if WARNED
        .lock()
        .is_ok_and(|mut warned| warned.insert(key.to_string()))
    {
        tracing::warn!(
            "{key} is not passed to child processes because its name looks like a credential. If \
             a command you run needs it, add it to terminal.env_passthrough in config.yaml and \
             restart; do not add the agent's own provider or gateway keys."
        );
    }
}

/// Whether `key` is stripped from subprocess environments; on Windows, matches ASCII case-insensitively.
pub fn should_strip_subprocess_env_key(key: &str, inherit_credentials: bool) -> bool {
    matches_any_env_key(key, SUBPROCESS_ALWAYS_STRIP_KEYS)
        || SUBPROCESS_ENV_BLOCKLIST_PREFIXES
            .iter()
            .any(|prefix| env_key_starts_with(key, prefix))
        || (!inherit_credentials
            && (matches_any_env_key(key, SUBPROCESS_ENV_BLOCKLIST_EXACT)
                || is_credential_pattern_env_key(key)))
        || is_subprocess_env_control_key(key)
}

#[cfg(unix)]
pub fn normalize_subprocess_path(path: Option<&str>) -> String {
    let Some(path) = path.filter(|value| !value.trim().is_empty()) else {
        return SANE_PATH_ENTRIES.join(":");
    };
    if std::env::split_paths(path).any(|entry| entry == std::path::Path::new("/usr/bin")) {
        return path.to_string();
    }

    let mut entries: Vec<String> = std::env::split_paths(path)
        .map(|entry| entry.to_string_lossy().to_string())
        .filter(|entry| !entry.is_empty())
        .collect();
    for sane in SANE_PATH_ENTRIES {
        if !entries.iter().any(|entry| entry == sane) {
            entries.push((*sane).to_string());
        }
    }
    entries.join(":")
}

pub fn hermes_subprocess_env(inherit_credentials: bool) -> BTreeMap<String, String> {
    let mut env = hermes_subprocess_env_from(utf8_env_vars(), inherit_credentials);
    // A child must use the same profile selected at startup, even after home adoption.
    copy_runtime_key(&mut env, "HERMES_HOME");
    env
}

fn copy_runtime_key(env: &mut BTreeMap<String, String>, key: &str) {
    #[cfg(windows)]
    env.retain(|name, _| !env_key_eq(name, key));
    if let Ok(value) = crate::runtime_env::var(key) {
        env.insert(key.to_owned(), value);
    } else {
        env.remove(key);
    }
}

/// The process environment's entries whose name and value are both UTF-8;
/// `std::env::vars` panics on any other, and a map of strings cannot hold it.
fn utf8_env_vars() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
}

pub fn hermes_subprocess_env_from<I, K, V>(
    vars: I,
    inherit_credentials: bool,
) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: Into<String>,
    V: Into<String>,
{
    let mut env = BTreeMap::new();
    for (key, value) in vars {
        let key = key.into();
        if should_strip_subprocess_env_key(&key, inherit_credentials) {
            continue;
        }
        env.insert(key, value.into());
    }
    // Windows keeps the inherited PATH. The sane entries are POSIX
    // directories (`/usr/bin` would search `C:\usr\bin`), and a `:`-joined
    // list hides every Windows directory from the child.
    #[cfg(unix)]
    {
        let path = normalize_subprocess_path(env.get("PATH").map(String::as_str));
        env.insert("PATH".to_string(), path);
    }
    env
}

#[cfg(test)]
#[path = "subprocess_env_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "subprocess_env_vault_tests.rs"]
mod vault_tests;
