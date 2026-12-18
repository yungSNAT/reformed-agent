//! URL-bound MCP authentication storage and hardened secret-file persistence.
//!
//! Stores per-server tokens in `mcp_auth.json` bound to each HTTP server's
//! canonical URL and origin, using atomic same-directory temp writes with
//! owner-only permissions (`0o600` on Unix; protected owner-only DACL on
//! Windows) and symlink refusal on both the target file and parent directory.

use std::fmt;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hermes_config::pinned_dir::PinnedDir;
use hermes_config::ConfigError;
use hermes_core::AgentError;
use reqwest::Url;
use serde_json::{Map, Value};

use crate::mcp_config::redact_display;

/// Filename of the MCP authentication store under the profile home directory.
pub const MCP_AUTH_FILENAME: &str = "mcp_auth.json";

/// Maximum accepted size of `mcp_auth.json` in bytes (1 MiB).
pub const MAX_MCP_AUTH_BYTES: u64 = 1_048_576;

const REDACTED_TOKEN: &str = "[REDACTED]";

/// Canonicalised HTTP/HTTPS MCP server URL and origin used to bind stored tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalMcpServerUrl {
    /// Normalised `scheme://host[:port][path]` without userinfo, query, or fragment,
    /// preserving case-sensitive paths including trailing slashes.
    pub url: String,
    /// ASCII serialisation of the `(scheme, host, port)` origin tuple.
    pub origin: String,
}

/// Validated HTTP/HTTPS MCP server URL safe to probe with `reqwest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedMcpProbeUrl {
    /// Parsed URL guaranteed to use `http://` or `https://` without embedded credentials.
    pub request_url: Url,
    /// Canonical URL and origin without query or fragment, preserving exact paths.
    pub canonical: CanonicalMcpServerUrl,
    /// True when `request_url` uses `https://` or loopback `http://`
    /// (`localhost`, `127.0.0.1`, or `::1`).
    pub allows_bearer_auth: bool,
}

/// Outcome of resolving a stored MCP auth token for a configured HTTP server URL.
#[derive(Clone, PartialEq, Eq)]
pub enum McpAuthLookup {
    /// Stored token matches the configured server's canonical URL and origin.
    Bound {
        /// Bearer token ready for an `Authorization` header.
        token: String,
        /// Canonical server URL recorded alongside the token.
        server_url: String,
    },
    /// No `mcp_auth.json` file or no saved entry for this server name.
    Missing,
    /// Saved entry has no bound `server_url` (legacy or non-HTTP entry); refused fail-closed.
    UnboundLegacy,
    /// Saved entry is bound to a different server URL or origin; refused fail-closed.
    UrlMismatch {
        /// Stored URL (redacted if unparseable) recorded on disk.
        stored_url: String,
        /// Canonical URL currently configured for the server.
        expected_url: String,
    },
}

impl fmt::Debug for McpAuthLookup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bound { server_url, .. } => f
                .debug_struct("Bound")
                .field("token", &REDACTED_TOKEN)
                .field("server_url", server_url)
                .finish(),
            Self::Missing => f.write_str("Missing"),
            Self::UnboundLegacy => f.write_str("UnboundLegacy"),
            Self::UrlMismatch {
                stored_url,
                expected_url,
            } => f
                .debug_struct("UrlMismatch")
                .field("stored_url", stored_url)
                .field("expected_url", expected_url)
                .finish(),
        }
    }
}

impl McpAuthLookup {
    /// Returns an actionable, secret-free re-authentication prompt when a stored
    /// token was refused due to missing or mismatched server URL binding.
    #[must_use]
    pub fn reauth_prompt(&self, server_name: &str) -> Option<String> {
        let shown = redact_display(server_name);
        match self {
            Self::Bound { .. } | Self::Missing => None,
            Self::UnboundLegacy => Some(format!(
                "stored MCP auth token for '{shown}' has no bound server URL; \
                 run `hermes mcp login {shown}` to re-authenticate"
            )),
            Self::UrlMismatch { .. } => Some(format!(
                "stored MCP auth token for '{shown}' is bound to a different server URL; \
                 run `hermes mcp login {shown}` to re-authenticate"
            )),
        }
    }
}

fn allows_bearer_transport(parsed: &Url) -> bool {
    parsed.scheme() == "https"
        || matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// Validates an HTTP/HTTPS MCP server URL before constructing an outbound probe.
///
/// Rejects non-HTTP(S) schemes, non-canonical authority delimiters, control
/// characters, backslashes, and embedded userinfo credentials. Strips query
/// parameters, fragments, and default ports (`80` / `443`) in `canonical` while
/// preserving case-sensitive paths including trailing slashes.
pub fn validate_mcp_probe_url(raw: &str) -> Result<ValidatedMcpProbeUrl, AgentError> {
    if raw.bytes().any(|b| b.is_ascii_control() || b == b'\\') {
        return Err(AgentError::Config("invalid MCP server URL".into()));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AgentError::Config("invalid MCP server URL".into()));
    }
    let parsed = Url::parse(trimmed).map_err(|_| {
        AgentError::Config(format!(
            "invalid MCP server URL '{}'",
            redact_display(trimmed)
        ))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AgentError::Config(format!(
            "MCP server URL must use http or https, got '{}'",
            parsed.scheme()
        )));
    }
    if has_embedded_authority_credentials(trimmed, &parsed) {
        return Err(AgentError::Config(
            "MCP server URL must use http(s)://host without embedded credentials".into(),
        ));
    }
    let origin = parsed.origin().ascii_serialization();
    let url = format!("{origin}{}", parsed.path());
    let allows_bearer_auth = allows_bearer_transport(&parsed);
    Ok(ValidatedMcpProbeUrl {
        request_url: parsed,
        canonical: CanonicalMcpServerUrl { url, origin },
        allows_bearer_auth,
    })
}

/// Canonicalises an MCP server URL for bearer-token binding.
///
/// Enforces all checks from [`validate_mcp_probe_url`] and additionally
/// requires `https://`, permitting cleartext `http://` only for loopback hosts
/// (`localhost`, `127.0.0.1`, or `::1`).
pub fn canonicalize_mcp_server_url(raw: &str) -> Result<CanonicalMcpServerUrl, AgentError> {
    let validated = validate_mcp_probe_url(raw)?;
    if !validated.allows_bearer_auth {
        return Err(AgentError::Config(
            "MCP server auth requires https:// or loopback http:// (localhost, 127.0.0.1, ::1)"
                .into(),
        ));
    }
    Ok(validated.canonical)
}

fn has_embedded_authority_credentials(trimmed: &str, parsed: &Url) -> bool {
    let has_parsed_userinfo = (parsed.username(), parsed.password()) != ("", None);
    let Some(rest) = trimmed
        .get(parsed.scheme().len()..)
        .and_then(|after| after.strip_prefix("://"))
    else {
        return true;
    };
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    has_parsed_userinfo || authority.is_empty() || authority.contains('@')
}

fn config_err_to_io(err: ConfigError) -> AgentError {
    AgentError::Io(err.to_string())
}

fn verify_parent_dir_no_symlink(path: &Path) -> Result<&Path, AgentError> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .ok_or_else(|| {
            AgentError::Io(format!(
                "MCP auth path has no parent directory: {}",
                path.display()
            ))
        })?;
    if path.file_name().is_none() {
        return Err(AgentError::Io(format!(
            "MCP auth path has no file name: {}",
            path.display()
        )));
    }
    match PinnedDir::open_existing(parent) {
        Ok(Some(_dir)) => Ok(parent),
        Ok(None) => Err(AgentError::Io(format!(
            "MCP auth directory does not exist: {}",
            parent.display()
        ))),
        Err(err) => Err(AgentError::Io(format!(
            "refusing unsafe MCP auth directory {}: {err}",
            parent.display()
        ))),
    }
}

fn verify_target_file_no_symlink(path: &Path) -> Result<bool, AgentError> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(false),
        Err(err) => {
            return Err(AgentError::Io(format!(
                "cannot inspect {}: {err}",
                path.display()
            )));
        }
    };
    if !meta.file_type().is_file() {
        return Err(AgentError::Io(format!(
            "refusing symlink or non-regular file at {}",
            path.display()
        )));
    }
    if meta.len() > MAX_MCP_AUTH_BYTES {
        return Err(AgentError::Io(format!(
            "MCP auth file {} exceeds {MAX_MCP_AUTH_BYTES} bytes",
            path.display()
        )));
    }
    Ok(true)
}

fn read_mcp_auth_text(path: &Path) -> Result<Option<String>, AgentError> {
    verify_parent_dir_no_symlink(path)?;
    if !verify_target_file_no_symlink(path)? {
        return Ok(None);
    }
    let read = hermes_config::read_regular_file_no_follow(path).map_err(config_err_to_io)?;
    Ok(Some(read.content))
}

fn write_mcp_auth_bytes(path: &Path, bytes: &[u8]) -> Result<(), AgentError> {
    verify_parent_dir_no_symlink(path)?;
    verify_target_file_no_symlink(path)?;
    if bytes.len() as u64 > MAX_MCP_AUTH_BYTES {
        return Err(AgentError::Config(format!(
            "MCP auth payload for {} exceeds {MAX_MCP_AUTH_BYTES} bytes",
            path.display()
        )));
    }
    hermes_config::atomic_write_owner_only(path, bytes).map_err(config_err_to_io)
}

fn parse_mcp_auth_object(path: &Path, raw: &str) -> Result<Map<String, Value>, AgentError> {
    let parsed: Value = serde_json::from_str(raw).map_err(|err| {
        let at = hermes_core::secret_values::json_error_at(&err);
        AgentError::Config(format!("invalid {}: {at}", path.display()))
    })?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(AgentError::Config(format!(
            "{} root must be a JSON object",
            path.display()
        ))),
    }
}

fn validate_token_value(raw: &str) -> Result<String, AgentError> {
    let token = raw.trim();
    if token.is_empty() {
        return Err(AgentError::Config("Empty token; aborting mcp login".into()));
    }
    if token.bytes().any(|b| b.is_ascii_control()) {
        return Err(AgentError::Config(
            "MCP auth token must not contain control characters".into(),
        ));
    }
    Ok(token.to_string())
}

/// Stores an MCP auth token for `server_name` in `path`, binding HTTP servers
/// to their canonical `server_url` and `server_origin` using hardened atomic
/// owner-only writes.
pub fn store_mcp_auth_token(
    path: &Path,
    server_name: &str,
    token: &str,
    server_url: Option<&str>,
) -> Result<Option<CanonicalMcpServerUrl>, AgentError> {
    let token = validate_token_value(token)?;
    let bound = server_url.map(canonicalize_mcp_server_url).transpose()?;
    let mut map = match read_mcp_auth_text(path)? {
        Some(raw) => parse_mcp_auth_object(path, &raw)?,
        None => Map::new(),
    };
    let mut entry = Map::new();
    entry.insert("token".into(), Value::String(token));
    if let Some(ref canonical) = bound {
        entry.insert("server_url".into(), Value::String(canonical.url.clone()));
        entry.insert(
            "server_origin".into(),
            Value::String(canonical.origin.clone()),
        );
    }
    entry.insert(
        "updated_at".into(),
        Value::String(hermes_core::time::now_rfc3339()),
    );
    map.insert(server_name.to_string(), Value::Object(entry));
    let payload = serde_json::to_string_pretty(&Value::Object(map))
        .expect("serializing JSON object cannot fail");
    write_mcp_auth_bytes(path, payload.as_bytes())?;
    Ok(bound)
}

/// Removes any saved MCP auth entry for `server_name` from `path` using
/// hardened atomic owner-only writes. Returns `Ok(true)` when an entry was
/// removed, or `Ok(false)` when the file or entry was absent (or non-object).
pub fn remove_mcp_auth_entry(path: &Path, server_name: &str) -> Result<bool, AgentError> {
    let Some(raw) = read_mcp_auth_text(path)? else {
        return Ok(false);
    };
    let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(&raw) else {
        return Ok(false);
    };
    if map.remove(server_name).is_none() {
        return Ok(false);
    }
    let payload = serde_json::to_string_pretty(&Value::Object(map))
        .expect("serializing JSON object cannot fail");
    write_mcp_auth_bytes(path, payload.as_bytes())?;
    Ok(true)
}

/// Resolves a stored MCP auth token for `server_name` against `configured_url`.
///
/// Refuses fail-closed whenever the stored entry lacks a bound `server_url` or
/// its canonical URL/origin differs from `configured_url`.
pub fn resolve_bound_mcp_auth_token(
    path: &Path,
    server_name: &str,
    configured_url: &str,
) -> Result<McpAuthLookup, AgentError> {
    let expected = canonicalize_mcp_server_url(configured_url)?;
    let Some(raw) = read_mcp_auth_text(path)? else {
        return Ok(McpAuthLookup::Missing);
    };
    let map = parse_mcp_auth_object(path, &raw)?;
    let Some(entry_val) = map.get(server_name) else {
        return Ok(McpAuthLookup::Missing);
    };
    evaluate_auth_entry(entry_val, &expected)
}

fn evaluate_auth_entry(
    entry_val: &Value,
    expected: &CanonicalMcpServerUrl,
) -> Result<McpAuthLookup, AgentError> {
    let Some(entry) = entry_val.as_object() else {
        return Err(AgentError::Config(
            "MCP auth entry must be a JSON object".into(),
        ));
    };
    let token = entry
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.bytes().any(|b| b.is_ascii_control()))
        .ok_or_else(|| AgentError::Config("MCP auth entry has invalid token".into()))?;
    match entry.get("server_url") {
        None | Some(Value::Null) => Ok(McpAuthLookup::UnboundLegacy),
        Some(Value::String(stored_raw)) => Ok(check_bound_url(entry, stored_raw, token, expected)),
        Some(_) => Err(AgentError::Config(
            "MCP auth entry field 'server_url' must be a string".into(),
        )),
    }
}

fn check_bound_url(
    entry: &Map<String, Value>,
    stored_raw: &str,
    token: &str,
    expected: &CanonicalMcpServerUrl,
) -> McpAuthLookup {
    let Ok(stored) = canonicalize_mcp_server_url(stored_raw) else {
        return McpAuthLookup::UrlMismatch {
            stored_url: redact_display(stored_raw),
            expected_url: expected.url.clone(),
        };
    };
    let origin_ok = match entry.get("server_origin") {
        None | Some(Value::Null) => true,
        Some(Value::String(origin)) => origin == &expected.origin,
        Some(_) => false,
    };
    if origin_ok && stored.url == expected.url {
        McpAuthLookup::Bound {
            token: token.to_string(),
            server_url: stored.url,
        }
    } else {
        McpAuthLookup::UrlMismatch {
            stored_url: stored.url,
            expected_url: expected.url.clone(),
        }
    }
}

async fn run_blocking<T: Send + 'static>(
    op: impl FnOnce() -> Result<T, AgentError> + Send + 'static,
) -> Result<T, AgentError> {
    tokio::task::spawn_blocking(op)
        .await
        .expect("MCP auth blocking task did not panic")
}

/// Async wrapper around [`store_mcp_auth_token`] running filesystem I/O on the blocking pool.
pub async fn store_mcp_auth_token_async(
    path: PathBuf,
    server_name: String,
    token: String,
    server_url: Option<String>,
) -> Result<Option<CanonicalMcpServerUrl>, AgentError> {
    run_blocking(move || store_mcp_auth_token(&path, &server_name, &token, server_url.as_deref()))
        .await
}

/// Async wrapper around [`remove_mcp_auth_entry`] running filesystem I/O on the blocking pool.
pub async fn remove_mcp_auth_entry_async(
    path: PathBuf,
    server_name: String,
) -> Result<bool, AgentError> {
    run_blocking(move || remove_mcp_auth_entry(&path, &server_name)).await
}

/// Async wrapper around [`resolve_bound_mcp_auth_token`] running filesystem I/O on the blocking pool.
pub async fn resolve_bound_mcp_auth_token_async(
    path: PathBuf,
    server_name: String,
    configured_url: String,
) -> Result<McpAuthLookup, AgentError> {
    run_blocking(move || resolve_bound_mcp_auth_token(&path, &server_name, &configured_url)).await
}

async fn attach_bound_mcp_auth(
    req: reqwest::RequestBuilder,
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
) -> Result<reqwest::RequestBuilder, AgentError> {
    match resolve_bound_mcp_auth_token_async(
        mcp_auth_path.to_path_buf(),
        srv.to_string(),
        url.to_string(),
    )
    .await
    {
        Ok(McpAuthLookup::Bound { token, .. }) => Ok(req.bearer_auth(token)),
        Ok(other) => {
            if let Some(prompt) = other.reauth_prompt(srv) {
                println!("  Auth: refused ({prompt})");
            }
            Ok(req)
        }
        Err(AgentError::Config(reason)) => {
            println!("  Auth: refused ({reason})");
            Ok(req)
        }
        Err(err) => Err(err),
    }
}

pub(crate) async fn probe_mcp_http_server_with_client(
    client: &reqwest::Client,
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
) -> Result<(), AgentError> {
    let target = validate_mcp_probe_url(url)?;
    let mut req = client
        .get(target.request_url)
        .timeout(std::time::Duration::from_secs(5));
    if target.allows_bearer_auth {
        req = attach_bound_mcp_auth(req, mcp_auth_path, srv, url).await?;
    } else {
        println!("  Auth: withheld (bearer tokens require https:// or loopback http://)");
    }
    match req.send().await {
        Ok(resp) => println!("  Status: {} (reachable)", resp.status()),
        // The error would otherwise print the unredacted URL.
        Err(e) => println!("  Status: unreachable ({})", e.without_url()),
    }
    Ok(())
}

pub(crate) async fn probe_mcp_http_server(
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
) -> Result<(), AgentError> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("HTTP client builds as Client::new() does");
    probe_mcp_http_server_with_client(&client, mcp_auth_path, srv, url).await
}

#[cfg(test)]
#[path = "mcp_auth_tests.rs"]
mod tests;
