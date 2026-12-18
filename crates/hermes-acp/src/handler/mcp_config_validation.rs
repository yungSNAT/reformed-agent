//! Hardened validation for session-supplied ACP MCP server configurations.
//!
//! Rejects unsafe transport schemes, duplicate server names, empty commands,
//! control characters or header injection, and workspace-escaping relative
//! paths while preserving all valid existing ACP MCP server configurations.

use hermes_mcp::{sanitize_mcp_name_component, McpServerConfig as HermesMcpServerConfig};
use std::collections::HashSet;
use std::fmt;
use std::path::{Component, Path};
use url::Url;

use crate::protocol::{EnvVar, McpServerConfig};
use crate::session::{validate_raw_path_str, WorkspaceBoundary};

/// Failure returned when validating session-supplied ACP MCP server configs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub enum McpConfigValidationError {
    /// Server name was empty or sanitized to an empty identifier.
    EmptyServerName,
    /// Two servers in the same session resolved to the same sanitized name.
    DuplicateServerName { name: String },
    /// Stdio server command was empty or whitespace-only.
    EmptyCommand { server: String },
    /// Remote HTTP/SSE server URL could not be parsed.
    InvalidUrl { server: String, reason: String },
    /// Remote HTTP/SSE server used a transport scheme other than `http` or `https`.
    UnsafeTransportScheme { server: String, scheme: String },
    /// A server field, header, or env variable failed validation.
    InvalidField {
        server: String,
        field: &'static str,
        detail: String,
    },
    /// Stdio command or relative path argument attempted to escape the workspace.
    WorkspaceEscape {
        server: String,
        path: String,
        reason: String,
    },
}

impl fmt::Display for McpConfigValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyServerName => write!(f, "MCP server name must not be empty"),
            Self::DuplicateServerName { name } => {
                write!(f, "duplicate MCP server name in session config: '{name}'")
            }
            Self::EmptyCommand { server } => {
                write!(f, "MCP stdio server '{server}' command must not be empty")
            }
            Self::InvalidUrl { server, reason } => {
                write!(f, "MCP remote server '{server}' has invalid URL: {reason}")
            }
            Self::UnsafeTransportScheme { server, scheme } => write!(
                f,
                "MCP remote server '{server}' uses disallowed transport scheme '{scheme}' (only http and https are allowed)"
            ),
            Self::InvalidField {
                server,
                field,
                detail,
            } => write!(
                f,
                "MCP server '{server}' field '{field}' is invalid: {detail}"
            ),
            Self::WorkspaceEscape {
                server,
                path,
                reason,
            } => write!(
                f,
                "MCP stdio server '{server}' path '{path}' escapes workspace boundary: {reason}"
            ),
        }
    }
}

impl std::error::Error for McpConfigValidationError {}

/// Validate a full session list of ACP MCP server configs, rejecting duplicate
/// server names, unsafe schemes, empty commands, and workspace escapes.
pub fn validate_session_mcp_servers(
    servers: &[McpServerConfig],
    workspace: Option<&WorkspaceBoundary>,
) -> Result<Vec<(String, HermesMcpServerConfig)>, McpConfigValidationError> {
    let mut seen = HashSet::new();
    let mut validated = Vec::with_capacity(servers.len());
    for server in servers {
        let (name, config) = validate_mcp_server_config(server, workspace)?;
        let dedup_key = name.to_ascii_lowercase();
        if !seen.insert(dedup_key) {
            return Err(McpConfigValidationError::DuplicateServerName { name });
        }
        validated.push((name, config));
    }
    Ok(validated)
}

/// Validate and convert one ACP MCP server config into a Hermes MCP server config.
pub fn validate_mcp_server_config(
    server: &McpServerConfig,
    workspace: Option<&WorkspaceBoundary>,
) -> Result<(String, HermesMcpServerConfig), McpConfigValidationError> {
    match server {
        McpServerConfig::Stdio {
            name,
            command,
            args,
            env,
        } => validate_stdio_server(name, command, args, env, workspace),
        McpServerConfig::Http {
            name,
            url,
            headers,
            keepalive_interval,
        }
        | McpServerConfig::Sse {
            name,
            url,
            headers,
            keepalive_interval,
        } => validate_remote_server(name, url, headers, *keepalive_interval),
    }
}

pub(crate) fn sanitized_server_name_for_dedup(server: &McpServerConfig) -> String {
    let raw = match server {
        McpServerConfig::Stdio { name, .. }
        | McpServerConfig::Http { name, .. }
        | McpServerConfig::Sse { name, .. } => name.as_str(),
    };
    sanitize_mcp_name_component(raw.trim()).to_ascii_lowercase()
}

pub(crate) fn validate_stdio_workspace_binding(
    server: &McpServerConfig,
    workspace: &WorkspaceBoundary,
) -> Result<(), McpConfigValidationError> {
    let McpServerConfig::Stdio {
        name,
        command,
        args,
        ..
    } = server
    else {
        return Ok(());
    };
    let server_name = sanitize_mcp_name_component(name.trim());
    let cmd = command.trim();
    if !cmd.is_empty() {
        validate_stdio_command_path(&server_name, cmd, Some(workspace))?;
    }
    validate_stdio_args(&server_name, args, Some(workspace))
}

pub(crate) fn bearer_token_from_headers(headers: &[EnvVar]) -> Option<String> {
    headers
        .iter()
        .find(|header| header.name.eq_ignore_ascii_case("authorization"))
        // Only the start: a trailing space must survive so "Bearer " strips to an empty token.
        .map(|header| header.value.trim_start())
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
                .unwrap_or(value)
                .trim()
                .to_string()
        })
        .filter(|value| !value.is_empty())
}

fn validate_server_name(raw: &str) -> Result<String, McpConfigValidationError> {
    if raw.chars().any(char::is_control) {
        return Err(invalid_field(
            raw.trim(),
            "name",
            "contains disallowed control characters",
        ));
    }
    let name = sanitize_mcp_name_component(raw.trim());
    if name.is_empty() {
        return Err(McpConfigValidationError::EmptyServerName);
    }
    Ok(name)
}

fn validate_stdio_server(
    name: &str,
    command: &str,
    args: &[String],
    env: &[EnvVar],
    workspace: Option<&WorkspaceBoundary>,
) -> Result<(String, HermesMcpServerConfig), McpConfigValidationError> {
    let name = validate_server_name(name)?;
    let cmd = command.trim();
    if cmd.is_empty() {
        return Err(McpConfigValidationError::EmptyCommand { server: name });
    }
    if cmd.chars().any(char::is_control) {
        return Err(invalid_field(
            &name,
            "command",
            "contains disallowed control characters",
        ));
    }
    validate_stdio_command_path(&name, cmd, workspace)?;
    validate_stdio_args(&name, args, workspace)?;
    let config = apply_stdio_env(&name, HermesMcpServerConfig::stdio(cmd, args.to_vec()), env)?;
    Ok((name, config))
}

fn apply_stdio_env(
    server: &str,
    mut config: HermesMcpServerConfig,
    env: &[EnvVar],
) -> Result<HermesMcpServerConfig, McpConfigValidationError> {
    for item in env {
        let env_name = item.name.trim();
        if env_name.is_empty() {
            continue;
        }
        if env_name.contains('=') || env_name.chars().any(char::is_control) {
            return Err(invalid_field(
                server,
                "env",
                &format!("invalid env var name '{env_name}'"),
            ));
        }
        if item.value.contains('\0') {
            return Err(invalid_field(
                server,
                "env",
                &format!("env var '{env_name}' contains a NUL byte"),
            ));
        }
        config = config.with_env(env_name, item.value.clone());
    }
    Ok(config)
}

fn validate_stdio_command_path(
    server: &str,
    command: &str,
    workspace: Option<&WorkspaceBoundary>,
) -> Result<(), McpConfigValidationError> {
    if !is_path_like_command(command) {
        return Ok(());
    }
    if has_parent_dir_segment(command) {
        return Err(workspace_escape(
            server,
            command,
            "parent directory traversal ('..') is not allowed",
        ));
    }
    validate_raw_path_str(command, cfg!(windows))
        .map_err(|err| workspace_escape(server, command, &err.to_string()))?;
    if !is_rooted_path(command) {
        if let Some(boundary) = workspace {
            boundary
                .resolve_path(command)
                .map_err(|err| workspace_escape(server, command, &err.to_string()))?;
        }
    }
    Ok(())
}

fn validate_stdio_args(
    server: &str,
    args: &[String],
    workspace: Option<&WorkspaceBoundary>,
) -> Result<(), McpConfigValidationError> {
    for arg in args {
        if arg.contains('\0') {
            return Err(invalid_field(server, "args", "argument contains NUL byte"));
        }
        let candidate = arg_path_candidate(arg);
        if has_parent_dir_segment(candidate) {
            return Err(workspace_escape(
                server,
                candidate,
                "parent directory traversal ('..') is not allowed",
            ));
        }
        if is_explicit_relative_path(candidate) {
            if let Some(boundary) = workspace {
                boundary
                    .resolve_path(candidate)
                    .map_err(|err| workspace_escape(server, candidate, &err.to_string()))?;
            }
        }
    }
    Ok(())
}

fn validate_remote_server(
    name: &str,
    url: &str,
    headers: &[EnvVar],
    keepalive_interval: Option<u64>,
) -> Result<(String, HermesMcpServerConfig), McpConfigValidationError> {
    let name = validate_server_name(name)?;
    let trimmed_url = validate_remote_url(&name, url)?;
    validate_headers(&name, headers)?;

    let mut config = HermesMcpServerConfig::http(trimmed_url);
    if let Some(seconds) = keepalive_interval {
        config = config.with_keepalive_interval(seconds);
    }
    if let Some(auth) = super::bearer_auth_from_headers(headers) {
        config = config.with_auth(auth);
    }
    // Other headers the client names (an API key header, say) go
    // with every request; Authorization travels as the token above.
    config.headers = headers
        .iter()
        .filter(|h| {
            !h.name.trim().is_empty() && !h.name.trim().eq_ignore_ascii_case("authorization")
        })
        .map(|h| (h.name.trim().to_string(), h.value.clone()))
        .collect();
    Ok((name, config))
}

fn validate_remote_url<'a>(
    server: &str,
    url: &'a str,
) -> Result<&'a str, McpConfigValidationError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(McpConfigValidationError::InvalidUrl {
            server: server.to_string(),
            reason: "URL must not be empty".to_string(),
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(invalid_field(
            server,
            "url",
            "URL contains disallowed control characters",
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|err| McpConfigValidationError::InvalidUrl {
        server: server.to_string(),
        reason: err.to_string(),
    })?;
    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https") {
        return Err(McpConfigValidationError::UnsafeTransportScheme {
            server: server.to_string(),
            scheme: scheme.to_string(),
        });
    }
    Ok(trimmed)
}

fn validate_headers(server: &str, headers: &[EnvVar]) -> Result<(), McpConfigValidationError> {
    for header in headers {
        let header_name = header.name.trim();
        if header_name.is_empty() {
            continue;
        }
        let bad_name = header_name.contains(':')
            || header_name
                .chars()
                .any(|ch| ch.is_control() || ch.is_whitespace());
        let bad_value = header
            .value
            .chars()
            .any(|ch| matches!(ch, '\r' | '\n' | '\0'));
        if bad_name || bad_value {
            return Err(invalid_field(
                server,
                "headers",
                &format!("invalid header '{header_name}'"),
            ));
        }
    }
    Ok(())
}

fn invalid_field(server: &str, field: &'static str, detail: &str) -> McpConfigValidationError {
    McpConfigValidationError::InvalidField {
        server: server.to_string(),
        field,
        detail: detail.to_string(),
    }
}

fn workspace_escape(server: &str, path: &str, reason: &str) -> McpConfigValidationError {
    McpConfigValidationError::WorkspaceEscape {
        server: server.to_string(),
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

fn is_path_like_command(command: &str) -> bool {
    command.contains('/')
        || command.contains('\\')
        || command == "."
        || command == ".."
        || command.contains(':')
}

fn is_rooted_path(raw: &str) -> bool {
    Path::new(raw)
        .components()
        .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
}

fn has_parent_dir_segment(text: &str) -> bool {
    text.split(['/', '\\']).any(|segment| segment == "..")
}

fn arg_path_candidate(arg: &str) -> &str {
    match arg.strip_prefix('-').and_then(|rest| rest.split_once('=')) {
        Some((_, value)) => value,
        None => arg,
    }
}

fn is_explicit_relative_path(text: &str) -> bool {
    text.starts_with("./")
        || text.starts_with("../")
        || text.starts_with(".\\")
        || text.starts_with("..\\")
}
