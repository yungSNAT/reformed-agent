// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! HTTP reachability probe client builder and bound-auth attachment for `hermes mcp test`.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

use hermes_config::McpServerEntry;
use hermes_core::AgentError;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION};

use super::{
    canonicalize_mcp_server_url, resolve_bound_mcp_auth_token_in, run_blocking,
    validate_mcp_probe_url, McpAuthLookup, ValidatedMcpProbeUrl,
};

/// Returns true when a validated probe target is an eligible loopback `http://`
/// bearer target that must bypass HTTP proxies and pin `localhost` to loopback.
pub(crate) fn is_loopback_http_bearer_target(target: &ValidatedMcpProbeUrl) -> bool {
    target.allows_bearer_auth && target.request_url.scheme() == "http"
}

/// Builds a `reqwest::ClientBuilder` configured for MCP HTTP reachability probes:
/// automatic redirects are always disabled, and loopback `http://` bearer
/// targets disable environment proxies and pin `localhost` to loopback.
pub(crate) fn build_probe_client_builder(target: &ValidatedMcpProbeUrl) -> reqwest::ClientBuilder {
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none());
    if is_loopback_http_bearer_target(target) {
        let loopback_addrs = [
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
        ];
        builder = builder
            .no_proxy()
            .resolve_to_addrs("localhost", &loopback_addrs);
    }
    builder
}

fn is_reserved_probe_header(name: &HeaderName) -> bool {
    name.as_str().starts_with("mcp-")
        || matches!(
            name.as_str(),
            "accept"
                | "connection"
                | "content-length"
                | "content-type"
                | "expect"
                | "host"
                | "keep-alive"
                | "last-event-id"
                | "proxy-authorization"
                | "te"
                | "trailer"
                | "transfer-encoding"
                | "upgrade"
        )
}

fn build_probe_header_map(
    configured: &BTreeMap<String, String>,
    bound_token: Option<&str>,
) -> Result<HeaderMap, AgentError> {
    const PROTOCOL_VERSION: &str = "mcp-protocol-version";
    let invalid = || AgentError::Config("Invalid configured MCP HTTP header".into());
    let mut headers = HeaderMap::new();
    for (raw_name, raw_value) in configured {
        let name = HeaderName::from_bytes(raw_name.as_bytes()).map_err(|_| invalid())?;
        if name != PROTOCOL_VERSION && is_reserved_probe_header(&name) {
            return Err(AgentError::Config(
                "Configured header is reserved by MCP HTTP".into(),
            ));
        }
        let mut value = HeaderValue::from_str(raw_value).map_err(|_| invalid())?;
        value.set_sensitive(true);
        if headers.insert(name, value).is_some() {
            return Err(AgentError::Config(
                "Duplicate configured MCP HTTP header".into(),
            ));
        }
    }
    // Check values and duplicates first. Only the transport negotiates the protocol version.
    headers.remove(PROTOCOL_VERSION);
    if let Some(token) = bound_token {
        let mut value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| invalid())?;
        value.set_sensitive(true);
        headers.insert(AUTHORIZATION, value);
    }
    Ok(headers)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EnvExpansion {
    Expand,
    PreExpanded,
}

struct ProbeConfigScope {
    ignore_user_config: bool,
    managed_dir_env: Option<OsString>,
    managed_scope_dir: Option<PathBuf>,
}

impl ProbeConfigScope {
    fn from_env() -> Self {
        Self {
            ignore_user_config: hermes_config::user_config_ignored(),
            managed_dir_env: std::env::var_os("HERMES_MANAGED_DIR"),
            managed_scope_dir: hermes_config::managed_scope_dir(),
        }
    }
}

struct ProbePaths<'a> {
    config_dir: &'a Path,
    mcp_auth_path: &'a Path,
}

fn parse_mcp_servers_yaml(
    root: serde_yaml::Value,
    expansion: EnvExpansion,
) -> Result<Option<Vec<McpServerEntry>>, AgentError> {
    let invalid = || AgentError::Config("Invalid MCP header configuration".into());
    match root {
        serde_yaml::Value::Null => Ok(None),
        serde_yaml::Value::Mapping(mut map) => {
            let Some(mut servers) = map.remove("mcp_servers") else {
                return Ok(None);
            };
            if servers.is_null() {
                return Ok(None);
            }
            if expansion == EnvExpansion::Expand {
                hermes_config::loader::expand_env_vars_in_yaml(&mut servers);
            }
            serde_yaml::from_value(servers)
                .map(Some)
                .map_err(|_| invalid())
        }
        _ => Err(invalid()),
    }
}

fn load_user_mcp_servers(path: &Path) -> Result<Option<Vec<McpServerEntry>>, AgentError> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(AgentError::Config(
                "Failed to read MCP header configuration".into(),
            ))
        }
    };
    let invalid = || AgentError::Config("Invalid MCP header configuration".into());
    if path.extension().is_some_and(|ext| ext == "json") {
        let mut root: serde_json::Value = serde_json::from_str(&raw).map_err(|_| invalid())?;
        let map = root.as_object_mut().ok_or_else(invalid)?;
        let Some(servers) = map.remove("mcp_servers").filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        return serde_json::from_value(servers)
            .map(Some)
            .map_err(|_| invalid());
    }
    let root: serde_yaml::Value = serde_yaml::from_str(&raw).map_err(|_| invalid())?;
    parse_mcp_servers_yaml(root, EnvExpansion::Expand)
}

fn check_managed_dir_path(path: &Path) -> Result<(), AgentError> {
    for ancestor in path.ancestors() {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match std::fs::metadata(ancestor) {
            Ok(meta) if meta.is_dir() => return Ok(()),
            Ok(_) => {
                return Err(AgentError::Config(
                    "Managed MCP header configuration path is not a directory".into(),
                ));
            }
            Err(err) if matches!(err.raw_os_error(), Some(2 | 3)) => continue,
            Err(_) => {
                return Err(AgentError::Config(
                    "Failed to read managed MCP header configuration".into(),
                ));
            }
        }
    }
    Ok(())
}

fn check_managed_dir(managed_dir_env: Option<&OsStr>) -> Result<(), AgentError> {
    match managed_dir_env.filter(|v| !v.is_empty()) {
        Some(dir) => check_managed_dir_path(Path::new(dir)),
        None => Ok(()),
    }
}

fn matching_server_headers(
    servers: Vec<McpServerEntry>,
    srv: &str,
    expected_canonical_url: &str,
) -> BTreeMap<String, String> {
    servers
        .into_iter()
        .rev()
        .find(|entry| {
            entry.name.trim() == srv
                && entry
                    .url
                    .as_deref()
                    .and_then(|raw| canonicalize_mcp_server_url(raw).ok())
                    .is_some_and(|canon| canon.url == expected_canonical_url)
        })
        .map(|entry| entry.headers)
        .unwrap_or_default()
}

fn load_configured_mcp_headers_with_scope(
    config_dir: &Path,
    srv: &str,
    expected_canonical_url: &str,
    scope: &ProbeConfigScope,
) -> Result<BTreeMap<String, String>, AgentError> {
    check_managed_dir(scope.managed_dir_env.as_deref())?;
    let mut servers = Vec::new();
    if !scope.ignore_user_config {
        for file in ["gateway.json", "config.yaml", "cli-config.yaml"] {
            if let Some(layer) = load_user_mcp_servers(&config_dir.join(file))? {
                servers = layer;
            }
        }
    }
    if let Some(managed_dir) = scope.managed_scope_dir.as_deref() {
        let root = hermes_config::managed_config::managed_config_yaml(managed_dir)
            .map_err(|_| AgentError::Config("Invalid MCP header configuration".into()))?;
        if let Some(layer) = root
            .map(|doc| parse_mcp_servers_yaml(doc, EnvExpansion::PreExpanded))
            .transpose()?
            .flatten()
        {
            servers = layer;
        }
    }
    Ok(matching_server_headers(
        servers,
        srv,
        expected_canonical_url,
    ))
}

fn extract_probe_bound_token(
    srv: &str,
    lookup: Result<McpAuthLookup, AgentError>,
) -> Option<String> {
    match lookup {
        Ok(McpAuthLookup::Bound { token, .. }) => Some(token),
        Ok(other) => {
            if let Some(prompt) = other.reauth_prompt(srv) {
                println!("  Auth: refused ({prompt})");
            }
            None
        }
        Err(err) => {
            println!("  Auth: refused ({err})");
            None
        }
    }
}

async fn attach_probe_headers_and_auth(
    req: reqwest::RequestBuilder,
    paths: ProbePaths<'_>,
    srv: &str,
    url: &str,
    expected_canonical_url: &str,
    scope: Option<ProbeConfigScope>,
) -> Result<reqwest::RequestBuilder, AgentError> {
    let (dir, auth_path, name, raw_url, expected) = (
        paths.config_dir.to_path_buf(),
        paths.mcp_auth_path.to_path_buf(),
        srv.to_string(),
        url.to_string(),
        expected_canonical_url.to_string(),
    );
    let (configured, auth_lookup) = run_blocking(move || {
        let scope = scope.unwrap_or_else(ProbeConfigScope::from_env);
        let configured = load_configured_mcp_headers_with_scope(&dir, &name, &expected, &scope)?;
        let auth_lookup = resolve_bound_mcp_auth_token_in(&dir, &auth_path, &name, &raw_url);
        Ok((configured, auth_lookup))
    })
    .await?;
    let bound_token = extract_probe_bound_token(srv, auth_lookup);
    let headers = build_probe_header_map(&configured, bound_token.as_deref())?;
    Ok(req.headers(headers))
}

async fn probe_validated_mcp_http_server(
    client: &reqwest::Client,
    paths: ProbePaths<'_>,
    srv: &str,
    url: &str,
    target: ValidatedMcpProbeUrl,
    allow_auth: bool,
    scope: Option<ProbeConfigScope>,
) -> Result<(), AgentError> {
    let mut req = client
        .get(target.request_url)
        .timeout(std::time::Duration::from_secs(5));
    if !allow_auth {
        println!("  Auth: withheld (server is disabled)");
    } else if target.allows_bearer_auth {
        req = attach_probe_headers_and_auth(req, paths, srv, url, &target.canonical.url, scope)
            .await?;
    } else {
        println!(
            "  Auth: withheld (bearer tokens and configured headers require https:// or loopback http://)"
        );
    }
    match req.send().await {
        Ok(resp) => println!("  Status: {} (reachable)", resp.status()),
        // The error would otherwise print the unredacted URL.
        Err(e) => println!("  Status: unreachable ({})", e.without_url()),
    }
    Ok(())
}

pub(crate) async fn probe_mcp_http_server_in(
    config_dir: &Path,
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
    allow_auth: bool,
) -> Result<(), AgentError> {
    let target = validate_mcp_probe_url(url)?;
    let client = build_probe_client_builder(&target)
        .build()
        .expect("HTTP client builds as Client::new() does");
    let paths = ProbePaths {
        config_dir,
        mcp_auth_path,
    };
    probe_validated_mcp_http_server(&client, paths, srv, url, target, allow_auth, None).await
}

#[cfg(test)]
impl ProbeConfigScope {
    fn isolated() -> Self {
        Self {
            ignore_user_config: false,
            managed_dir_env: None,
            managed_scope_dir: None,
        }
    }
}

#[cfg(test)]
pub(crate) async fn probe_mcp_http_server_with_client(
    client: &reqwest::Client,
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
) -> Result<(), AgentError> {
    let target = validate_mcp_probe_url(url)?;
    let config_dir = mcp_auth_path.parent().unwrap_or(Path::new(""));
    let paths = ProbePaths {
        config_dir,
        mcp_auth_path,
    };
    let scope = Some(ProbeConfigScope::isolated());
    probe_validated_mcp_http_server(client, paths, srv, url, target, true, scope).await
}

#[cfg(test)]
async fn probe_mcp_http_server_with_scope(
    config_dir: &Path,
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
    allow_auth: bool,
    scope: ProbeConfigScope,
) -> Result<(), AgentError> {
    let target = validate_mcp_probe_url(url)?;
    let client = build_probe_client_builder(&target)
        .build()
        .expect("HTTP client builds as Client::new() does");
    let paths = ProbePaths {
        config_dir,
        mcp_auth_path,
    };
    probe_validated_mcp_http_server(&client, paths, srv, url, target, allow_auth, Some(scope)).await
}

#[cfg(test)]
pub(crate) async fn probe_mcp_http_server(
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
) -> Result<(), AgentError> {
    let config_dir = mcp_auth_path.parent().unwrap_or(Path::new(""));
    probe_mcp_http_server_with_scope(
        config_dir,
        mcp_auth_path,
        srv,
        url,
        true,
        ProbeConfigScope::isolated(),
    )
    .await
}

#[cfg(test)]
#[path = "mcp_auth_probe_headers_tests.rs"]
mod headers_tests;
