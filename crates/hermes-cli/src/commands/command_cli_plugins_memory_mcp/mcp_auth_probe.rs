//! HTTP reachability probe client builder and bound-auth attachment for `hermes mcp test`.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;

use hermes_core::AgentError;
use reqwest::header::{HeaderName, HeaderValue};

use crate::mcp_config::{expand_env_template, redact_display, McpServerEntry};

use super::{
    resolve_bound_mcp_auth_token_in_async, validate_mcp_probe_url, McpAuthLookup,
    ValidatedMcpProbeUrl,
};

/// Result of probing an HTTP MCP server endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum McpProbeOutcome {
    /// Endpoint responded with a non-auth HTTP status (or an OAuth server responded with 401/403).
    Reachable(u16),
    /// Plain-HTTP endpoint rejected static/bearer credentials (401/403) or required auth (401).
    NeedsAuth {
        status: u16,
        credentials_sent: bool,
        detail: String,
    },
    /// Transport or network error before receiving an HTTP response.
    Unreachable(String),
}

/// Classifies a plain-HTTP probe status code into `Reachable` or `NeedsAuth`.
///
/// Mirrors the plain-HTTP auth contract:
/// - OAuth servers (`is_oauth == true`) handle 401/403 via OAuth discovery, not static headers.
/// - When credentials were sent, both 401 and 403 mean those credentials were rejected.
/// - When no credentials were sent, only 401 means authentication is required
///   (403 stays reachable).
#[must_use]
pub(crate) fn classify_http_probe_status(
    srv: &str,
    url: &str,
    status: u16,
    is_oauth: bool,
    credentials_sent: bool,
) -> McpProbeOutcome {
    if !is_oauth
        && ((credentials_sent && matches!(status, 401 | 403))
            || (!credentials_sent && status == 401))
    {
        let what = if credentials_sent {
            "credentials rejected"
        } else {
            "authentication required"
        };
        let fix = if credentials_sent {
            "update the Authorization header or token for this server in config.yaml or .env"
        } else {
            "configure OAuth (auth: oauth) or an Authorization header for this server"
        };
        let detail = format!(
            "MCP server '{}': {what} (HTTP {status} from GET {}); {fix}",
            redact_display(srv),
            redact_display(url)
        );
        return McpProbeOutcome::NeedsAuth {
            status,
            credentials_sent,
            detail,
        };
    }
    McpProbeOutcome::Reachable(status)
}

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

async fn attach_bound_mcp_auth(
    req: reqwest::RequestBuilder,
    config_dir: &Path,
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
) -> (reqwest::RequestBuilder, bool) {
    match resolve_bound_mcp_auth_token_in_async(
        config_dir.to_path_buf(),
        mcp_auth_path.to_path_buf(),
        srv.to_string(),
        url.to_string(),
    )
    .await
    {
        Ok(McpAuthLookup::Bound { token, .. }) => (req.bearer_auth(token), true),
        Ok(other) => {
            if let Some(prompt) = other.reauth_prompt(srv) {
                println!("  Auth: refused ({prompt})");
            }
            (req, false)
        }
        Err(err) => {
            println!("  Auth: refused ({err})");
            (req, false)
        }
    }
}

fn attach_static_headers(
    mut req: reqwest::RequestBuilder,
    headers: &BTreeMap<String, String>,
    env_overrides: Option<&BTreeMap<String, String>>,
) -> (reqwest::RequestBuilder, bool) {
    let mut attached = false;
    for (raw_name, raw_value) in headers {
        let (expanded, has_unresolved) = expand_env_template(raw_value, |key| {
            env_overrides
                .and_then(|map| map.get(key).cloned())
                .or_else(|| std::env::var(key).ok())
        });
        let trimmed = expanded.trim();
        if has_unresolved || trimmed.is_empty() || !trimmed.is_ascii() {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(raw_name.trim().as_bytes()),
            HeaderValue::from_str(trimmed),
        ) {
            req = req.header(name, val);
            attached = true;
        }
    }
    (req, attached)
}

/// Options controlling authentication headers and ephemeral environment
/// overrides for an HTTP MCP server reachability probe.
pub(crate) struct McpHttpProbeOptions<'a> {
    pub(crate) allow_auth: bool,
    pub(crate) is_oauth: bool,
    pub(crate) headers: &'a BTreeMap<String, String>,
    pub(crate) env_overrides: Option<&'a BTreeMap<String, String>>,
}

async fn execute_probe_request(
    client: &reqwest::Client,
    config_dir: &Path,
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
    target: ValidatedMcpProbeUrl,
    opts: &McpHttpProbeOptions<'_>,
) -> (McpProbeOutcome, Option<reqwest::StatusCode>) {
    let mut req = client
        .get(target.request_url)
        .timeout(std::time::Duration::from_secs(5));
    let mut credentials_sent = false;
    if !opts.allow_auth {
        println!("  Auth: withheld (server is disabled)");
    } else if target.allows_bearer_auth {
        if !opts.headers.is_empty() {
            let (next_req, sent_headers) =
                attach_static_headers(req, opts.headers, opts.env_overrides);
            req = next_req;
            credentials_sent |= sent_headers;
        }
        if opts.is_oauth || opts.headers.is_empty() {
            let (next_req, sent_bearer) =
                attach_bound_mcp_auth(req, config_dir, mcp_auth_path, srv, url).await;
            req = next_req;
            credentials_sent |= sent_bearer;
        }
    } else {
        println!("  Auth: withheld (bearer tokens require https:// or loopback http://)");
    }
    match req.send().await {
        Ok(resp) => {
            let code = resp.status();
            let outcome = classify_http_probe_status(
                srv,
                url,
                code.as_u16(),
                opts.is_oauth,
                credentials_sent,
            );
            (outcome, Some(code))
        }
        // The error would otherwise print the unredacted URL.
        Err(err) => (
            McpProbeOutcome::Unreachable(err.without_url().to_string()),
            None,
        ),
    }
}

fn print_probe_outcome(outcome: &McpProbeOutcome, status_code: Option<reqwest::StatusCode>) {
    match outcome {
        McpProbeOutcome::NeedsAuth { status, detail, .. } => {
            println!("  Status: {status} (needs_auth: {detail})");
        }
        McpProbeOutcome::Reachable(_) => {
            if let Some(code) = status_code {
                println!("  Status: {code} (reachable)");
            }
        }
        McpProbeOutcome::Unreachable(err) => {
            println!("  Status: unreachable ({err})");
        }
    }
}

/// Probes an HTTP MCP server with optional custom headers and ephemeral environment
/// overrides (for probe-before-write secret rotation), returning the structured outcome.
pub(crate) async fn probe_mcp_http_server_with_headers(
    client: &reqwest::Client,
    config_dir: &Path,
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
    opts: &McpHttpProbeOptions<'_>,
) -> Result<McpProbeOutcome, AgentError> {
    let target = validate_mcp_probe_url(url)?;
    let (outcome, _) =
        execute_probe_request(client, config_dir, mcp_auth_path, srv, url, target, opts).await;
    Ok(outcome)
}

/// Probes a configured HTTP MCP server entry and prints its reachability or auth status.
pub(crate) async fn probe_mcp_http_server_with_entry_in(
    config_dir: &Path,
    mcp_auth_path: &Path,
    entry: &McpServerEntry,
    dotenv_map: Option<&BTreeMap<String, String>>,
) -> Result<McpProbeOutcome, AgentError> {
    let url = entry.url.as_deref().unwrap_or_default();
    let target = validate_mcp_probe_url(url)?;
    let client = build_probe_client_builder(&target)
        .build()
        .map_err(|err| AgentError::Io(format!("failed to build HTTP probe client: {err}")))?;
    let opts = McpHttpProbeOptions {
        allow_auth: entry.enabled,
        is_oauth: entry.uses_oauth(),
        headers: &entry.headers,
        env_overrides: dotenv_map,
    };
    let (outcome, status_code) = execute_probe_request(
        &client,
        config_dir,
        mcp_auth_path,
        &entry.name,
        url,
        target,
        &opts,
    )
    .await;
    print_probe_outcome(&outcome, status_code);
    Ok(outcome)
}

#[cfg(test)]
async fn probe_validated_mcp_http_server(
    client: &reqwest::Client,
    config_dir: &Path,
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
    target: ValidatedMcpProbeUrl,
    allow_auth: bool,
) -> Result<(), AgentError> {
    let empty_headers = BTreeMap::new();
    let opts = McpHttpProbeOptions {
        allow_auth,
        is_oauth: false,
        headers: &empty_headers,
        env_overrides: None,
    };
    let (outcome, status_code) =
        execute_probe_request(client, config_dir, mcp_auth_path, srv, url, target, &opts).await;
    print_probe_outcome(&outcome, status_code);
    Ok(())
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
    probe_validated_mcp_http_server(client, config_dir, mcp_auth_path, srv, url, target, true).await
}

#[cfg(test)]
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
    probe_validated_mcp_http_server(
        &client,
        config_dir,
        mcp_auth_path,
        srv,
        url,
        target,
        allow_auth,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn probe_mcp_http_server(
    mcp_auth_path: &Path,
    srv: &str,
    url: &str,
) -> Result<(), AgentError> {
    let config_dir = mcp_auth_path.parent().unwrap_or(Path::new(""));
    probe_mcp_http_server_in(config_dir, mcp_auth_path, srv, url, true).await
}
