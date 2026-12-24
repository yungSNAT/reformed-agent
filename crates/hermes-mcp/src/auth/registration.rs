//! RFC 7591 OAuth 2.1 Dynamic Client Registration request and response validation.

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::net::SocketAddr;

use reqwest::Url;
use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::auth::origin::validate_oauth_endpoint_for_server;
use crate::auth::{map_token_body_err, prepare_oauth_client_with};
use crate::http_security::{
    authority_has_userinfo, is_loopback_host, read_bounded_body, remaining_timeout,
    system_lookup_host, validate_configured_http_url, ERROR_BODY_MAX_BYTES, OAUTH_TOKEN_MAX_BYTES,
    OAUTH_TOTAL_TIMEOUT,
};
use crate::McpError;

/// Maximum number of redirect URIs permitted in one registration request.
pub const MAX_REDIRECT_URIS: usize = 16;
/// Maximum length of `client_name` in bytes.
pub const MAX_CLIENT_NAME_LEN: usize = 128;
/// Maximum length of a registered `client_id` in bytes.
pub const MAX_CLIENT_ID_LEN: usize = 512;
/// Maximum length of a registered `client_secret` in bytes.
pub const MAX_CLIENT_SECRET_LEN: usize = 4_096;
/// Maximum length of a requested `scope` string in bytes.
pub const MAX_SCOPE_LEN: usize = 1_024;

const REDACTED_SECRET: &str = "[REDACTED]";
const ALLOWED_GRANT_TYPES: &[&str] = &["authorization_code", "refresh_token", "client_credentials"];
const ALLOWED_AUTH_METHODS: &[&str] = &["none", "client_secret_post", "client_secret_basic"];

/// Validates an OAuth 2.1 redirect URI (RFC 8252 loopback HTTP with explicit port, or HTTPS).
pub fn validate_oauth_redirect_uri(raw: &str) -> Result<Url, McpError> {
    let url = Url::parse(raw).map_err(|_| McpError::Auth("Invalid OAuth redirect URI".into()))?;
    let Some(host) = url
        .host_str()
        .filter(|h| !h.trim_end_matches('.').is_empty())
    else {
        return Err(McpError::Auth(
            "OAuth redirect URI must include a valid host".to_string(),
        ));
    };
    if authority_has_userinfo(raw, &url) || url.fragment().is_some() {
        return Err(McpError::Auth(
            "OAuth redirect URI must not contain credentials or fragments".to_string(),
        ));
    }
    if url.scheme() == "https"
        || (url.scheme() == "http" && is_loopback_host(host) && has_explicit_port(raw))
    {
        return Ok(url);
    }
    Err(McpError::Auth(
        "OAuth redirect URI must use HTTPS or loopback HTTP with an explicit port".to_string(),
    ))
}

// Url::port normalises an explicit :80 away. Inspect only the validated authority.
fn has_explicit_port(raw: &str) -> bool {
    raw.trim()
        .split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .and_then(|authority| authority.rsplit_once(':'))
        .and_then(|(_, port)| port.parse::<u16>().ok())
        .is_some_and(|port| port != 0)
}

/// RFC 7591 Dynamic Client Registration request payload.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicClientRegistrationRequest {
    /// Human-readable client display name.
    pub client_name: String,
    /// Redirect URIs registered for authorization-code callbacks.
    pub redirect_uris: Vec<String>,
    /// OAuth 2.1 grant types requested.
    pub grant_types: Vec<String>,
    /// OAuth 2.1 response types requested.
    pub response_types: Vec<String>,
    /// Token endpoint authentication method (`"none"`, `"client_secret_post"`, or `"client_secret_basic"`).
    pub token_endpoint_auth_method: String,
    /// Optional space-delimited scope list requested at registration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

impl fmt::Debug for DynamicClientRegistrationRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicClientRegistrationRequest")
            .field("client_name", &self.client_name)
            .field("grant_types", &self.grant_types)
            .finish_non_exhaustive()
    }
}

impl DynamicClientRegistrationRequest {
    /// Constructs a public PKCE registration request suitable for OAuth 2.1 native/CLI clients.
    #[must_use]
    pub fn public_pkce(client_name: impl Into<String>, redirect_uris: Vec<String>) -> Self {
        Self {
            client_name: client_name.into(),
            redirect_uris,
            grant_types: vec![
                "authorization_code".to_string(),
                "refresh_token".to_string(),
            ],
            response_types: vec!["code".to_string()],
            token_endpoint_auth_method: "none".to_string(),
            scope: None,
        }
    }

    /// Validates all request fields against RFC 7591 and OAuth 2.1 constraints.
    pub fn validate(&self) -> Result<(), McpError> {
        validate_client_name(&self.client_name)?;
        validate_redirect_uri_list(&self.redirect_uris)?;
        validate_grant_and_response_types(&self.grant_types, &self.response_types)?;
        if !ALLOWED_AUTH_METHODS.contains(&self.token_endpoint_auth_method.as_str()) {
            return Err(McpError::Auth(
                "Unsupported token_endpoint_auth_method for dynamic client registration"
                    .to_string(),
            ));
        }
        validate_optional_scope(self.scope.as_deref())
    }
}

fn validate_client_name(name: &str) -> Result<(), McpError> {
    if name.trim().is_empty()
        || name.len() > MAX_CLIENT_NAME_LEN
        || name.bytes().any(|b| b.is_ascii_control())
    {
        return Err(McpError::Auth(format!(
            "Dynamic registration client_name must be 1..={MAX_CLIENT_NAME_LEN} bytes without control characters"
        )));
    }
    Ok(())
}

fn validate_redirect_uri_list(uris: &[String]) -> Result<(), McpError> {
    if uris.is_empty() || uris.len() > MAX_REDIRECT_URIS {
        return Err(McpError::Auth(format!(
            "Dynamic registration requires 1..={MAX_REDIRECT_URIS} redirect_uris"
        )));
    }
    for uri in uris {
        validate_oauth_redirect_uri(uri)?;
    }
    Ok(())
}

fn validate_grant_and_response_types(
    grant_types: &[String],
    response_types: &[String],
) -> Result<(), McpError> {
    if grant_types.is_empty() {
        return Err(McpError::Auth(
            "Dynamic registration requires at least one grant_type".to_string(),
        ));
    }
    let mut seen = BTreeSet::new();
    for grant in grant_types {
        if !ALLOWED_GRANT_TYPES.contains(&grant.as_str()) || !seen.insert(grant.as_str()) {
            return Err(McpError::Auth(
                "Dynamic registration contains unsupported or duplicate grant_type".to_string(),
            ));
        }
    }
    if response_types.iter().any(|rt| rt != "code") {
        return Err(McpError::Auth(
            "OAuth 2.1 dynamic registration permits only 'code' response_type".to_string(),
        ));
    }
    if seen.contains("authorization_code") && !response_types.iter().any(|rt| rt == "code") {
        return Err(McpError::Auth(
            "authorization_code grant requires 'code' response_type".to_string(),
        ));
    }
    Ok(())
}

fn validate_optional_scope(scope: Option<&str>) -> Result<(), McpError> {
    let Some(scope) = scope else {
        return Ok(());
    };
    if scope.trim().is_empty()
        || scope.len() > MAX_SCOPE_LEN
        || scope.bytes().any(|b| b.is_ascii_control())
    {
        return Err(McpError::Auth(format!(
            "Dynamic registration scope must be 1..={MAX_SCOPE_LEN} bytes without control characters"
        )));
    }
    Ok(())
}

/// RFC 7591 Dynamic Client Registration response payload.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicClientRegistrationResponse {
    /// Issued OAuth client identifier.
    pub client_id: String,
    /// Optional issued OAuth client secret (redacted in `Debug`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// Optional Unix timestamp when `client_id` was issued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id_issued_at: Option<u64>,
    /// Optional Unix timestamp when `client_secret` expires (`0` means non-expiring per RFC 7591).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_expires_at: Option<u64>,
    /// Redirect URIs echoed by the authorization server.
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    /// Grant types echoed by the authorization server.
    #[serde(default)]
    pub grant_types: Vec<String>,
    /// Response types echoed by the authorization server.
    #[serde(default)]
    pub response_types: Vec<String>,
    /// Token endpoint authentication method echoed by the authorization server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint_auth_method: Option<String>,
}

impl DynamicClientRegistrationResponse {
    /// Validates the registration response against the submitted `request` and current `now_unix`.
    pub fn validate_against(
        &self,
        request: &DynamicClientRegistrationRequest,
        now_unix: u64,
    ) -> Result<(), McpError> {
        request.validate()?;
        validate_client_id(&self.client_id)?;
        self.validate_secret_fields(request, now_unix)?;
        self.validate_echoed_policies(request)
    }

    fn validate_secret_fields(
        &self,
        request: &DynamicClientRegistrationRequest,
        now_unix: u64,
    ) -> Result<(), McpError> {
        let effective_auth = self
            .token_endpoint_auth_method
            .as_deref()
            .unwrap_or(&request.token_endpoint_auth_method);
        if !ALLOWED_AUTH_METHODS.contains(&effective_auth) {
            return Err(McpError::Auth(
                "Registration response returned unsupported token_endpoint_auth_method".to_string(),
            ));
        }
        match self.client_secret.as_deref() {
            Some(secret) => validate_client_secret(secret, self.client_secret_expires_at, now_unix),
            None if effective_auth != "none" => Err(McpError::Auth(
                "Confidential client registration response omitted client_secret".to_string(),
            )),
            None => Ok(()),
        }
    }

    fn validate_echoed_policies(
        &self,
        request: &DynamicClientRegistrationRequest,
    ) -> Result<(), McpError> {
        let requested_redirects: BTreeSet<&str> =
            request.redirect_uris.iter().map(String::as_str).collect();
        for uri in &self.redirect_uris {
            validate_oauth_redirect_uri(uri)?;
            if !requested_redirects.contains(uri.as_str()) {
                return Err(McpError::Auth(
                    "Registration response returned an unrequested redirect_uri".to_string(),
                ));
            }
        }
        if self
            .grant_types
            .iter()
            .any(|g| !ALLOWED_GRANT_TYPES.contains(&g.as_str()))
        {
            return Err(McpError::Auth(
                "Registration response returned a disallowed grant_type".to_string(),
            ));
        }
        if self.response_types.iter().any(|rt| rt != "code") {
            return Err(McpError::Auth(
                "Registration response returned a disallowed response_type".to_string(),
            ));
        }
        Ok(())
    }
}

impl fmt::Debug for DynamicClientRegistrationResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicClientRegistrationResponse")
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| REDACTED_SECRET),
            )
            .field("client_id_issued_at", &self.client_id_issued_at)
            .field("client_secret_expires_at", &self.client_secret_expires_at)
            .field("grant_types", &self.grant_types)
            .field("response_types", &self.response_types)
            .field(
                "token_endpoint_auth_method",
                &self.token_endpoint_auth_method,
            )
            .finish()
    }
}

fn validate_client_id(client_id: &str) -> Result<(), McpError> {
    if client_id.is_empty()
        || client_id.len() > MAX_CLIENT_ID_LEN
        || client_id
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(McpError::Auth(
            "Registration response returned invalid client_id".to_string(),
        ));
    }
    Ok(())
}

fn validate_client_secret(
    secret: &str,
    expires_at: Option<u64>,
    now_unix: u64,
) -> Result<(), McpError> {
    if secret.is_empty()
        || secret.len() > MAX_CLIENT_SECRET_LEN
        || secret.bytes().any(|b| b.is_ascii_control())
    {
        return Err(McpError::Auth(
            "Registration response returned invalid client_secret".to_string(),
        ));
    }
    if expires_at.is_some_and(|exp| exp != 0 && exp <= now_unix) {
        return Err(McpError::Auth(
            "Registration response returned an already-expired client_secret".to_string(),
        ));
    }
    Ok(())
}

/// Submits an RFC 7591 dynamic client registration request and validates the response.
pub async fn register_dynamic_client(
    registration_endpoint: &str,
    server_url: &str,
    request: &DynamicClientRegistrationRequest,
    now_unix: u64,
) -> Result<DynamicClientRegistrationResponse, McpError> {
    let deadline = Instant::now() + OAUTH_TOTAL_TIMEOUT;
    register_dynamic_client_with(
        registration_endpoint,
        server_url,
        request,
        now_unix,
        deadline,
        OAUTH_TOKEN_MAX_BYTES,
        system_lookup_host,
    )
    .await
}

pub(crate) async fn register_dynamic_client_with<F, Fut>(
    registration_endpoint: &str,
    server_url: &str,
    request: &DynamicClientRegistrationRequest,
    now_unix: u64,
    deadline: Instant,
    max_bytes: usize,
    resolver: F,
) -> Result<DynamicClientRegistrationResponse, McpError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    request.validate()?;
    let server = validate_configured_http_url(server_url, "MCP resource server")?;
    let endpoint = validate_oauth_endpoint_for_server(
        registration_endpoint,
        &server,
        "OAuth registration endpoint",
    )?;
    let mut response = send_registration_post(endpoint, request, deadline, resolver).await?;
    let body = read_registration_body(&mut response, max_bytes, deadline).await?;
    parse_and_validate_registration(&body, request, now_unix)
}

async fn send_registration_post<F, Fut>(
    endpoint: Url,
    request: &DynamicClientRegistrationRequest,
    deadline: Instant,
    resolver: F,
) -> Result<reqwest::Response, McpError>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: Future<Output = std::io::Result<Vec<SocketAddr>>>,
{
    let client = prepare_oauth_client_with(&endpoint, deadline, resolver).await?;
    let remaining = remaining_timeout(deadline)?;
    tokio::time::timeout(remaining, client.post(endpoint).json(request).send())
        .await
        .map_err(|_| McpError::Auth("Dynamic client registration timed out".to_string()))?
        .map_err(|err| {
            McpError::Auth(format!(
                "Dynamic client registration failed: {}",
                err.without_url()
            ))
        })
}

fn parse_and_validate_registration(
    body: &[u8],
    request: &DynamicClientRegistrationRequest,
    now_unix: u64,
) -> Result<DynamicClientRegistrationResponse, McpError> {
    let parsed: DynamicClientRegistrationResponse = serde_json::from_slice(body)
        .map_err(|_| McpError::Auth("Failed to parse dynamic registration response".to_string()))?;
    parsed.validate_against(request, now_unix)?;
    Ok(parsed)
}

async fn read_registration_body(
    response: &mut reqwest::Response,
    max_bytes: usize,
    deadline: Instant,
) -> Result<Vec<u8>, McpError> {
    let status = response.status();
    if status.is_redirection() {
        return Err(McpError::Auth(format!(
            "OAuth registration endpoint redirect rejected ({status})"
        )));
    }
    if !status.is_success() {
        let error_limit = max_bytes.min(ERROR_BODY_MAX_BYTES);
        let _ = read_bounded_body(response, error_limit, deadline)
            .await
            .map_err(map_token_body_err)?;
        return Err(McpError::Auth(format!(
            "OAuth registration endpoint returned {status}"
        )));
    }
    read_bounded_body(response, max_bytes, deadline)
        .await
        .map_err(map_token_body_err)
}
