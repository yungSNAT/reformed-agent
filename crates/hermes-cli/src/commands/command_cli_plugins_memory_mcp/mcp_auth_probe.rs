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
    // Same ceiling as hermes_mcp's HTTP transport. Check before inserting any values.
    const MAX_HEADER_COUNT: usize = 64;
    if configured.len() > MAX_HEADER_COUNT {
        return Err(AgentError::Config(format!(
            "Configure at most {MAX_HEADER_COUNT} MCP HTTP headers per server."
        )));
    }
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
        let mut value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
            AgentError::Config(
                "Invalid saved MCP token. Run reformed mcp login <name> again.".into(),
            )
        })?;
        value.set_sensitive(true);
        headers.insert(AUTHORIZATION, value);
    }
    Ok(headers)
}

#[derive(Default)]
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

fn load_user_mcp_servers(
    dir: &Path,
    file: &'static str,
) -> Result<Option<Vec<McpServerEntry>>, AgentError> {
    let raw = match std::fs::read_to_string(dir.join(file)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => {
            return Err(AgentError::Config(format!(
                "Cannot read {file} for MCP settings."
            )))
        }
    };
    let invalid = || AgentError::Config(format!("Check {file} and its mcp_servers list."));
    if file == "gateway.json" {
        let mut root: serde_json::Value = serde_json::from_str(&raw).map_err(|_| invalid())?;
        let map = root.as_object_mut().ok_or_else(invalid)?;
        return serde_json::from_value(map.remove("mcp_servers").unwrap_or_default())
            .map_err(|_| invalid());
    }
    let mut servers = match serde_yaml::from_str(&raw) {
        Ok(serde_yaml::Value::Mapping(mut map)) => map.remove("mcp_servers").unwrap_or_default(),
        Ok(serde_yaml::Value::Null) => return Ok(None),
        _ => return Err(invalid()),
    };
    hermes_config::loader::expand_env_vars_in_yaml(&mut servers);
    serde_yaml::from_value(servers).map_err(|_| invalid())
}

fn check_managed_dir(dir: Option<&OsStr>) -> Result<(), AgentError> {
    let path = Path::new(dir.unwrap_or_default());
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
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(AgentError::Config(
                    "Failed to read managed MCP header configuration".into(),
                ));
            }
        }
    }
    Ok(())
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

fn configured_headers(
    config_dir: &Path,
    srv: &str,
    expected_canonical_url: &str,
    scope: &ProbeConfigScope,
) -> Result<BTreeMap<String, String>, AgentError> {
    check_managed_dir(scope.managed_dir_env.as_deref())?;
    let mut servers = Vec::new();
    if !scope.ignore_user_config {
        for file in ["gateway.json", "config.yaml", "cli-config.yaml"] {
            servers = load_user_mcp_servers(config_dir, file)?.unwrap_or(servers);
        }
    }
    if let Some(dir) = &scope.managed_scope_dir {
        let invalid = || AgentError::Config("Check mcp_servers in managed config.yaml.".into());
        let entries = hermes_config::managed_config::managed_config_yaml(dir)
            .map_err(|_| invalid())?
            .and_then(|mut doc| doc.as_mapping_mut()?.remove("mcp_servers"))
            .unwrap_or_default();
        servers = serde_yaml::from_value::<Option<_>>(entries)
            .map_err(|_| invalid())?
            .unwrap_or(servers);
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
            println!("  Auth: refused ({err}). To sign in again, run reformed mcp login <name>.");
            None
        }
    }
}

async fn probe_http(
    dir: &Path,
    auth: &Path,
    srv: &str,
    url: &str,
    allow_auth: bool,
    scope: Option<ProbeConfigScope>,
    client: Option<&reqwest::Client>,
) -> Result<(), AgentError> {
    let target = validate_mcp_probe_url(url)?;
    let client = client.cloned().unwrap_or_else(|| {
        build_probe_client_builder(&target)
            .build()
            .expect("HTTP client builds as Client::new() does")
    });
    let mut req = client
        .get(target.request_url)
        .timeout(std::time::Duration::from_secs(5));
    if !allow_auth {
        println!("  Auth: withheld (server is disabled)");
    } else if target.allows_bearer_auth {
        let (dir, auth) = (dir.to_owned(), auth.to_owned());
        let (name, url) = (srv.to_owned(), url.to_owned());
        let headers = run_blocking(move || {
            let scope = scope.unwrap_or_else(ProbeConfigScope::from_env);
            let configured = configured_headers(&dir, &name, &target.canonical.url, &scope)?;
            let lookup = resolve_bound_mcp_auth_token_in(&dir, &auth, &name, &url);
            let token = extract_probe_bound_token(&name, lookup);
            build_probe_header_map(&configured, token.as_deref())
        })
        .await?;
        req = req.headers(headers);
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
    probe_http(config_dir, mcp_auth_path, srv, url, allow_auth, None, None).await
}

#[cfg(test)]
pub(crate) async fn probe_mcp_http_server_with_client(
    client: &reqwest::Client,
    auth: &Path,
    srv: &str,
    url: &str,
) -> Result<(), AgentError> {
    let dir = auth.parent().unwrap_or(Path::new(""));
    let scope = Some(ProbeConfigScope::default());
    probe_http(dir, auth, srv, url, true, scope, Some(client)).await
}

#[cfg(test)]
pub(crate) async fn probe_mcp_http_server(
    auth: &Path,
    srv: &str,
    url: &str,
) -> Result<(), AgentError> {
    let dir = auth.parent().unwrap_or(Path::new(""));
    let scope = Some(ProbeConfigScope::default());
    probe_http(dir, auth, srv, url, true, scope, None).await
}

#[cfg(test)]
#[path = "mcp_auth_probe_headers_tests.rs"]
mod headers_tests;
