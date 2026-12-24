//! RFC 9728 Protected Resource Metadata and RFC 8414 / OIDC Authorization Server discovery.

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::auth::origin::{
    validate_oauth_endpoint_for_server, validate_oauth_issuer_for_server, ServerOrigin,
};
use crate::auth::pkce::{PkcePair, PKCE_CHALLENGE_METHOD};
use crate::auth::registration::validate_oauth_redirect_uri;
use crate::auth::{map_token_body_err, prepare_oauth_client_with};
use crate::http_security::{
    read_bounded_body, remaining_timeout, system_lookup_host, validate_configured_http_url,
    OAUTH_TOKEN_MAX_BYTES, OAUTH_TOTAL_TIMEOUT,
};
use crate::McpError;

/// Maximum metadata response size in bytes (64 KiB).
pub const OAUTH_METADATA_MAX_BYTES: usize = OAUTH_TOKEN_MAX_BYTES;

const OAUTH_RESERVED_QUERY_KEYS: &[&str] = &[
    "response_type",
    "client_id",
    "redirect_uri",
    "code_challenge",
    "code_challenge_method",
    "state",
    "resource",
    "scope",
];

/// RFC 9728 Protected Resource Metadata document.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtectedResourceMetadata {
    /// Protected resource identifier URL.
    pub resource: String,
    /// Candidate authorization server issuer URLs protecting this resource.
    #[serde(default)]
    pub authorization_servers: Vec<String>,
    /// Scopes understood by this protected resource.
    #[serde(default)]
    pub scopes_supported: Vec<String>,
    /// Bearer token presentation methods accepted by this resource.
    #[serde(default)]
    pub bearer_methods_supported: Vec<String>,
}

impl fmt::Debug for ProtectedResourceMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProtectedResourceMetadata")
            .field("issuer_count", &self.authorization_servers.len())
            .finish_non_exhaustive()
    }
}

impl ProtectedResourceMetadata {
    /// Validates this metadata document for `server_url` and returns the primary issuer URL.
    pub fn validate_for_server(&self, server_url: &str) -> Result<Url, McpError> {
        let server = validate_configured_http_url(server_url, "MCP resource server")?;
        // RFC 9728 section 3.3 binds metadata to the full resource identifier.
        if self.resource != server_url {
            return Err(McpError::Auth(
                "Protected resource identifier mismatch".into(),
            ));
        }
        validate_authorization_servers(&self.authorization_servers, &server)
    }
}

fn validate_authorization_servers(issuers: &[String], server: &Url) -> Result<Url, McpError> {
    let mut iter = issuers.iter();
    let Some(first_raw) = iter.next() else {
        return Err(McpError::Auth(
            "Protected resource metadata omitted authorization_servers".to_string(),
        ));
    };
    let primary = validate_oauth_issuer_for_server(first_raw, server)?;
    for issuer_raw in iter {
        validate_oauth_issuer_for_server(issuer_raw, server)?;
    }
    Ok(primary)
}

/// RFC 8414 / OpenID Connect Authorization Server Metadata document.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationServerMetadata {
    /// Issuer identifier URL (must match the discovered issuer per RFC 8414 Section 3.3).
    pub issuer: String,
    /// Optional interactive authorization endpoint URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_endpoint: Option<String>,
    /// Token endpoint URL.
    pub token_endpoint: String,
    /// Optional RFC 7591 dynamic client registration endpoint URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_endpoint: Option<String>,
    /// Supported PKCE code challenge methods (must include `"S256"` when advertised).
    #[serde(default)]
    pub code_challenge_methods_supported: Vec<String>,
    /// Scopes advertised by the authorization server.
    #[serde(default)]
    pub scopes_supported: Vec<String>,
    /// Supported OAuth 2.1 grant types.
    #[serde(default)]
    pub grant_types_supported: Vec<String>,
    /// Supported OAuth 2.1 response types.
    #[serde(default)]
    pub response_types_supported: Vec<String>,
}

/// Validated, SSRF-checked OAuth 2.1 authorization server metadata ready for use.
#[derive(Clone, PartialEq, Eq)]
pub struct ValidatedAuthorizationServer {
    /// Exact issuer identifier from the validated metadata.
    pub issuer: String,
    /// Validated authorization endpoint URL, if advertised.
    pub authorization_endpoint: Option<Url>,
    /// Validated token endpoint URL.
    pub token_endpoint: Url,
    /// Validated RFC 7591 dynamic registration endpoint URL, if advertised.
    pub registration_endpoint: Option<Url>,
    /// Advertised scopes.
    pub scopes_supported: Vec<String>,
}

impl fmt::Debug for AuthorizationServerMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizationServerMetadata")
            .field("grant_types_supported", &self.grant_types_supported)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ValidatedAuthorizationServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidatedAuthorizationServer")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

impl AuthorizationServerMetadata {
    /// Validates issuer identity, PKCE `S256` support, and SSRF safety for every endpoint.
    pub fn validate_for_issuer(
        &self,
        expected_issuer: &str,
        server_url: &str,
    ) -> Result<ValidatedAuthorizationServer, McpError> {
        let server = validate_configured_http_url(server_url, "MCP resource server")?;
        validate_oauth_issuer_for_server(expected_issuer, &server)?;
        // RFC 8414 section 3.3 requires exact equality before URL normalisation.
        if self.issuer != expected_issuer {
            return Err(McpError::Auth(
                "Authorization server issuer mismatch".into(),
            ));
        }
        validate_pkce_support(
            &self.code_challenge_methods_supported,
            self.authorization_endpoint.is_some(),
        )?;
        let token_endpoint = validate_oauth_endpoint_for_server(
            &self.token_endpoint,
            &server,
            "OAuth token endpoint",
        )?;
        let authorization_endpoint = validate_optional_endpoint(
            self.authorization_endpoint.as_deref(),
            &server,
            "OAuth authorization",
        )?;
        let registration_endpoint = validate_optional_endpoint(
            self.registration_endpoint.as_deref(),
            &server,
            "OAuth registration",
        )?;
        Ok(ValidatedAuthorizationServer {
            issuer: self.issuer.clone(),
            authorization_endpoint,
            token_endpoint,
            registration_endpoint,
            scopes_supported: self.scopes_supported.clone(),
        })
    }
}

fn validate_optional_endpoint(
    raw: Option<&str>,
    server: &Url,
    label: &str,
) -> Result<Option<Url>, McpError> {
    match raw {
        Some(value) => Ok(Some(validate_oauth_endpoint_for_server(
            value, server, label,
        )?)),
        None => Ok(None),
    }
}

fn validate_pkce_support(
    methods: &[String],
    has_authorization_endpoint: bool,
) -> Result<(), McpError> {
    let requires_s256 = has_authorization_endpoint || !methods.is_empty();
    if requires_s256 && !methods.iter().any(|method| method == PKCE_CHALLENGE_METHOD) {
        return Err(McpError::Auth(
            "Authorization server does not advertise PKCE S256 support".to_string(),
        ));
    }
    Ok(())
}

/// Computes RFC 9728 Section 3.1 protected-resource discovery URLs in priority order.
pub fn protected_resource_metadata_urls(server_url: &str) -> Result<Vec<Url>, McpError> {
    let server = validate_configured_http_url(server_url, "MCP resource server")?;
    let validated = validate_oauth_endpoint_for_server(server_url, &server, "MCP resource server")?;
    let mut root = validated.clone();
    root.set_path("/.well-known/oauth-protected-resource");
    let path = validated.path().trim_end_matches('/');
    if path.is_empty() {
        return Ok(vec![root]);
    }
    let mut specific = validated.clone();
    specific.set_path(&format!("{}{path}", root.path()));
    Ok(vec![specific, root])
}

/// Computes RFC 8414 and OpenID Connect authorization-server discovery URLs in priority order.
pub fn authorization_server_metadata_urls(
    issuer_url: &str,
    server_url: &str,
) -> Result<Vec<Url>, McpError> {
    let server = validate_configured_http_url(server_url, "MCP resource server")?;
    let issuer = validate_oauth_issuer_for_server(issuer_url, &server)?;
    let origin = ServerOrigin::from_parsed(&issuer)?.as_origin_string();
    let path = issuer.path().trim_end_matches('/');
    let mut raw_urls = Vec::with_capacity(3);
    if !path.is_empty() {
        raw_urls.push(format!(
            "{origin}/.well-known/oauth-authorization-server{path}"
        ));
        raw_urls.push(format!("{origin}/.well-known/openid-configuration{path}"));
        raw_urls.push(format!("{origin}{path}/.well-known/openid-configuration"));
    } else {
        raw_urls.push(format!("{origin}/.well-known/oauth-authorization-server"));
        raw_urls.push(format!("{origin}/.well-known/openid-configuration"));
    }
    parse_candidate_urls(&raw_urls)
}

pub(crate) fn parse_candidate_urls(candidates: &[String]) -> Result<Vec<Url>, McpError> {
    let mut out = Vec::with_capacity(candidates.len());
    for raw in candidates {
        let parsed =
            Url::parse(raw).map_err(|_| McpError::Auth("Invalid discovery URL".to_string()))?;
        out.push(parsed);
    }
    Ok(out)
}

/// Parameters required to build an OAuth 2.1 authorization URL with PKCE `S256` and RFC 8707 `resource`.
#[derive(Clone)]
pub struct AuthorizationUrlParams<'a> {
    /// Configured MCP server URL (validated and bound via `resource`).
    pub server_url: &'a str,
    /// Discovered authorization endpoint URL.
    pub authorization_endpoint: &'a str,
    /// Registered OAuth client identifier.
    pub client_id: &'a str,
    /// Validated OAuth redirect URI.
    pub redirect_uri: &'a str,
    /// PKCE verifier/challenge pair (`S256`).
    pub pkce: &'a PkcePair,
    /// Anti-CSRF state parameter.
    pub state: &'a str,
    /// Optional scopes to request.
    pub scopes: &'a [String],
}

impl fmt::Debug for AuthorizationUrlParams<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizationUrlParams")
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

/// Builds a validated OAuth 2.1 authorization request URL enforcing PKCE `S256` and `resource`.
pub fn build_authorization_url(params: &AuthorizationUrlParams<'_>) -> Result<Url, McpError> {
    let server = validate_configured_http_url(params.server_url, "MCP resource server")?;
    let mut endpoint = validate_oauth_endpoint_for_server(
        params.authorization_endpoint,
        &server,
        "OAuth authorization endpoint",
    )?;
    validate_oauth_redirect_uri(params.redirect_uri)?;
    validate_required_param(params.client_id, "client_id")?;
    validate_required_param(params.state, "state")?;
    if endpoint
        .query_pairs()
        .any(|(key, _)| OAUTH_RESERVED_QUERY_KEYS.contains(&key.as_ref()))
    {
        return Err(McpError::Auth(
            "Authorization endpoint contains colliding OAuth query parameters".to_string(),
        ));
    }
    {
        let mut query = endpoint.query_pairs_mut();
        query.append_pair("response_type", "code");
        query.append_pair("client_id", params.client_id);
        query.append_pair("redirect_uri", params.redirect_uri);
        query.append_pair("code_challenge", params.pkce.challenge());
        query.append_pair("code_challenge_method", params.pkce.challenge_method());
        query.append_pair("state", params.state);
        query.append_pair("resource", params.server_url);
        if !params.scopes.is_empty() {
            query.append_pair("scope", &params.scopes.join(" "));
        }
    }
    Ok(endpoint)
}

fn validate_required_param(value: &str, name: &str) -> Result<(), McpError> {
    if value.trim().is_empty() || value.bytes().any(|b| b.is_ascii_control()) {
        return Err(McpError::Auth(format!(
            "OAuth parameter '{name}' must be non-empty without control characters"
        )));
    }
    Ok(())
}

/// Discovers and validates RFC 9728 Protected Resource Metadata for `server_url`.
pub async fn discover_protected_resource_metadata(
    server_url: &str,
) -> Result<ProtectedResourceMetadata, McpError> {
    let deadline = Instant::now() + OAUTH_TOTAL_TIMEOUT;
    discover_protected_resource_metadata_with(
        server_url,
        deadline,
        OAUTH_METADATA_MAX_BYTES,
        system_lookup_host,
    )
    .await
}

pub(crate) async fn discover_protected_resource_metadata_with<F, Fut>(
    server_url: &str,
    deadline: Instant,
    max_bytes: usize,
    resolver: F,
) -> Result<ProtectedResourceMetadata, McpError>
where
    F: Fn(String, u16) -> Fut + Copy,
    Fut: Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let candidates = protected_resource_metadata_urls(server_url)?;
    let meta: ProtectedResourceMetadata =
        fetch_first_metadata(&candidates, deadline, max_bytes, resolver).await?;
    meta.validate_for_server(server_url)?;
    Ok(meta)
}

/// Discovers and validates RFC 8414 / OIDC Authorization Server Metadata for `issuer_url`.
pub async fn discover_authorization_server_metadata(
    issuer_url: &str,
    server_url: &str,
) -> Result<ValidatedAuthorizationServer, McpError> {
    let deadline = Instant::now() + OAUTH_TOTAL_TIMEOUT;
    discover_authorization_server_metadata_with(
        issuer_url,
        server_url,
        deadline,
        OAUTH_METADATA_MAX_BYTES,
        system_lookup_host,
    )
    .await
}

pub(crate) async fn discover_authorization_server_metadata_with<F, Fut>(
    issuer_url: &str,
    server_url: &str,
    deadline: Instant,
    max_bytes: usize,
    resolver: F,
) -> Result<ValidatedAuthorizationServer, McpError>
where
    F: Fn(String, u16) -> Fut + Copy,
    Fut: Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let candidates = authorization_server_metadata_urls(issuer_url, server_url)?;
    let meta: AuthorizationServerMetadata =
        fetch_first_metadata(&candidates, deadline, max_bytes, resolver).await?;
    meta.validate_for_issuer(issuer_url, server_url)
}

enum MetadataAttempt<T> {
    Found(T),
    NotFound(reqwest::StatusCode),
}

async fn send_metadata_get<F, Fut>(
    candidate: &Url,
    deadline: Instant,
    resolver: F,
) -> Result<reqwest::Response, McpError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let client = prepare_oauth_client_with(candidate, deadline, resolver).await?;
    let remaining = remaining_timeout(deadline)?;
    tokio::time::timeout(remaining, client.get(candidate.clone()).send())
        .await
        .map_err(|_| McpError::Auth("OAuth metadata request timed out".to_string()))?
        .map_err(|err| {
            McpError::Auth(format!(
                "OAuth metadata request failed: {}",
                err.without_url()
            ))
        })
}

async fn fetch_single_metadata<T, F, Fut>(
    candidate: &Url,
    deadline: Instant,
    max_bytes: usize,
    resolver: F,
) -> Result<MetadataAttempt<T>, McpError>
where
    T: serde::de::DeserializeOwned,
    F: FnOnce(String, u16) -> Fut,
    Fut: Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let mut response = send_metadata_get(candidate, deadline, resolver).await?;
    let status = response.status();
    if status.is_redirection() {
        return Err(McpError::Auth(format!(
            "OAuth metadata endpoint redirect rejected ({status})"
        )));
    }
    if !status.is_success() {
        return Ok(MetadataAttempt::NotFound(status));
    }
    let body = read_bounded_body(&mut response, max_bytes, deadline)
        .await
        .map_err(map_token_body_err)?;
    let parsed = serde_json::from_slice(&body)
        .map_err(|_| McpError::Auth("Failed to parse OAuth metadata response".to_string()))?;
    Ok(MetadataAttempt::Found(parsed))
}

pub(crate) async fn fetch_first_metadata<T, F, Fut>(
    candidates: &[Url],
    deadline: Instant,
    max_bytes: usize,
    resolver: F,
) -> Result<T, McpError>
where
    T: serde::de::DeserializeOwned,
    F: Fn(String, u16) -> Fut + Copy,
    Fut: Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let mut last_status: Option<reqwest::StatusCode> = None;
    for candidate in candidates {
        match fetch_single_metadata(candidate, deadline, max_bytes, resolver).await? {
            MetadataAttempt::Found(value) => return Ok(value),
            MetadataAttempt::NotFound(status) => last_status = Some(status),
        }
    }
    let detail = last_status
        .map(|s| format!("last status {s}"))
        .unwrap_or_else(|| "no metadata endpoints available".to_string());
    Err(McpError::Auth(format!(
        "OAuth metadata discovery failed ({detail})"
    )))
}
