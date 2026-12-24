//! Shared outbound HTTP client and bounded response guards for tool backends.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use hermes_core::ToolError;
use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Response, StatusCode, Url};
use serde_json::Value;
use uuid::Uuid;

pub(crate) const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const IMAGE_DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub(crate) const MAX_JSON_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_IMAGE_API_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_REMOTE_IMAGE_BYTES: usize = 20 * 1024 * 1024;
pub(crate) const MAX_IMAGE_DOWNLOAD_REDIRECTS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LoopbackTarget {
    pub(crate) is_loopback: bool,
    pub(crate) localhost_port: Option<u16>,
}

impl LoopbackTarget {
    pub(crate) const REMOTE: Self = Self {
        is_loopback: false,
        localhost_port: None,
    };
}

#[derive(Debug, Clone)]
pub(crate) struct ValidatedEndpoint {
    pub(crate) url: Url,
    pub(crate) loopback: LoopbackTarget,
}

fn split_scheme_and_authority(trimmed: &str) -> Result<(&str, &str), String> {
    let Some((scheme, after_scheme)) = trimmed.split_once("://") else {
        return Err("URL must include an http:// or https:// scheme".to_string());
    };
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err("unsupported URL scheme (expected http:// or https://)".to_string());
    }
    let end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..end];
    if authority.is_empty() || authority.contains('\\') {
        return Err("URL authority is empty or malformed".to_string());
    }
    Ok((scheme, authority))
}

fn extract_raw_host(authority: &str) -> Result<&str, String> {
    if let Some(bracket_end) = authority.find(']') {
        if !authority.starts_with('[') {
            return Err("URL authority has malformed IPv6 brackets".to_string());
        }
        let rest = &authority[bracket_end + 1..];
        if !rest.is_empty() && !rest.starts_with(':') {
            return Err("URL authority has unexpected suffix after IPv6 host".to_string());
        }
        return Ok(&authority[..=bracket_end]);
    }
    let host = authority
        .split_once(':')
        .map_or(authority, |(host, _)| host);
    if host.is_empty() {
        return Err("URL authority is missing a host".to_string());
    }
    Ok(host)
}

fn classify_canonical_loopback(raw_host: &str, url: &Url) -> LoopbackTarget {
    if raw_host.eq_ignore_ascii_case("localhost") {
        return LoopbackTarget {
            is_loopback: true,
            localhost_port: url.port_or_known_default(),
        };
    }
    if raw_host == "[::1]" {
        return LoopbackTarget {
            is_loopback: true,
            localhost_port: None,
        };
    }
    let canonical_v4 = raw_host
        .parse::<Ipv4Addr>()
        .ok()
        .is_some_and(|ip| ip.is_loopback() && ip.to_string() == raw_host);
    LoopbackTarget {
        is_loopback: canonical_v4,
        localhost_port: None,
    }
}

fn parse_url_host_ip(host: &str) -> Option<IpAddr> {
    if let Some(v6) = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return v6.parse::<Ipv6Addr>().ok().map(IpAddr::V6);
    }
    host.parse::<Ipv4Addr>().ok().map(IpAddr::V4)
}

pub(crate) fn is_non_public_ip(ip: IpAddr) -> bool {
    let normalized = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    };
    match normalized {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
        }
    }
}

pub(crate) fn url_has_non_public_ip(url: &Url) -> bool {
    url.host_str()
        .and_then(parse_url_host_ip)
        .is_some_and(is_non_public_ip)
}

fn url_resolves_to_loopback_host(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if let Some(ip) = parse_url_host_ip(host) {
        return match ip {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => {
                v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
            }
        };
    }
    let trimmed = host.trim_end_matches('.');
    trimmed.eq_ignore_ascii_case("localhost")
        || trimmed
            .rsplit_once('.')
            .is_some_and(|(_, tld)| tld.eq_ignore_ascii_case("localhost"))
}

fn check_parsed_endpoint(
    url: Url,
    raw_host: &str,
    allow_query: bool,
) -> Result<ValidatedEndpoint, String> {
    if url.fragment().is_some() {
        return Err("URL must not include a fragment".to_string());
    }
    if !allow_query && url.query().is_some() {
        return Err("endpoint base URL must not include a query string".to_string());
    }
    let loopback = classify_canonical_loopback(raw_host, &url);
    if !loopback.is_loopback && url_resolves_to_loopback_host(&url) {
        return Err("non-canonical loopback host is not allowed".to_string());
    }
    if url.scheme() == "http" && !loopback.is_loopback {
        return Err("plain http:// is only allowed for canonical loopback endpoints".to_string());
    }
    Ok(ValidatedEndpoint { url, loopback })
}

pub(crate) fn validate_endpoint_url(
    raw: &str,
    allow_query: bool,
) -> Result<ValidatedEndpoint, String> {
    if raw.chars().any(char::is_control) {
        return Err("URL contains control characters".to_string());
    }
    let trimmed = raw.trim();
    let (_, authority) = split_scheme_and_authority(trimmed)?;
    if authority.contains('@') {
        return Err("URL must not contain embedded userinfo credentials".to_string());
    }
    let raw_host = extract_raw_host(authority)?;
    let url = Url::parse(trimmed).map_err(|err| format!("invalid URL: {err}"))?;
    check_parsed_endpoint(url, raw_host, allow_query)
}

fn extract_cdp_authority(trimmed: &str) -> Result<&str, String> {
    let (_, after_scheme) = trimmed
        .split_once("://")
        .ok_or_else(|| "CDP URL is missing a scheme".to_string())?;
    let end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..end];
    if authority.is_empty() || authority.contains('\\') {
        return Err("CDP URL authority is malformed".to_string());
    }
    Ok(authority)
}

pub(crate) fn inspect_cdp_discovery_url(raw: &str, parsed: &Url) -> Result<LoopbackTarget, String> {
    if raw.chars().any(char::is_control) {
        return Err("CDP URL contains control characters".to_string());
    }
    let authority = extract_cdp_authority(raw.trim())?;
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host_port)| host_port);
    let raw_host = extract_raw_host(host_port)?;
    let loopback = classify_canonical_loopback(raw_host, parsed);
    let has_userinfo = !parsed.username().is_empty() || parsed.password().is_some();
    if parsed.scheme() == "http" && has_userinfo && !loopback.is_loopback {
        return Err(
            "CDP discovery refuses embedded credentials over non-loopback http".to_string(),
        );
    }
    Ok(loopback)
}

pub(crate) fn configure_client_builder(
    loopback: LoopbackTarget,
    connect_timeout: Duration,
    request_timeout: Duration,
    redirect_policy: Policy,
) -> ClientBuilder {
    let mut builder = Client::builder()
        .redirect(redirect_policy)
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .referer(false);
    if loopback.is_loopback {
        builder = builder.no_proxy();
        if let Some(port) = loopback.localhost_port {
            let pinned = [
                SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
                SocketAddr::from((Ipv6Addr::LOCALHOST, port)),
            ];
            builder = builder.resolve_to_addrs("localhost", &pinned);
        }
    }
    builder
}

pub(crate) fn configure_api_client_builder(
    loopback: LoopbackTarget,
    request_timeout: Duration,
) -> ClientBuilder {
    let connect_timeout = DEFAULT_CONNECT_TIMEOUT.min(request_timeout);
    configure_client_builder(loopback, connect_timeout, request_timeout, Policy::none())
}

pub(crate) fn finalize_client(builder: ClientBuilder) -> Result<Client, String> {
    builder.build().map_err(|err| err.to_string())
}

pub(crate) fn require_client(client: &Result<Client, String>) -> Result<&Client, ToolError> {
    client
        .as_ref()
        .map_err(|err| ToolError::ExecutionFailed(format!("HTTP client setup failed: {err}")))
}

pub(crate) fn build_api_client(
    base_url: &str,
    request_timeout: Duration,
) -> Result<Client, String> {
    let loopback = validate_endpoint_url(base_url, false)?.loopback;
    finalize_client(configure_api_client_builder(loopback, request_timeout))
}

pub(crate) fn filter_public_addrs(addrs: Vec<SocketAddr>) -> std::io::Result<Vec<SocketAddr>> {
    if addrs.is_empty() || addrs.iter().any(|addr| is_non_public_ip(addr.ip())) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "image download target resolved to non-public address",
        ));
    }
    Ok(addrs)
}

pub(crate) struct PublicOnlyDnsResolver;

impl reqwest::dns::Resolve for PublicOnlyDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|err| Box::new(err) as Box<dyn std::error::Error + Send + Sync>)?
                .collect();
            let allowed = filter_public_addrs(addrs)
                .map_err(|err| Box::new(err) as Box<dyn std::error::Error + Send + Sync>)?;
            Ok(Box::new(allowed.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

pub(crate) fn check_image_redirect_target(
    hops: usize,
    origin_is_loopback: bool,
    target: &str,
) -> Result<(), String> {
    if hops > MAX_IMAGE_DOWNLOAD_REDIRECTS {
        return Err("too many image download redirects".to_string());
    }
    let validated = validate_endpoint_url(target, true)?;
    if !origin_is_loopback
        && (validated.loopback.is_loopback || url_has_non_public_ip(&validated.url))
    {
        return Err("redirect from public image URL to non-public address blocked".to_string());
    }
    Ok(())
}

fn image_download_redirect_policy(origin_is_loopback: bool) -> Policy {
    Policy::custom(move |attempt| {
        match check_image_redirect_target(
            attempt.previous().len(),
            origin_is_loopback,
            attempt.url().as_str(),
        ) {
            Ok(()) => attempt.follow(),
            Err(reason) => attempt.error(reason),
        }
    })
}

pub(crate) fn build_image_download_client(
    endpoint: &ValidatedEndpoint,
    request_timeout: Duration,
) -> Result<Client, String> {
    let policy = image_download_redirect_policy(endpoint.loopback.is_loopback);
    let connect_timeout = DEFAULT_CONNECT_TIMEOUT.min(request_timeout);
    let mut builder =
        configure_client_builder(endpoint.loopback, connect_timeout, request_timeout, policy);
    if !endpoint.loopback.is_loopback {
        builder = builder.dns_resolver(Arc::new(PublicOnlyDnsResolver));
    }
    finalize_client(builder)
}

fn oversize_error(prefix: &str, limit: usize) -> String {
    format!("{prefix}: response body exceeded {limit}-byte limit")
}

pub(crate) async fn read_bounded_bytes(
    mut response: Response,
    max_bytes: usize,
    err_prefix: &str,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|declared| declared > max_bytes as u64)
    {
        return Err(oversize_error(err_prefix, max_bytes));
    }
    let mut collected = Vec::new();
    while let Some(part) = response
        .chunk()
        .await
        .map_err(|err| format!("{err_prefix}: {}", err.without_url()))?
    {
        let headroom = max_bytes.saturating_sub(collected.len());
        if part.len() > headroom {
            return Err(oversize_error(err_prefix, max_bytes));
        }
        collected.extend_from_slice(&part);
    }
    Ok(collected)
}

pub(crate) enum BoundedHttpBody {
    Success(Vec<u8>),
    HttpError { status: StatusCode, body: String },
}

pub(crate) async fn read_bounded_status_body(
    response: Response,
    max_ok_bytes: usize,
    max_err_bytes: usize,
    read_err_prefix: &str,
) -> Result<BoundedHttpBody, String> {
    let status = response.status();
    if !status.is_success() {
        let body = read_bounded_error_body(response, max_err_bytes).await;
        return Ok(BoundedHttpBody::HttpError { status, body });
    }
    let body = read_bounded_bytes(response, max_ok_bytes, read_err_prefix).await?;
    Ok(BoundedHttpBody::Success(body))
}

pub(crate) async fn read_bounded_error_body(mut response: Response, max_bytes: usize) -> String {
    let mut collected = Vec::new();
    let mut clipped = false;
    while let Ok(Some(part)) = response.chunk().await {
        let headroom = max_bytes.saturating_sub(collected.len());
        if part.len() > headroom {
            collected.extend_from_slice(&part[..headroom]);
            clipped = true;
            break;
        }
        collected.extend_from_slice(&part);
    }
    let mut rendered = String::from_utf8_lossy(&collected).into_owned();
    if clipped {
        rendered.push_str("...[truncated]");
    }
    rendered
}

pub(crate) fn validated_cloud_base_url(
    provider: &str,
    base_url: &str,
) -> Result<ValidatedEndpoint, ToolError> {
    validate_endpoint_url(base_url, false)
        .map_err(|err| ToolError::ExecutionFailed(format!("{provider} API URL blocked: {err}")))
}

pub(crate) fn cloud_close_client(
    client: &Client,
    validated: &ValidatedEndpoint,
    attempt_timeout: Duration,
) -> Result<Client, String> {
    if validated.loopback.is_loopback {
        finalize_client(configure_api_client_builder(
            validated.loopback,
            attempt_timeout,
        ))
    } else {
        Ok(client.clone())
    }
}

pub(crate) async fn read_cloud_session_json(
    response: Response,
    provider: &str,
) -> Result<Result<Value, (StatusCode, String)>, ToolError> {
    let read_prefix = format!("Failed to read {provider} response");
    match read_bounded_status_body(
        response,
        MAX_JSON_RESPONSE_BYTES,
        MAX_ERROR_BODY_BYTES,
        &read_prefix,
    )
    .await
    {
        Err(err) => Err(ToolError::ExecutionFailed(err)),
        Ok(BoundedHttpBody::HttpError { status, body }) => Ok(Err((status, body))),
        Ok(BoundedHttpBody::Success(bytes)) => {
            let data = serde_json::from_slice(&bytes).map_err(|err| {
                ToolError::ExecutionFailed(format!("Failed to parse {provider} response: {err}"))
            })?;
            Ok(Ok(data))
        }
    }
}

pub(crate) fn extract_cloud_session_ids(
    data: &Value,
    missing_id: &str,
    missing_url: &str,
    allow_cdp_url: bool,
) -> Result<(String, String), ToolError> {
    let bb_session_id = data
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::ExecutionFailed(missing_id.into()))?
        .to_string();
    let url_value = if allow_cdp_url {
        data.get("cdpUrl").or_else(|| data.get("connectUrl"))
    } else {
        data.get("connectUrl")
    };
    let cdp_url = url_value
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::ExecutionFailed(missing_url.into()))?
        .to_string();
    Ok((bb_session_id, cdp_url))
}

pub(crate) fn cloud_session_name(task_id: &str) -> String {
    let suffix = Uuid::new_v4().simple().to_string();
    format!("hermes_{task_id}_{}", &suffix[..8])
}
