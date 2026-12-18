//! Hardened HTTP client setup, URL validation, auth redaction, and bounded
//! response streaming for the Daytona terminal backend.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use reqwest::header::HeaderValue;
use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Response, StatusCode, Url};

use hermes_core::AgentError;

pub(super) const CLOUD_TOOLBOX_URL: &str = "https://proxy.app.daytona.io/toolbox";
pub(super) const CLOUD_API_URL: &str = "https://app.daytona.io/api";

pub(super) const DAYTONA_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const EXECUTE_JSON_FLOOR_BYTES: usize = 64 * 1024;
pub(super) const EXECUTE_JSON_OVERHEAD_BYTES: usize = 64 * 1024;
pub(super) const MAX_DAYTONA_DOWNLOAD_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MAX_DAYTONA_ERROR_BYTES: usize = 64 * 1024;

const TOOLBOX_POLICY_ERROR: &str = "Daytona Toolbox URL must be HTTPS, or canonical loopback HTTP, without user information, query or fragment";

const LOOPBACK_SOCKET_ADDRS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
];

pub(super) struct ValidatedToolbox {
    pub(super) base_url: Url,
    pub(super) is_loopback: bool,
}

pub(super) fn execute_response_limit(max_output_size: usize) -> usize {
    max_output_size
        .max(EXECUTE_JSON_FLOOR_BYTES)
        .saturating_add(EXECUTE_JSON_OVERHEAD_BYTES)
}

fn validate_sandbox_id(id: Option<&str>) -> Result<&str, AgentError> {
    id.map(str::trim)
        .filter(|candidate| {
            !candidate.is_empty()
                && candidate
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
        .ok_or_else(|| AgentError::Config("DAYTONA_SANDBOX_ID must be a sandbox ID".into()))
}

fn has_forbidden_raw_chars(raw: &str, trimmed: &str) -> bool {
    trimmed.is_empty()
        || raw.chars().any(char::is_control)
        || trimmed.chars().any(|ch| ch.is_whitespace() || ch == '\\')
}

fn parse_decimal_port(raw_port: &str) -> bool {
    !raw_port.is_empty()
        && !raw_port.starts_with('0')
        && raw_port.bytes().all(|byte| byte.is_ascii_digit())
        && raw_port.parse::<u16>().is_ok()
}

fn parse_bracketed_authority(bracketed: &str) -> Option<&str> {
    let (inner, suffix) = bracketed.split_once(']')?;
    if inner.is_empty() || inner.contains(['[', ']']) {
        return None;
    }
    if suffix.is_empty() {
        return Some(inner);
    }
    let port = suffix.strip_prefix(':')?;
    parse_decimal_port(port).then_some(inner)
}

fn parse_unbracketed_authority(authority: &str) -> Option<&str> {
    if authority.contains(['[', ']']) {
        return None;
    }
    let Some((host, port)) = authority.split_once(':') else {
        return Some(authority);
    };
    (!host.is_empty() && parse_decimal_port(port)).then_some(host)
}

fn extract_raw_host(authority: &str) -> Option<(&str, bool)> {
    if authority.is_empty() || authority.contains(['@', '%']) {
        return None;
    }
    if let Some(bracketed) = authority.strip_prefix('[') {
        return parse_bracketed_authority(bracketed).map(|host| (host, true));
    }
    parse_unbracketed_authority(authority).map(|host| (host, false))
}

fn is_canonical_ipv4_octet(segment: &str) -> bool {
    !segment.is_empty()
        && !(segment.len() > 1 && segment.starts_with('0'))
        && segment.bytes().all(|byte| byte.is_ascii_digit())
        && segment.parse::<u8>().is_ok()
}

fn is_canonical_ipv4_loopback(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4 && parts[0] == "127" && parts.into_iter().all(is_canonical_ipv4_octet)
}

fn is_canonical_raw_loopback(raw_host: &str, bracketed_v6: bool) -> bool {
    if bracketed_v6 {
        raw_host == "::1"
    } else {
        raw_host.eq_ignore_ascii_case("localhost") || is_canonical_ipv4_loopback(raw_host)
    }
}

fn parsed_host_targets_loopback(host: &str) -> bool {
    let normalized = host.trim_end_matches('.');
    if normalized.eq_ignore_ascii_case("localhost")
        || normalized
            .rsplit_once('.')
            .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("localhost"))
    {
        return true;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    match bare.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => v6.is_loopback() || v6.to_ipv4().is_some_and(|v4| v4.is_loopback()),
        Err(_) => false,
    }
}

fn is_dot_path_segment(segment: &str) -> bool {
    matches!(
        segment.to_ascii_lowercase().as_str(),
        "." | ".." | "%2e" | ".%2e" | "%2e." | "%2e%2e"
    )
}

fn parse_raw_scheme(trimmed: &str) -> Result<(bool, &str), AgentError> {
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(AgentError::Config("Invalid Daytona Toolbox URL".into()));
    };
    if rest.starts_with('/') {
        return Err(AgentError::Config("Invalid Daytona Toolbox URL".into()));
    }
    if scheme.eq_ignore_ascii_case("https") {
        Ok((true, rest))
    } else if scheme.eq_ignore_ascii_case("http") {
        Ok((false, rest))
    } else {
        Err(AgentError::Config(TOOLBOX_POLICY_ERROR.into()))
    }
}

fn parse_raw_toolbox(raw: &str) -> Result<(bool, &str, bool), AgentError> {
    let trimmed = raw.trim();
    if has_forbidden_raw_chars(raw, trimmed) {
        return Err(AgentError::Config("Invalid Daytona Toolbox URL".into()));
    }
    let (is_https, rest) = parse_raw_scheme(trimmed)?;
    let split_at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split_at);
    let Some((raw_host, bracketed_v6)) = extract_raw_host(authority) else {
        return Err(AgentError::Config(TOOLBOX_POLICY_ERROR.into()));
    };
    let raw_path = tail.split_once(['?', '#']).map_or(tail, |(path, _)| path);
    if raw_path.contains("//") || raw_path.split('/').any(is_dot_path_segment) {
        return Err(AgentError::Config(
            "Invalid Daytona Toolbox URL path".into(),
        ));
    }
    Ok((is_https, raw_host, bracketed_v6))
}

fn has_disallowed_url_parts(url: &Url) -> bool {
    url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
}

pub(super) fn validate_parsed_components(
    url: &Url,
    is_https: bool,
    canonical_loopback: bool,
) -> Result<(), AgentError> {
    let parsed_loopback = url.host_str().is_some_and(parsed_host_targets_loopback);
    if has_disallowed_url_parts(url)
        || (parsed_loopback && !canonical_loopback)
        || (!is_https && !canonical_loopback)
    {
        return Err(AgentError::Config(TOOLBOX_POLICY_ERROR.into()));
    }
    Ok(())
}

pub(super) fn append_path_segments(url: &mut Url, segments: &[&str]) -> Result<(), AgentError> {
    url.path_segments_mut()
        .map_err(|()| AgentError::Config("Invalid Daytona Toolbox URL path".into()))?
        .pop_if_empty()
        .extend(segments.iter().copied());
    Ok(())
}

pub(super) fn validate_sandbox_toolbox(
    toolbox: &str,
    id: Option<&str>,
) -> Result<ValidatedToolbox, AgentError> {
    let sandbox_id = validate_sandbox_id(id)?;
    let (is_https, raw_host, bracketed_v6) = parse_raw_toolbox(toolbox)?;
    let mut url = Url::parse(toolbox.trim())
        .map_err(|_| AgentError::Config("Invalid Daytona Toolbox URL".into()))?;
    let canonical_loopback = is_canonical_raw_loopback(raw_host, bracketed_v6);
    validate_parsed_components(&url, is_https, canonical_loopback)?;
    append_path_segments(&mut url, &[sandbox_id])?;
    Ok(ValidatedToolbox {
        base_url: url,
        is_loopback: canonical_loopback,
    })
}

pub(super) fn resolve_toolbox_target(
    toolbox_url: Option<&str>,
    sandbox_id: Option<&str>,
    api_url: Option<&str>,
) -> Result<ValidatedToolbox, AgentError> {
    let custom_control_plane = toolbox_url.is_none()
        && api_url.is_some_and(|value| {
            let normalized = value.trim().trim_end_matches('/');
            !normalized.is_empty() && normalized != CLOUD_API_URL
        });
    if custom_control_plane {
        return Err(AgentError::Config(
            "Set DAYTONA_TOOLBOX_URL for a custom Daytona control plane".into(),
        ));
    }
    validate_sandbox_toolbox(toolbox_url.unwrap_or(CLOUD_TOOLBOX_URL), sandbox_id)
}

pub(super) fn build_bearer_header(api_key: Option<&str>) -> Result<HeaderValue, AgentError> {
    let raw = api_key.ok_or_else(|| AgentError::Config("DAYTONA_API_KEY is required".into()))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AgentError::Config("DAYTONA_API_KEY is required".into()));
    }
    let mut header = HeaderValue::from_str(&format!("Bearer {trimmed}")).map_err(|_| {
        AgentError::Config("DAYTONA_API_KEY contains invalid header characters".into())
    })?;
    if !raw.is_ascii() || raw.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(AgentError::Config(
            "DAYTONA_API_KEY contains invalid header characters".into(),
        ));
    }
    header.set_sensitive(true);
    Ok(header)
}

pub(super) fn build_client_from_builder(builder: ClientBuilder) -> Result<Client, AgentError> {
    builder.build().map_err(|error| {
        let sanitized = error.without_url();
        AgentError::Io(format!(
            "Failed to initialise Daytona HTTP client: {sanitized}"
        ))
    })
}

pub(super) fn build_daytona_client(is_loopback: bool) -> Result<Client, AgentError> {
    let mut builder = Client::builder()
        .connect_timeout(DAYTONA_CONNECT_TIMEOUT)
        .redirect(Policy::none())
        .referer(false);
    if is_loopback {
        builder = builder
            .no_proxy()
            .resolve_to_addrs("localhost", &LOOPBACK_SOCKET_ADDRS);
    }
    build_client_from_builder(builder)
}

fn is_sensitive_header_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization" | "proxy-authorization" | "x-api-key" | "api-key"
    )
}

fn redact_bearer_tokens(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    while let Some(offset) = lower[cursor..].find("bearer ") {
        let token_start = cursor + offset + "bearer ".len();
        out.push_str(&line[cursor..token_start]);
        let token_end = line[token_start..]
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | '}' | ';' | ')'))
            .map_or(line.len(), |end| token_start + end);
        out.push_str("[REDACTED]");
        cursor = token_end;
    }
    out.push_str(&line[cursor..]);
    out
}

pub(super) fn redact_auth_material(text: &str) -> String {
    text.split('\n')
        .map(|line| match line.split_once(':') {
            Some((name, _)) if is_sensitive_header_name(name) => format!("{name}: [REDACTED]"),
            _ => redact_bearer_tokens(line),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn classify_request_error(operation: &str, error: reqwest::Error) -> AgentError {
    let sanitized = error.without_url();
    if sanitized.is_timeout() {
        tracing::debug!(operation, error = %sanitized, "Daytona request timed out");
        AgentError::Timeout(format!("Daytona {operation} timed out"))
    } else {
        tracing::debug!(operation, error = %sanitized, "Daytona request failed");
        AgentError::Io(format!("Daytona {operation} request failed"))
    }
}

fn size_limit_error(operation: &str, max_bytes: usize) -> AgentError {
    AgentError::Io(format!(
        "Daytona {operation} exceeded {max_bytes} byte limit"
    ))
}

fn append_within_cap(buf: &mut Vec<u8>, chunk: &[u8], max_bytes: usize) -> bool {
    let remaining = max_bytes.saturating_sub(buf.len());
    if chunk.len() > remaining {
        buf.extend_from_slice(&chunk[..remaining]);
        return false;
    }
    buf.extend_from_slice(chunk);
    true
}

pub(super) async fn read_bounded_bytes(
    mut response: Response,
    max_bytes: usize,
    operation: &str,
) -> Result<Vec<u8>, AgentError> {
    if response
        .content_length()
        .is_some_and(|declared| declared > max_bytes as u64)
    {
        return Err(size_limit_error(operation, max_bytes));
    }
    let mut payload = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| classify_request_error(operation, error))?
    {
        if !append_within_cap(&mut payload, &chunk, max_bytes) {
            return Err(size_limit_error(operation, max_bytes));
        }
    }
    Ok(payload)
}

pub(super) async fn read_bounded_error_body(mut response: Response, max_bytes: usize) -> String {
    if response
        .content_length()
        .is_some_and(|declared| declared > max_bytes as u64)
    {
        return format!("[error body exceeded {max_bytes} bytes]");
    }
    let mut snippet = Vec::new();
    let mut truncated = false;
    while let Ok(Some(chunk)) = response.chunk().await {
        if !append_within_cap(&mut snippet, &chunk, max_bytes) {
            truncated = true;
            break;
        }
    }
    let redacted = redact_auth_material(&String::from_utf8_lossy(&snippet));
    if truncated {
        format!("{redacted}...[truncated]")
    } else {
        redacted
    }
}

pub(super) async fn checked_response(
    response: Response,
    operation: &str,
) -> Result<Response, AgentError> {
    let status = response.status();
    if status == StatusCode::REQUEST_TIMEOUT {
        return Err(AgentError::Timeout(format!(
            "Daytona {operation} timed out"
        )));
    }
    if !status.is_success() {
        let snippet = read_bounded_error_body(response, MAX_DAYTONA_ERROR_BYTES).await;
        tracing::debug!(operation, status = %status, detail = %snippet, "Daytona request returned error status");
        return Err(AgentError::Io(format!(
            "Daytona {operation} returned {status}"
        )));
    }
    Ok(response)
}
