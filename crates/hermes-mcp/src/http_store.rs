//! Sealed, atomic, lock-coordinated CAS persistence for named HTTP MCP server configurations.
//!
//! Stores server definitions and origin-bound OAuth grants in `mcp-servers.json`
//! with exclusive advisory locking (`mcp-servers.json.lock`), optimistic CAS revision
//! checks, owner-only file permissions (`0o600` on Unix, owner-only DACL on
//! Windows), symlink refusal, bounded reads, strict server-name and
//! HTTPS/loopback URL validation, and secret redaction on display/debug/summary
//! surfaces.

mod cas_ops;
mod lock;

use std::collections::BTreeMap;
use std::fmt;
use std::io::ErrorKind;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use hermes_config::atomic_write_owner_only;
use hermes_config::read_regular_file_no_follow;
use hermes_config::ConfigError;
use reqwest::header::HeaderName;
use reqwest::header::HeaderValue;
use serde::Deserialize;
use serde::Serialize;

use crate::auth::origin::OriginBoundOAuthGrant;
use crate::http_security::validate_configured_http_url;
use crate::http_store::cas_ops::apply_remove;
use crate::http_store::cas_ops::apply_upsert;
use crate::http_store::cas_ops::check_expected_revision;
use crate::http_store::cas_ops::validate_stored_oauth_grants;
use crate::http_store::cas_ops::StoreState;
use crate::http_store::lock::acquire_store_lock;
use crate::http_store::lock::lock_path_for;
use crate::McpError;

pub use cas_ops::CasWriteResult;
pub use cas_ops::StoreSnapshot;
pub use cas_ops::UrlUpdateResult;
pub use lock::DEFAULT_LOCK_FILENAME;
pub use lock::DEFAULT_LOCK_TIMEOUT;

/// Default filename used by [`HttpMcpServerStore::in_dir`].
pub const DEFAULT_STORE_FILENAME: &str = "mcp-servers.json";
/// Current schema version written to disk.
pub const STORE_SCHEMA_VERSION: u32 = 1;
/// Maximum accepted store file size in bytes (1 MiB).
pub const MAX_STORE_BYTES: u64 = 1_048_576;
/// Maximum length of a server slug name in ASCII bytes.
pub const MAX_SERVER_NAME_LEN: usize = 64;
/// Maximum number of custom headers allowed per server entry.
pub const MAX_HEADERS_PER_SERVER: usize = 32;
/// Maximum length of a custom header name in bytes.
pub const MAX_HEADER_NAME_LEN: usize = 128;
/// Maximum length of a custom header value or bearer token in bytes.
pub const MAX_HEADER_VALUE_LEN: usize = 4_096;
/// Maximum number of named HTTP MCP servers stored in one file.
pub const MAX_SERVERS: usize = 256;
/// Placeholder shown in redacted debug and display output.
pub const REDACTED_VALUE: &str = "[REDACTED]";

fn default_enabled() -> bool {
    true
}

/// Persisted configuration for one named HTTP MCP server.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedHttpMcpServer {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl NamedHttpMcpServer {
    /// Returns a secret-free summary suitable for listings and logs.
    #[must_use]
    pub fn summary(&self) -> NamedHttpMcpServerSummary {
        NamedHttpMcpServerSummary {
            name: self.name.clone(),
            url: self.url.clone(),
            enabled: self.enabled,
            header_names: self.headers.keys().cloned().collect(),
            has_bearer_token: self.bearer_token.is_some(),
        }
    }
}

impl fmt::Debug for NamedHttpMcpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: BTreeMap<&str, &str> = self
            .headers
            .keys()
            .map(|k| (k.as_str(), REDACTED_VALUE))
            .collect();
        let redacted_token = self.bearer_token.as_ref().map(|_| REDACTED_VALUE);
        f.debug_struct("NamedHttpMcpServer")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("headers", &redacted_headers)
            .field("bearer_token", &redacted_token)
            .field("enabled", &self.enabled)
            .finish()
    }
}

impl fmt::Display for NamedHttpMcpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.summary())
    }
}

/// Secret-free view of a [`NamedHttpMcpServer`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedHttpMcpServerSummary {
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub header_names: Vec<String>,
    pub has_bearer_token: bool,
}

impl fmt::Display for NamedHttpMcpServerSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let token_state = if self.has_bearer_token {
            REDACTED_VALUE
        } else {
            "none"
        };
        write!(
            f,
            "{} ({}, enabled={}, headers={}, bearer={})",
            self.name,
            self.url,
            self.enabled,
            self.header_names.len(),
            token_state
        )
    }
}

#[cfg(test)]
#[derive(Serialize, Deserialize)]
struct StoredServersFile {
    version: u32,
    servers: BTreeMap<String, NamedHttpMcpServer>,
}

#[derive(Serialize, Deserialize)]
struct StoreFilePayload {
    version: u32,
    #[serde(default)]
    revision: u64,
    servers: BTreeMap<String, NamedHttpMcpServer>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    oauth_grants: BTreeMap<String, OriginBoundOAuthGrant>,
}

/// File-backed CRUD store for named HTTP MCP servers with exclusive advisory locking and CAS.
#[derive(Debug, Clone)]
pub struct HttpMcpServerStore {
    path: PathBuf,
    lock_timeout: Duration,
}

impl HttpMcpServerStore {
    /// Opens a store backed by an explicit file path.
    #[must_use]
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock_timeout: DEFAULT_LOCK_TIMEOUT,
        }
    }

    /// Opens a store backed by `dir/mcp-servers.json`.
    #[must_use]
    pub fn in_dir(dir: impl AsRef<Path>) -> Self {
        Self::new(dir.as_ref().join(DEFAULT_STORE_FILENAME))
    }

    /// Overrides the maximum duration spent waiting for the exclusive advisory lock.
    #[must_use]
    pub fn with_lock_timeout(mut self, timeout: Duration) -> Self {
        self.lock_timeout = timeout;
        self
    }

    /// Returns the backing file path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the sibling advisory lockfile path (`mcp-servers.json.lock`).
    #[must_use]
    pub fn lock_path(&self) -> PathBuf {
        lock_path_for(&self.path)
    }

    /// Returns a point-in-time snapshot including the current monotonic CAS revision.
    pub fn snapshot(&self) -> Result<StoreSnapshot, McpError> {
        Ok(self.load_state()?.into_snapshot())
    }

    /// Lists all configured servers in deterministic sorted name order.
    pub fn list(&self) -> Result<Vec<NamedHttpMcpServer>, McpError> {
        Ok(self.load_state()?.servers.into_values().collect())
    }

    /// Lists secret-free summaries in deterministic sorted name order.
    pub fn list_summaries(&self) -> Result<Vec<NamedHttpMcpServerSummary>, McpError> {
        Ok(self
            .load_state()?
            .servers
            .into_values()
            .map(|entry| entry.summary())
            .collect())
    }

    /// Returns the server with the given validated name, if present.
    pub fn get(&self, name: &str) -> Result<Option<NamedHttpMcpServer>, McpError> {
        validate_server_name(name)?;
        Ok(self.load_state()?.servers.remove(name))
    }

    /// Validates and atomically inserts or replaces a named server entry under the store lock.
    ///
    /// Automatically clears any stored OAuth grant for this server if its normalized origin changed.
    pub fn upsert(
        &self,
        server: NamedHttpMcpServer,
    ) -> Result<NamedHttpMcpServerSummary, McpError> {
        validate_server_entry(&server)?;
        let written = self.mutate_locked(None, |state| {
            let summary = apply_upsert(state, server)?;
            Ok((true, summary))
        })?;
        Ok(written.value)
    }

    /// Validates `name` and atomically removes it (and any stored OAuth grant) under the store lock.
    pub fn remove(&self, name: &str) -> Result<bool, McpError> {
        validate_server_name(name)?;
        let written = self.mutate_locked(None, |state| {
            let removed = apply_remove(state, name)?;
            Ok((removed, removed))
        })?;
        Ok(written.value)
    }

    pub(crate) fn mutate_locked<T, F>(
        &self,
        expected_revision: Option<u64>,
        change: F,
    ) -> Result<CasWriteResult<T>, McpError>
    where
        F: FnOnce(&mut StoreState) -> Result<(bool, T), McpError>,
    {
        let _guard = acquire_store_lock(&self.path, self.lock_timeout)?;
        let mut state = self.load_state()?;
        check_expected_revision(state.revision, expected_revision)?;
        let (should_persist, value) = change(&mut state)?;
        if should_persist {
            self.save_state(&state)?;
        }
        Ok(CasWriteResult {
            revision: state.revision,
            value,
        })
    }

    pub(crate) fn load_state(&self) -> Result<StoreState, McpError> {
        let Some(content) = read_store_file_content(&self.path)? else {
            return Ok(StoreState::default());
        };
        parse_and_validate_store_payload(&content)
    }

    #[cfg(test)]
    fn save_map(&self, servers: &BTreeMap<String, NamedHttpMcpServer>) -> Result<(), McpError> {
        self.save_state(&StoreState {
            revision: 0,
            servers: servers.clone(),
            oauth_grants: BTreeMap::new(),
        })
    }

    fn save_state(&self, state: &StoreState) -> Result<(), McpError> {
        let payload = StoreFilePayload {
            version: STORE_SCHEMA_VERSION,
            revision: state.revision,
            servers: state.servers.clone(),
            oauth_grants: state.oauth_grants.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&payload)?;
        check_store_size(bytes.len() as u64)?;
        atomic_write_owner_only(&self.path, &bytes).map_err(map_config_err)
    }
}

fn read_store_file_content(path: &Path) -> Result<Option<String>, McpError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(McpError::Io(err.to_string())),
    };
    if !meta.is_file() {
        return Err(McpError::Config(
            "MCP HTTP server store path must be a regular file".into(),
        ));
    }
    check_store_size(meta.len())?;
    let read = read_regular_file_no_follow(path).map_err(map_config_err)?;
    Ok(Some(read.content))
}

fn check_store_size(bytes: u64) -> Result<(), McpError> {
    if bytes > MAX_STORE_BYTES {
        return Err(McpError::Config(format!(
            "MCP HTTP server store exceeds {MAX_STORE_BYTES} bytes"
        )));
    }
    Ok(())
}

fn parse_and_validate_store_payload(content: &str) -> Result<StoreState, McpError> {
    let parsed: StoreFilePayload = serde_json::from_str(content)?;
    if parsed.version != STORE_SCHEMA_VERSION {
        return Err(McpError::Config(format!(
            "Unsupported MCP HTTP server store version: {}",
            parsed.version
        )));
    }
    if parsed.servers.len() > MAX_SERVERS {
        return Err(McpError::Config(format!(
            "MCP HTTP server store exceeds {MAX_SERVERS} entries"
        )));
    }
    validate_store_server_entries(&parsed.servers)?;
    validate_stored_oauth_grants(&parsed.servers, &parsed.oauth_grants)?;
    Ok(StoreState {
        revision: parsed.revision,
        servers: parsed.servers,
        oauth_grants: parsed.oauth_grants,
    })
}

fn validate_store_server_entries(
    servers: &BTreeMap<String, NamedHttpMcpServer>,
) -> Result<(), McpError> {
    for (key, entry) in servers {
        if key != &entry.name {
            return Err(McpError::Config(
                "MCP HTTP server store key does not match entry name".into(),
            ));
        }
        validate_server_entry(entry)?;
    }
    Ok(())
}

fn map_config_err(err: ConfigError) -> McpError {
    McpError::Config(err.to_string())
}

/// Validates a server slug name: 1..=64 ASCII bytes, starting with an
/// alphanumeric byte, containing only ASCII alphanumerics, `-`, and `_`.
pub fn validate_server_name(name: &str) -> Result<(), McpError> {
    if name.is_empty() || name.len() > MAX_SERVER_NAME_LEN {
        return Err(McpError::Config(format!(
            "MCP server name must be 1..={MAX_SERVER_NAME_LEN} bytes"
        )));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_alphanumeric()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(McpError::Config(
            "MCP server name must start with an ASCII alphanumeric and contain only ASCII letters, digits, '-' or '_'".into(),
        ));
    }
    Ok(())
}

/// Validates all fields of a [`NamedHttpMcpServer`].
pub fn validate_server_entry(server: &NamedHttpMcpServer) -> Result<(), McpError> {
    validate_server_name(&server.name)?;
    validate_configured_http_url(&server.url, "MCP HTTP server")?;
    validate_headers(&server.headers)?;
    if let Some(token) = &server.bearer_token {
        validate_bearer_token(token)?;
    }
    Ok(())
}

fn validate_headers(headers: &BTreeMap<String, String>) -> Result<(), McpError> {
    if headers.len() > MAX_HEADERS_PER_SERVER {
        return Err(McpError::Config(format!(
            "MCP server exceeds {MAX_HEADERS_PER_SERVER} headers"
        )));
    }
    for (name, value) in headers {
        if name.len() > MAX_HEADER_NAME_LEN || HeaderName::from_bytes(name.as_bytes()).is_err() {
            return Err(McpError::Config("Invalid MCP server header name".into()));
        }
        if value.len() > MAX_HEADER_VALUE_LEN || HeaderValue::from_str(value).is_err() {
            return Err(McpError::Config("Invalid MCP server header value".into()));
        }
    }
    Ok(())
}

fn validate_bearer_token(token: &str) -> Result<(), McpError> {
    if token.is_empty()
        || token.len() > MAX_HEADER_VALUE_LEN
        || token
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(McpError::Config(
            "MCP server bearer token must be non-empty without control characters or whitespace"
                .into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "http_store_tests.rs"]
mod tests;

#[cfg(test)]
mod cas_tests;
