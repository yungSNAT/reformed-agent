//! Optimistic CAS revision helpers, origin-bound OAuth grant operations, and async offloading.

use std::collections::BTreeMap;

use crate::auth::origin::OriginBoundOAuthGrant;
use crate::auth::origin::ServerOrigin;
use crate::http_security::validate_configured_http_url;
use crate::http_store::validate_server_entry;
use crate::http_store::validate_server_name;
use crate::http_store::HttpMcpServerStore;
use crate::http_store::NamedHttpMcpServer;
use crate::http_store::NamedHttpMcpServerSummary;
use crate::http_store::MAX_SERVERS;
use crate::McpError;

/// Point-in-time snapshot of the persisted HTTP MCP server store and its CAS revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreSnapshot {
    /// Current monotonic store revision (`0` when no mutations have been persisted yet).
    pub revision: u64,
    /// All configured servers in deterministic sorted name order.
    pub servers: Vec<NamedHttpMcpServer>,
    /// Sorted server names that currently have a stored origin-bound OAuth grant.
    pub oauth_grant_servers: Vec<String>,
}

/// Outcome of a committed compare-and-swap store mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CasWriteResult<T> {
    /// Store revision after this mutation committed (or unchanged revision on no-op).
    pub revision: u64,
    /// Mutation-specific result payload.
    pub value: T,
}

/// Outcome of updating a stored server's URL with origin-change credential hygiene.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrlUpdateResult {
    /// New monotonic store revision after the update.
    pub revision: u64,
    /// Secret-free summary of the updated server entry.
    pub summary: NamedHttpMcpServerSummary,
    /// `true` when the normalized `(scheme, host, effective_port)` origin changed.
    pub origin_changed: bool,
    /// `true` when a stored OAuth grant was cleared due to an origin change.
    pub cleared_oauth_grant: bool,
    /// `true` when a stored bearer token was cleared due to an origin change.
    pub cleared_bearer_token: bool,
}

/// In-memory representation of the parsed `mcp-servers.json` file.
#[derive(Clone, Default)]
pub(crate) struct StoreState {
    pub(crate) revision: u64,
    pub(crate) servers: BTreeMap<String, NamedHttpMcpServer>,
    pub(crate) oauth_grants: BTreeMap<String, OriginBoundOAuthGrant>,
}

impl StoreState {
    pub(crate) fn into_snapshot(self) -> StoreSnapshot {
        let oauth_grant_servers = self.oauth_grants.into_keys().collect();
        let servers = self.servers.into_values().collect();
        StoreSnapshot {
            revision: self.revision,
            servers,
            oauth_grant_servers,
        }
    }
}

/// Verifies optimistic CAS revision equality inside the exclusive store lock.
pub(crate) fn check_expected_revision(actual: u64, expected: Option<u64>) -> Result<(), McpError> {
    if let Some(expected) = expected.filter(|&exp| actual != exp) {
        return Err(McpError::Config(format!(
            "MCP HTTP server store revision conflict: expected {expected}, found {actual}"
        )));
    }
    Ok(())
}

/// Computes the next monotonic CAS revision, refusing `u64` overflow.
pub(crate) fn next_revision(current: u64) -> Result<u64, McpError> {
    current.checked_add(1).ok_or_else(|| {
        McpError::Config("MCP HTTP server store revision counter overflowed".to_string())
    })
}

/// Clears any stored OAuth grant for `server_name` whose bound origin differs from `new_url`.
pub(crate) fn clear_grant_if_origin_changed(
    oauth_grants: &mut BTreeMap<String, OriginBoundOAuthGrant>,
    server_name: &str,
    new_url: &str,
) -> Result<bool, McpError> {
    let new_origin = ServerOrigin::from_url(new_url)?;
    let mismatch = oauth_grants
        .get(server_name)
        .is_some_and(|grant| grant.server_origin != new_origin);
    if mismatch {
        oauth_grants.remove(server_name);
        return Ok(true);
    }
    Ok(false)
}

/// Validates that every stored OAuth grant references an existing server and matches its origin.
pub(crate) fn validate_stored_oauth_grants(
    servers: &BTreeMap<String, NamedHttpMcpServer>,
    oauth_grants: &BTreeMap<String, OriginBoundOAuthGrant>,
) -> Result<(), McpError> {
    for (name, grant) in oauth_grants {
        let Some(server) = servers.get(name) else {
            return Err(McpError::Config(format!(
                "MCP HTTP server store contains an OAuth grant for unknown server '{name}'"
            )));
        };
        grant.validate_for_server_url(&server.url)?;
    }
    Ok(())
}

pub(crate) fn apply_upsert(
    state: &mut StoreState,
    server: NamedHttpMcpServer,
) -> Result<NamedHttpMcpServerSummary, McpError> {
    if !state.servers.contains_key(&server.name) && state.servers.len() >= MAX_SERVERS {
        return Err(McpError::Config(format!(
            "MCP HTTP server store limit ({MAX_SERVERS}) reached"
        )));
    }
    clear_grant_if_origin_changed(&mut state.oauth_grants, &server.name, &server.url)?;
    let summary = server.summary();
    state.servers.insert(server.name.clone(), server);
    state.revision = next_revision(state.revision)?;
    Ok(summary)
}

pub(crate) fn apply_remove(state: &mut StoreState, name: &str) -> Result<bool, McpError> {
    if state.servers.remove(name).is_none() {
        return Ok(false);
    }
    state.oauth_grants.remove(name);
    state.revision = next_revision(state.revision)?;
    Ok(true)
}

pub(crate) fn apply_url_update(
    state: &mut StoreState,
    name: &str,
    new_url: &str,
) -> Result<UrlUpdateResult, McpError> {
    let Some(server) = state.servers.get_mut(name) else {
        return Err(McpError::ServerNotFound(name.to_string()));
    };
    let origin_changed = ServerOrigin::from_url(&server.url)? != ServerOrigin::from_url(new_url)?;
    server.url = new_url.to_string();
    let cleared_bearer_token = origin_changed && server.bearer_token.take().is_some();
    if origin_changed {
        // Custom headers can carry credentials under arbitrary names.
        server.headers.clear();
    }
    let summary = server.summary();
    let cleared_oauth_grant =
        clear_grant_if_origin_changed(&mut state.oauth_grants, name, new_url)?;
    state.revision = next_revision(state.revision)?;
    Ok(UrlUpdateResult {
        revision: state.revision,
        summary,
        origin_changed,
        cleared_oauth_grant,
        cleared_bearer_token,
    })
}

pub(crate) fn apply_set_oauth_grant(
    state: &mut StoreState,
    name: &str,
    grant: OriginBoundOAuthGrant,
) -> Result<u64, McpError> {
    let Some(server) = state.servers.get(name) else {
        return Err(McpError::ServerNotFound(name.to_string()));
    };
    grant.validate_for_server_url(&server.url)?;
    state.oauth_grants.insert(name.to_string(), grant);
    state.revision = next_revision(state.revision)?;
    Ok(state.revision)
}

impl HttpMcpServerStore {
    /// Validates and atomically inserts or replaces a named server entry if the store is at `expected_revision`.
    pub fn upsert_cas(
        &self,
        server: NamedHttpMcpServer,
        expected_revision: u64,
    ) -> Result<CasWriteResult<NamedHttpMcpServerSummary>, McpError> {
        validate_server_entry(&server)?;
        self.mutate_locked(Some(expected_revision), |state| {
            let summary = apply_upsert(state, server)?;
            Ok((true, summary))
        })
    }

    /// Atomically removes `name` (and any stored OAuth grant) if the store is at `expected_revision`.
    pub fn remove_cas(
        &self,
        name: &str,
        expected_revision: u64,
    ) -> Result<CasWriteResult<bool>, McpError> {
        validate_server_name(name)?;
        self.mutate_locked(Some(expected_revision), |state| {
            let removed = apply_remove(state, name)?;
            Ok((removed, removed))
        })
    }

    /// Updates a URL with CAS protection, clearing headers and credentials on origin change.
    pub fn update_server_url_cas(
        &self,
        name: &str,
        new_url: &str,
        expected_revision: u64,
    ) -> Result<UrlUpdateResult, McpError> {
        validate_server_name(name)?;
        validate_configured_http_url(new_url, "MCP HTTP server")?;
        let written = self.mutate_locked(Some(expected_revision), |state| {
            let result = apply_url_update(state, name, new_url)?;
            Ok((true, result))
        })?;
        Ok(written.value)
    }

    /// Validates and persists an origin-bound OAuth grant for an existing server under the store lock.
    pub fn set_oauth_grant(
        &self,
        name: &str,
        grant: OriginBoundOAuthGrant,
    ) -> Result<u64, McpError> {
        validate_server_name(name)?;
        let written = self.mutate_locked(None, |state| {
            let rev = apply_set_oauth_grant(state, name, grant)?;
            Ok((true, rev))
        })?;
        Ok(written.value)
    }

    /// Validates and persists an origin-bound OAuth grant if the store is at `expected_revision`.
    pub fn set_oauth_grant_cas(
        &self,
        name: &str,
        grant: OriginBoundOAuthGrant,
        expected_revision: u64,
    ) -> Result<u64, McpError> {
        validate_server_name(name)?;
        let written = self.mutate_locked(Some(expected_revision), |state| {
            let rev = apply_set_oauth_grant(state, name, grant)?;
            Ok((true, rev))
        })?;
        Ok(written.value)
    }

    /// Reads and origin-verifies the stored OAuth grant for `name`, if present.
    pub fn get_oauth_grant(&self, name: &str) -> Result<Option<OriginBoundOAuthGrant>, McpError> {
        validate_server_name(name)?;
        let mut state = self.load_state()?;
        Ok(state.oauth_grants.remove(name))
    }

    /// Clears the stored OAuth grant for `name` if the store is at `expected_revision`.
    pub fn clear_oauth_grant_cas(
        &self,
        name: &str,
        expected_revision: u64,
    ) -> Result<CasWriteResult<bool>, McpError> {
        validate_server_name(name)?;
        self.mutate_locked(Some(expected_revision), |state| {
            if state.oauth_grants.remove(name).is_none() {
                return Ok((false, false));
            }
            state.revision = next_revision(state.revision)?;
            Ok((true, true))
        })
    }

    /// Async wrapper for [`Self::snapshot`] executed on Tokio's blocking pool.
    pub async fn snapshot_async(&self) -> Result<StoreSnapshot, McpError> {
        let store = self.clone();
        run_store_blocking(move || store.snapshot()).await
    }

    /// Async wrapper for [`Self::upsert_cas`] executed on Tokio's blocking pool.
    pub async fn upsert_cas_async(
        &self,
        server: NamedHttpMcpServer,
        expected_revision: u64,
    ) -> Result<CasWriteResult<NamedHttpMcpServerSummary>, McpError> {
        let store = self.clone();
        run_store_blocking(move || store.upsert_cas(server, expected_revision)).await
    }

    /// Async wrapper for [`Self::remove_cas`] executed on Tokio's blocking pool.
    pub async fn remove_cas_async(
        &self,
        name: String,
        expected_revision: u64,
    ) -> Result<CasWriteResult<bool>, McpError> {
        let store = self.clone();
        run_store_blocking(move || store.remove_cas(&name, expected_revision)).await
    }

    /// Async wrapper for [`Self::update_server_url_cas`] executed on Tokio's blocking pool.
    pub async fn update_server_url_cas_async(
        &self,
        name: String,
        new_url: String,
        expected_revision: u64,
    ) -> Result<UrlUpdateResult, McpError> {
        let store = self.clone();
        run_store_blocking(move || store.update_server_url_cas(&name, &new_url, expected_revision))
            .await
    }

    /// Async wrapper for [`Self::set_oauth_grant_cas`] executed on Tokio's blocking pool.
    pub async fn set_oauth_grant_cas_async(
        &self,
        name: String,
        grant: OriginBoundOAuthGrant,
        expected_revision: u64,
    ) -> Result<u64, McpError> {
        let store = self.clone();
        run_store_blocking(move || store.set_oauth_grant_cas(&name, grant, expected_revision)).await
    }

    /// Async wrapper for [`Self::get_oauth_grant`] executed on Tokio's blocking pool.
    pub async fn get_oauth_grant_async(
        &self,
        name: String,
    ) -> Result<Option<OriginBoundOAuthGrant>, McpError> {
        let store = self.clone();
        run_store_blocking(move || store.get_oauth_grant(&name)).await
    }
}

/// Offloads blocking filesystem and advisory-lock store work onto Tokio's blocking pool.
pub(crate) async fn run_store_blocking<T, F>(task: F) -> Result<T, McpError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, McpError> + Send + 'static,
{
    map_blocking_result(tokio::task::spawn_blocking(task).await)
}

pub(crate) fn map_blocking_result<T>(
    result: Result<Result<T, McpError>, tokio::task::JoinError>,
) -> Result<T, McpError> {
    match result {
        Ok(inner) => inner,
        Err(err) => Err(McpError::Io(format!(
            "MCP HTTP server store task failed: {err}"
        ))),
    }
}
