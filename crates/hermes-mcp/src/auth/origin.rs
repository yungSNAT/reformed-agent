//! Origin-bound OAuth 2.1 grant validation and normalized MCP server origins.

use std::fmt;

use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::http_security::{
    authority_has_userinfo, is_loopback_host, validate_configured_http_url,
    validate_public_https_url,
};
use crate::McpError;

/// Maximum length in bytes of a stored OAuth access or refresh token.
pub const MAX_OAUTH_TOKEN_LEN: usize = 4_096;

/// Placeholder rendered when redacting secret OAuth fields in debug output.
const REDACTED_SECRET: &str = "[REDACTED]";

fn default_bearer_token_type() -> String {
    "Bearer".to_string()
}

/// Normalized `(scheme, host, effective_port)` origin of a configured MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ServerOrigin {
    scheme: String,
    host: String,
    port: u16,
}

impl ServerOrigin {
    /// Parses and validates a configured MCP server URL into a normalized origin.
    pub fn from_url(raw: &str) -> Result<Self, McpError> {
        let parsed = validate_configured_http_url(raw, "MCP server")?;
        Self::from_parsed(&parsed)
    }

    /// Extracts a normalized origin from an already-validated HTTP(S) [`Url`].
    pub(crate) fn from_parsed(url: &Url) -> Result<Self, McpError> {
        let scheme = url.scheme().to_ascii_lowercase();
        let raw_host = url
            .host_str()
            .ok_or_else(|| McpError::Config("MCP server URL must include a host".to_string()))?;
        let host = raw_host.trim_end_matches('.').to_ascii_lowercase();
        if host.is_empty() {
            return Err(McpError::Config(
                "MCP server URL must include a valid host".to_string(),
            ));
        }
        let port = url.port_or_known_default().ok_or_else(|| {
            McpError::Config("MCP server URL must use http or https scheme".to_string())
        })?;
        Ok(Self { scheme, host, port })
    }

    /// Returns the normalized lower-case scheme (`"https"` or `"http"`).
    #[must_use]
    pub fn scheme(&self) -> &str {
        &self.scheme
    }

    /// Returns the normalized lower-case host (with brackets for IPv6 literals).
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Returns the effective port (`443` for default HTTPS, `80` for default HTTP).
    #[must_use]
    pub fn effective_port(&self) -> u16 {
        self.port
    }

    /// Returns `true` when this origin points at a loopback host.
    #[must_use]
    pub fn is_loopback(&self) -> bool {
        is_loopback_host(&self.host)
    }

    /// Returns `true` when `raw_url` is a valid configured URL matching this origin.
    #[must_use]
    pub fn matches_url(&self, raw_url: &str) -> bool {
        Self::from_url(raw_url).is_ok_and(|other| other == *self)
    }

    /// Formats the canonical origin without a default port (`https://host` or `https://host:port`).
    #[must_use]
    pub fn as_origin_string(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for ServerOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let is_default = (self.scheme == "https" && self.port == 443)
            || (self.scheme == "http" && self.port == 80);
        if is_default {
            write!(f, "{}://{}", self.scheme, self.host)
        } else {
            write!(f, "{}://{}:{}", self.scheme, self.host, self.port)
        }
    }
}

/// Persisted OAuth 2.1 grant bound strictly to one normalized MCP server origin.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginBoundOAuthGrant {
    /// Normalized `(scheme, host, effective_port)` this grant may be sent to.
    pub server_origin: ServerOrigin,
    /// Bearer access token issued for the bound origin.
    pub access_token: String,
    /// Optional refresh token associated with this grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// OAuth token type (defaults to `"Bearer"`).
    #[serde(default = "default_bearer_token_type")]
    pub token_type: String,
    /// Optional space-delimited scope list returned by the authorization server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Optional token expiry timestamp in Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix: Option<u64>,
    /// Optional normalized issuer identifier that issued this grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// Optional validated token endpoint used to refresh this grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    /// Optional registered OAuth client identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
}

impl OriginBoundOAuthGrant {
    /// Creates a new OAuth grant bound to the normalized origin of `server_url`.
    pub fn new(server_url: &str, access_token: impl Into<String>) -> Result<Self, McpError> {
        let server_origin = ServerOrigin::from_url(server_url)?;
        let access_token = access_token.into();
        validate_oauth_token_value(&access_token, "OAuth access token")?;
        Ok(Self {
            server_origin,
            access_token,
            refresh_token: None,
            token_type: default_bearer_token_type(),
            scope: None,
            expires_at_unix: None,
            issuer: None,
            token_endpoint: None,
            client_id: None,
        })
    }

    /// Validates token syntax, optional endpoints, and strict origin binding for `server_url`.
    pub fn validate_for_server_url(&self, server_url: &str) -> Result<(), McpError> {
        let server = validate_configured_http_url(server_url, "MCP server")?;
        let expected_origin = ServerOrigin::from_parsed(&server)?;
        if self.server_origin != expected_origin {
            return Err(McpError::Auth(format!(
                "OAuth grant origin '{}' does not match MCP server origin '{expected_origin}'",
                self.server_origin
            )));
        }
        validate_oauth_token_value(&self.access_token, "OAuth access token")?;
        if let Some(refresh) = self.refresh_token.as_deref() {
            validate_oauth_token_value(refresh, "OAuth refresh token")?;
        }
        self.validate_optional_metadata(&server)
    }

    fn validate_optional_metadata(&self, server: &Url) -> Result<(), McpError> {
        if self.token_type.is_empty()
            || self
                .token_type
                .bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        {
            return Err(McpError::Auth("Invalid OAuth token_type".to_string()));
        }
        if let Some(issuer) = self.issuer.as_deref() {
            validate_oauth_issuer_for_server(issuer, server)?;
        }
        if let Some(endpoint) = self.token_endpoint.as_deref() {
            validate_oauth_endpoint_for_server(endpoint, server, "OAuth token endpoint")?;
        }
        Ok(())
    }

    /// Returns `true` when this grant has expired at `now_unix` accounting for `skew_secs`.
    #[must_use]
    pub fn is_expired_at(&self, now_unix: u64, skew_secs: u64) -> bool {
        self.expires_at_unix
            .is_some_and(|exp| now_unix.saturating_add(skew_secs) >= exp)
    }

    /// Validates origin binding and expiry, returning the access token if usable for `server_url`.
    pub fn token_for_server_url(
        &self,
        server_url: &str,
        now_unix: u64,
        skew_secs: u64,
    ) -> Result<&str, McpError> {
        self.validate_for_server_url(server_url)?;
        if self.is_expired_at(now_unix, skew_secs) {
            return Err(McpError::Auth(
                "Origin-bound OAuth grant has expired".to_string(),
            ));
        }
        Ok(&self.access_token)
    }
}

impl fmt::Debug for OriginBoundOAuthGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OriginBoundOAuthGrant")
            .field("server_origin", &self.server_origin)
            .field("access_token", &REDACTED_SECRET)
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| REDACTED_SECRET),
            )
            .field("token_type", &self.token_type)
            .field("scope", &self.scope)
            .field("expires_at_unix", &self.expires_at_unix)
            .field("issuer", &self.issuer)
            .field("token_endpoint", &self.token_endpoint)
            .field("client_id", &self.client_id)
            .finish()
    }
}

/// Validates a non-empty OAuth token without ASCII control characters or whitespace.
pub(crate) fn validate_oauth_token_value(token: &str, label: &str) -> Result<(), McpError> {
    if token.is_empty()
        || token.len() > MAX_OAUTH_TOKEN_LEN
        || token
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(McpError::Auth(format!(
            "{label} must be 1..={MAX_OAUTH_TOKEN_LEN} bytes without control characters or whitespace"
        )));
    }
    Ok(())
}

/// Validates an OAuth endpoint URL against `configured_server`, blocking SSRF steering.
///
/// A loopback MCP server permits loopback OAuth endpoints (HTTP or HTTPS) for local development.
/// A non-loopback MCP server strictly requires public HTTPS endpoints with no userinfo or fragment.
pub(crate) fn validate_oauth_endpoint_for_server(
    raw: &str,
    configured_server: &Url,
    label: &str,
) -> Result<Url, McpError> {
    let parsed = Url::parse(raw).map_err(|_| McpError::Auth(format!("Invalid {label} URL")))?;
    if authority_has_userinfo(raw, &parsed) || parsed.fragment().is_some() {
        return Err(McpError::Forbidden(format!(
            "{label} must not contain URL credentials or fragments"
        )));
    }
    let server_is_loopback = configured_server.host_str().is_some_and(is_loopback_host);
    let target_is_loopback = parsed.host_str().is_some_and(is_loopback_host);
    if server_is_loopback && target_is_loopback {
        return validate_configured_http_url(raw, label);
    }
    let (validated, _target) = validate_public_https_url(raw)?;
    Ok(validated)
}

/// Validates an OAuth issuer URL per RFC 8414 Section 2 (no query, fragment, credentials, or SSRF).
pub(crate) fn validate_oauth_issuer_for_server(
    raw: &str,
    configured_server: &Url,
) -> Result<Url, McpError> {
    let url = validate_oauth_endpoint_for_server(raw, configured_server, "OAuth issuer")?;
    if url.query().is_some() {
        return Err(McpError::Auth(
            "OAuth issuer URL must not contain a query string".to_string(),
        ));
    }
    Ok(url)
}

/// Normalizes an OAuth issuer URL for exact RFC 8414 Section 3.3 equality comparison.
pub(crate) fn normalized_issuer_string(url: &Url) -> Result<String, McpError> {
    let origin = ServerOrigin::from_parsed(url)?;
    let path = url.path().trim_end_matches('/');
    if path.is_empty() {
        Ok(origin.as_origin_string())
    } else {
        Ok(format!("{origin}{path}"))
    }
}
