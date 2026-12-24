//! Bounded read-only RPCs for plugin catalog lookup (`plugins.catalog.lookup`),
//! connector inventory (`connectors.catalog`, `connectors.list`), MCP server
//! status (`mcp.servers.status`).

use std::collections::BTreeMap;

use hermes_agent::plugins::PluginScan;
use hermes_config::{McpServerEntry, PlatformConfig};
use serde_json::{json, Map, Value};

use super::{ready, Handler, Request, RpcError, INVALID_PARAMS};

const MAX_QUERY_LEN: usize = 128;
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 100;

/// Methods served by this area.
pub(super) const METHODS: &[(&str, Handler)] = &[
    ("plugins.catalog.lookup", |r| {
        Box::pin(plugins_catalog_lookup(r, MAX_PLUGIN_ENTRIES))
    }),
    ("connectors.catalog", |r| ready(connectors_catalog(&r))),
    ("connectors.list", |r| ready(connectors_list(&r))),
    ("mcp.servers.status", |r| ready(mcp_servers_status(&r))),
];

const PLUGIN_CATALOG: &[(&str, &str, &str, &str)] = &[
    (
        "browser",
        "Browser Automation",
        "web",
        "Headless browser navigation and page inspection",
    ),
    (
        "cron",
        "Scheduled Jobs",
        "automation",
        "Recurring and one-shot background job scheduling",
    ),
    (
        "mcp",
        "MCP Bridge",
        "integration",
        "Model Context Protocol stdio and HTTP tool servers",
    ),
    (
        "memory",
        "Long-Term Memory",
        "memory",
        "Persistent cross-session memory notes and recall",
    ),
    (
        "skills",
        "Skills Library",
        "skills",
        "Local and community reusable agent skills",
    ),
    (
        "terminal",
        "Host Terminal",
        "execution",
        "Scoped shell command execution and PTY sessions",
    ),
    (
        "vision",
        "Vision Analysis",
        "media",
        "Image inspection and visual document understanding",
    ),
    (
        "web",
        "Web Search",
        "web",
        "Web search and public document extraction",
    ),
];

const CONNECTOR_CATALOG: &[(&str, &str, &str)] = &[
    ("api_server", "API Server", "automation"),
    ("bluebubbles", "BlueBubbles", "messaging"),
    ("dingtalk", "DingTalk", "messaging"),
    ("discord", "Discord", "messaging"),
    ("email", "Email", "messaging"),
    ("feishu", "Feishu", "messaging"),
    ("homeassistant", "Home Assistant", "automation"),
    ("matrix", "Matrix", "messaging"),
    ("mattermost", "Mattermost", "messaging"),
    ("ntfy", "ntfy", "notifications"),
    ("qqbot", "QQBot", "messaging"),
    ("signal", "Signal", "messaging"),
    ("slack", "Slack", "messaging"),
    ("sms", "SMS", "messaging"),
    ("teams", "Microsoft Teams", "messaging"),
    ("telegram", "Telegram", "messaging"),
    ("webhook", "Webhook", "automation"),
    ("wecom", "WeCom", "messaging"),
    ("wecom_callback", "WeCom Callback", "messaging"),
    ("weixin", "Weixin", "messaging"),
    ("whatsapp", "WhatsApp", "messaging"),
];

fn invalid(msg: impl Into<String>) -> RpcError {
    (INVALID_PARAMS, msg.into())
}

pub(super) fn parse_query(params: &Map<String, Value>) -> Result<String, RpcError> {
    let Some(val) = params.get("query") else {
        return Ok(String::new());
    };
    if val.is_null() {
        return Ok(String::new());
    }
    let Some(raw) = val.as_str() else {
        return Err(invalid("query must be a string"));
    };
    let trimmed = raw.trim();
    if trimmed.len() > MAX_QUERY_LEN || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err(invalid(
            "query must be <= 128 bytes without control characters",
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn parse_limit(params: &Map<String, Value>) -> Result<usize, RpcError> {
    let Some(val) = params.get("limit") else {
        return Ok(DEFAULT_LIMIT);
    };
    if val.is_null() {
        return Ok(DEFAULT_LIMIT);
    }
    let Some(raw) = val.as_u64() else {
        return Err(invalid("limit must be a positive integer"));
    };
    if raw == 0 || raw > MAX_LIMIT as u64 {
        return Err(invalid("limit must be within 1..=100"));
    }
    Ok(raw as usize)
}

fn parse_bool_flag(params: &Map<String, Value>, key: &str) -> Result<bool, RpcError> {
    let Some(val) = params.get(key) else {
        return Ok(false);
    };
    if val.is_null() {
        return Ok(false);
    }
    val.as_bool()
        .ok_or_else(|| invalid(format!("{key} must be a boolean")))
}

const MAX_PLUGIN_ENTRIES: usize = 4096;

struct PluginRow {
    id: String,
    title: String,
    category: String,
    description: String,
    installed: bool,
    builtin: bool,
}

fn plugin_rows(names: Vec<String>) -> BTreeMap<String, PluginRow> {
    let mut rows: BTreeMap<String, PluginRow> = BTreeMap::new();
    for &(id, title, category, description) in PLUGIN_CATALOG {
        rows.insert(
            id.to_string(),
            PluginRow {
                id: id.to_string(),
                title: title.to_string(),
                category: category.to_string(),
                description: description.to_string(),
                installed: false,
                builtin: true,
            },
        );
    }
    for name in names {
        rows.entry(name.clone())
            .and_modify(|row| row.installed = true)
            .or_insert(PluginRow {
                id: name.clone(),
                title: name,
                category: "local".to_string(),
                description: "Locally installed plugin".to_string(),
                installed: true,
                builtin: false,
            });
    }

    rows
}

pub(super) fn discovery_failure(_: tokio::task::JoinError) -> RpcError {
    (-32603, "Plugin discovery failed".into())
}

pub(super) async fn plugins_catalog_lookup(
    req: Request,
    scan_limit: usize,
) -> Result<Value, RpcError> {
    let query = parse_query(&req.params)?;
    let limit = parse_limit(&req.params)?;
    let installed_only = parse_bool_flag(&req.params, "installed_only")?;

    let home = req.chat.home.clone();
    let (plugins, status) = tokio::task::spawn_blocking(move || {
        hermes_agent::PluginManager::discover_plugins_bounded(&home, scan_limit, |plugin| {
            let name = plugin.manifest.name;
            (!name.is_empty() && name.len() <= MAX_QUERY_LEN && !name.chars().any(char::is_control))
                .then_some(name)
        })
    })
    .await
    .map_err(discovery_failure)?;
    // Never return a filesystem-order subset with a misleading total.
    match status {
        PluginScan::Complete => {}
        PluginScan::EntryLimit => {
            return Err((-32603, "Plugin directory entry limit exceeded".into()));
        }
        PluginScan::ReadError => return Err((-32603, "Plugin discovery failed".into())),
    }
    let matched: Vec<Value> = plugin_rows(plugins)
        .into_values()
        .filter(|row| !installed_only || row.installed)
        .filter(|row| {
            query.is_empty()
                || row.id.to_ascii_lowercase().contains(&query)
                || row.title.to_ascii_lowercase().contains(&query)
                || row.category.to_ascii_lowercase().contains(&query)
                || row.description.to_ascii_lowercase().contains(&query)
        })
        .map(|row| {
            json!({
                "id": row.id,
                "title": row.title,
                "category": row.category,
                "description": row.description,
                "installed": row.installed,
                "builtin": row.builtin,
            })
        })
        .collect();

    let total = matched.len();
    let truncated = total > limit;
    let entries: Vec<Value> = matched.into_iter().take(limit).collect();
    Ok(json!({
        "query": query,
        "total": total,
        "truncated": truncated,
        "entries": entries,
    }))
}

fn connectors_catalog(req: &Request) -> Result<Value, RpcError> {
    let query = parse_query(&req.params)?;
    let entries: Vec<Value> = CONNECTOR_CATALOG
        .iter()
        .filter(|&&(id, name, cat)| {
            id.contains(&query)
                || name.to_ascii_lowercase().contains(&query)
                || cat.contains(&query)
        })
        .map(|&(id, display_name, category)| {
            let cfg = req.chat.config.platforms.get(id);
            json!({
                "id": id,
                "display_name": display_name,
                "category": category,
                "configured": cfg.is_some(),
                "enabled": cfg.is_some_and(|c| c.enabled),
            })
        })
        .collect();
    Ok(json!({
        "query": query,
        "total": entries.len(),
        "entries": entries,
    }))
}

fn connector_policy_row(id: &str, cfg: &PlatformConfig) -> Value {
    let extra = |key: &str| {
        cfg.extra
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    };
    let has_token = cfg.token.as_deref().is_some_and(|t| !t.trim().is_empty())
        || extra("token")
        || (matches!(id, "api_server" | "sms") && extra("auth_token"))
        || (id == "matrix" && extra("access_token"))
        || (id == "homeassistant" && extra("long_lived_token"));
    let has_webhook = cfg
        .webhook_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty())
        || (id == "webhook" && (has_token || extra("secret")));
    json!({
        "id": id,
        "enabled": cfg.enabled,
        "has_token": has_token,
        "has_webhook": has_webhook,
        "require_mention": cfg.require_mention,
        "group_sessions_per_user": cfg.group_sessions_per_user,
        "unauthorized_dm_behavior": format!("{:?}", cfg.unauthorized_dm_behavior).to_ascii_lowercase(),
    })
}

fn connectors_list(req: &Request) -> Result<Value, RpcError> {
    let sorted: BTreeMap<&str, &PlatformConfig> = req
        .chat
        .config
        .platforms
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    let entries: Vec<Value> = sorted
        .into_iter()
        .map(|(id, cfg)| connector_policy_row(id, cfg))
        .collect();
    Ok(json!({
        "count": entries.len(),
        "connectors": entries,
    }))
}

pub(super) fn redact_endpoint_url(raw: &str) -> String {
    match url::Url::parse(raw.trim()) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => url.origin().ascii_serialization(),
        _ => "[invalid-url]".to_string(),
    }
}

pub(super) fn server_label(name: &str, index: usize) -> String {
    if name.contains("://") {
        return format!("{} #{}", redact_endpoint_url(name), index + 1);
    }
    if name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._ ".contains(&b))
    {
        return name.to_owned();
    }
    format!("[redacted] #{}", index + 1)
}

const MCP_CONTEXT_VARS: &[&str] = &[
    "userHome",
    "workspaceFolder",
    "workspaceFolderBasename",
    "pathSeparator",
    "/",
];

const MCP_SAFE_ENV_UPPER: &[&str] = &[
    "ALLUSERSPROFILE",
    "APPDATA",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "COMMONPROGRAMW6432",
    "COMPUTERNAME",
    "COMSPEC",
    "HOME",
    "HOMEDRIVE",
    "HOMEPATH",
    "LANG",
    "LC_ALL",
    "LOCALAPPDATA",
    "NODEFAULTCURRENTDIRECTORYINEXEPATH",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "PATH",
    "PATHEXT",
    "PROCESSOR_ARCHITECTURE",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "PROGRAMW6432",
    "PUBLIC",
    "SHELL",
    "SYSTEMDRIVE",
    "SYSTEMROOT",
    "TEMP",
    "TERM",
    "TMP",
    "TMPDIR",
    "USER",
    "USERDOMAIN",
    "USERNAME",
    "USERPROFILE",
    "WINDIR",
];

const MCP_DENY_ENV_PREFIXES: &[&str] = &["LD_", "DYLD_", "GIT_CONFIG_"];

const MCP_DENY_ENV_UPPER: &[&str] = &[
    "BASH_ENV",
    "BROWSER",
    "CLASSPATH",
    "EDITOR",
    "ENV",
    "EXINIT",
    "GATEWAY_STATUS_REPORT_URL",
    "GIT_ASKPASS",
    "GIT_DIR",
    "GIT_EDITOR",
    "GIT_EXEC_PATH",
    "GIT_EXTERNAL_DIFF",
    "GIT_PAGER",
    "GIT_PROXY_COMMAND",
    "GIT_SEQUENCE_EDITOR",
    "GIT_SHELL",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_TEMPLATE_DIR",
    "GOFLAGS",
    "HERMES_ACCEPT_HOOKS",
    "HERMES_CONFIG",
    "HERMES_CONFIG_PATH",
    "HERMES_CRON_SESSION",
    "HERMES_ENV",
    "HERMES_ENV_PATH",
    "HERMES_EXEC_ASK",
    "HERMES_GATEWAY_SESSION",
    "HERMES_HOME",
    "HERMES_INSTALL_STATE_DIR",
    "HERMES_INTERACTIVE",
    "HERMES_MANAGED_DIR",
    "HERMES_OPTIONAL_MCPS",
    "HERMES_POOL_CLAIM_SECRET",
    "HERMES_PROFILE",
    "HERMES_REDACT_SECRETS",
    "HERMES_SESSION_KEY",
    "HERMES_SESSION_PLATFORM",
    "HERMES_SINGLE_QUERY_SESSION",
    "HERMES_YOLO_MODE",
    "JAVA_TOOL_OPTIONS",
    "JDK_JAVA_OPTIONS",
    "MANPAGER",
    "NODE_OPTIONS",
    "NODE_PATH",
    "PAGER",
    "PERL5LIB",
    "PERL5OPT",
    "PERLLIB",
    "PROMPT_COMMAND",
    "PYTHONBREAKPOINT",
    "PYTHONCASEOK",
    "PYTHONEXECUTABLE",
    "PYTHONHOME",
    "PYTHONNOUSERSITE",
    "PYTHONPATH",
    "PYTHONSTARTUP",
    "PYTHONUSERBASE",
    "RUBYLIB",
    "RUBYOPT",
    "RUSTFLAGS",
    "SSH_ASKPASS",
    "SUDO_ASKPASS",
    "VIMINIT",
    "VISUAL",
    "ZDOTDIR",
    "_JAVA_OPTIONS",
];

fn is_rotatable_env_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 128
        || !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        || !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return false;
    }
    let upper = key.to_ascii_uppercase();
    !MCP_SAFE_ENV_UPPER.contains(&upper.as_str())
        && !MCP_DENY_ENV_PREFIXES
            .iter()
            .any(|prefix| upper.starts_with(prefix))
        && !MCP_DENY_ENV_UPPER.contains(&upper.as_str())
}

fn has_rotatable_env_refs_in_entry(entry: &McpServerEntry) -> bool {
    let sources = entry
        .url
        .as_deref()
        .into_iter()
        .chain(entry.headers.values().map(String::as_str));
    for text in sources {
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            let after = &rest[start + 2..];
            let Some(end) = after.find('}') else {
                break;
            };
            let raw_ref = after[..end].trim();
            rest = &after[end + 1..];
            if MCP_CONTEXT_VARS.contains(&raw_ref) {
                continue;
            }
            let name = raw_ref
                .strip_prefix("env:")
                .map(str::trim)
                .unwrap_or(raw_ref);
            if is_rotatable_env_key(name) {
                return true;
            }
        }
    }
    false
}

/// Normalises runtime MCP connection and authentication flags into a canonical
/// `(state, recommended_action)` pair.
///
/// When static credentials were rejected on a literal-header server with no
/// rotatable `${VAR}` references, `recommended_action` is `None` because an
/// interactive authorize flow has no `.env` secret to replace.
#[must_use]
pub(super) fn normalize_mcp_auth_state(
    disabled: bool,
    needs_auth: bool,
    credentials_rejected: bool,
    has_headers: bool,
    has_rotatable_env_refs: bool,
    connected: bool,
    has_error: bool,
) -> (&'static str, Option<&'static str>) {
    if disabled {
        return ("disabled", Some("enable"));
    }
    if credentials_rejected {
        let action = if has_headers && !has_rotatable_env_refs {
            None
        } else {
            Some("authorize")
        };
        return ("needs_auth", action);
    }
    if needs_auth {
        return ("needs_auth", Some("authorize"));
    }
    if connected {
        return ("connected", None);
    }
    if has_error {
        return ("error", None);
    }
    ("disconnected", None)
}

fn mcp_server_row((index, entry): (usize, &McpServerEntry)) -> Value {
    let (transport, endpoint) = match entry.url.as_deref() {
        Some(raw_url) => ("http", Some(redact_endpoint_url(raw_url))),
        None => (
            "stdio",
            entry
                .command
                .as_deref()
                .and_then(|cmd| cmd.split_whitespace().next())
                // A first word can be a variable assignment or a private path.
                .filter(|word| {
                    word.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
                })
                .map(str::to_string),
        ),
    };
    let header_names: Vec<&str> = entry.headers.keys().map(String::as_str).collect();
    let has_headers = !entry.headers.is_empty();
    let rotatable_env_refs = has_rotatable_env_refs_in_entry(entry);
    let auth_mode = if has_headers { "header" } else { "none" };
    let oauth_eligible = entry.url.is_some() && !has_headers;
    let (auth_state, _) = normalize_mcp_auth_state(
        false,
        false,
        false,
        has_headers,
        rotatable_env_refs,
        false,
        false,
    );
    json!({
        "name": server_label(&entry.name, index),
        "transport": transport,
        "endpoint": endpoint,
        "header_names": header_names,
        "header_count": entry.headers.len(),
        "headers_redacted": true,
        "auth_mode": auth_mode,
        "auth_state": auth_state,
        "rotatable_env_refs": rotatable_env_refs,
        "oauth_eligible": oauth_eligible,
        "supports_parallel_tool_calls": entry.supports_parallel_tool_calls,
        "keepalive_interval": entry.keepalive_interval,
    })
}

fn mcp_servers_status(req: &Request) -> Result<Value, RpcError> {
    let mut entries: Vec<&McpServerEntry> = req.chat.config.mcp_servers.iter().collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let servers: Vec<Value> = entries
        .into_iter()
        .enumerate()
        .map(mcp_server_row)
        .collect();
    Ok(json!({
        "tool_mode": format!("{:?}", req.chat.config.mcp_tool_mode).to_ascii_lowercase(),
        "server_count": servers.len(),
        "servers": servers,
    }))
}

#[cfg(test)]
mod mcp_auth_state_tests {
    use std::collections::BTreeMap;

    use hermes_config::McpServerEntry;

    use super::{has_rotatable_env_refs_in_entry, mcp_server_row, normalize_mcp_auth_state};

    #[test]
    fn normalize_mcp_auth_state_maps_all_states_and_literal_header_action() {
        assert_eq!(
            normalize_mcp_auth_state(true, true, true, true, true, true, true),
            ("disabled", Some("enable"))
        );
        assert_eq!(
            normalize_mcp_auth_state(false, true, false, false, false, false, false),
            ("needs_auth", Some("authorize"))
        );
        // Rotatable ${VAR} header lets authorize replace the .env secret.
        assert_eq!(
            normalize_mcp_auth_state(false, false, true, true, true, false, false),
            ("needs_auth", Some("authorize"))
        );
        // Literal static header has nothing in .env for authorize to replace.
        assert_eq!(
            normalize_mcp_auth_state(false, false, true, true, false, false, false),
            ("needs_auth", None)
        );
        // Non-header credential rejection (e.g. stored bearer token) stays authorisable.
        assert_eq!(
            normalize_mcp_auth_state(false, false, true, false, false, false, false),
            ("needs_auth", Some("authorize"))
        );
        assert_eq!(
            normalize_mcp_auth_state(false, false, false, false, false, true, false),
            ("connected", None)
        );
        assert_eq!(
            normalize_mcp_auth_state(false, false, false, false, false, false, true),
            ("error", None)
        );
        assert_eq!(
            normalize_mcp_auth_state(false, false, false, false, false, false, false),
            ("disconnected", None)
        );
        assert_eq!(
            normalize_mcp_auth_state(false, true, true, true, false, false, false),
            ("needs_auth", None)
        );
    }

    #[test]
    fn mcp_server_row_classifies_auth_mode_rotatable_refs_and_oauth_eligibility() {
        let mut rotatable_headers = BTreeMap::new();
        rotatable_headers.insert(
            "Authorization".into(),
            "Bearer ${env:LINEAR_API_KEY}".into(),
        );
        let rotatable = McpServerEntry {
            name: "linear".into(),
            url: Some("https://mcp.linear.app/mcp".into()),
            headers: rotatable_headers,
            ..McpServerEntry::default()
        };
        assert!(has_rotatable_env_refs_in_entry(&rotatable));
        let row = mcp_server_row((0, &rotatable));
        assert_eq!(row["auth_mode"], "header");
        assert_eq!(row["rotatable_env_refs"], true);
        assert_eq!(row["oauth_eligible"], false);
        assert_eq!(row["auth_state"], "disconnected");

        let mut safe_or_denied = BTreeMap::new();
        safe_or_denied.insert(
            "X-Info".into(),
            "${workspaceFolder} ${HOME} ${LD_PRELOAD} ${HERMES_HOME} ${1BAD} ${UNCLOSED".into(),
        );
        let literal = McpServerEntry {
            name: "literal".into(),
            url: Some("https://api.example.test/mcp".into()),
            headers: safe_or_denied,
            ..McpServerEntry::default()
        };
        assert!(!has_rotatable_env_refs_in_entry(&literal));
        let literal_row = mcp_server_row((1, &literal));
        assert_eq!(literal_row["auth_mode"], "header");
        assert_eq!(literal_row["rotatable_env_refs"], false);
        assert_eq!(literal_row["oauth_eligible"], false);

        let oauth_candidate = McpServerEntry {
            name: "oauth_ready".into(),
            url: Some("https://mcp.example.test/mcp".into()),
            ..McpServerEntry::default()
        };
        let oauth_row = mcp_server_row((2, &oauth_candidate));
        assert_eq!(oauth_row["auth_mode"], "none");
        assert_eq!(oauth_row["rotatable_env_refs"], false);
        assert_eq!(oauth_row["oauth_eligible"], true);

        let stdio = McpServerEntry {
            name: "local".into(),
            command: Some("npx server".into()),
            ..McpServerEntry::default()
        };
        let stdio_row = mcp_server_row((3, &stdio));
        assert_eq!(stdio_row["oauth_eligible"], false);
    }
}
