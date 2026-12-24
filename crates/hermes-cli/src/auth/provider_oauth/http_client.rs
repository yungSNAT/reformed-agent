const OAUTH_DEFAULT_TIMEOUT_SECS: f64 = 15.0;
const OAUTH_MIN_TIMEOUT_SECS: f64 = 1.0;
const OAUTH_MAX_TIMEOUT_SECS: f64 = 120.0;
const OAUTH_MAX_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const OAUTH_MAX_RESPONSE_BYTES: usize = 64 * 1024;

fn trimmed_non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn json_trimmed_str(object: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    trimmed_non_empty(object.get(key).and_then(Value::as_str))
}

fn env_or_else<F>(name: &str, fallback: F) -> String
where
    F: FnOnce() -> String,
{
    std::env::var(name)
        .ok()
        .and_then(|v| trimmed_non_empty(Some(&v)))
        .unwrap_or_else(fallback)
}

fn is_canonical_loopback_host(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "[::1]" | "localhost")
}

fn is_allowed_oauth_scheme_and_host(url: &reqwest::Url) -> bool {
    match url.scheme() {
        "https" => true,
        "http" => url.host_str().is_some_and(is_canonical_loopback_host),
        _ => false,
    }
}

fn oauth_authority_has_userinfo(after_scheme: &str) -> bool {
    let authority_end = after_scheme.find(['/', '?']).unwrap_or(after_scheme.len());
    after_scheme[..authority_end].contains('@')
}

fn validate_oauth_endpoint_url(raw: &str) -> Result<reqwest::Url, AgentError> {
    if raw.bytes().any(|b| b.is_ascii_control() || b == b'\\') {
        return Err(AgentError::AuthFailed(
            "OAuth endpoint URL contains forbidden control characters or backslashes".into(),
        ));
    }
    let trimmed = raw.trim();
    let Some((scheme, after_scheme)) = trimmed.split_once("://") else {
        return Err(AgentError::AuthFailed(
            "invalid OAuth endpoint URL: missing '://' separator".into(),
        ));
    };
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return Err(AgentError::AuthFailed(
            "OAuth endpoint URL must use https or loopback http (127.0.0.1, [::1], localhost)"
                .into(),
        ));
    }
    if after_scheme.starts_with('/') {
        return Err(AgentError::AuthFailed(
            "invalid OAuth endpoint URL: unexpected leading slash after '://'".into(),
        ));
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|e| AgentError::AuthFailed(format!("invalid OAuth endpoint URL: {e}")))?;
    if url.fragment().is_some() {
        return Err(AgentError::AuthFailed(
            "OAuth endpoint URL must not include a #fragment".into(),
        ));
    }
    if !is_allowed_oauth_scheme_and_host(&url) {
        return Err(AgentError::AuthFailed(
            "OAuth endpoint URL must use https or loopback http (127.0.0.1, [::1], localhost)"
                .into(),
        ));
    }
    if oauth_authority_has_userinfo(after_scheme) {
        return Err(AgentError::AuthFailed(
            "OAuth endpoint URL must not include embedded credentials".into(),
        ));
    }
    Ok(url)
}

fn oauth_request_timeouts(timeout_secs: f64) -> (Duration, Duration) {
    let clamped = if timeout_secs.is_finite() {
        timeout_secs.clamp(OAUTH_MIN_TIMEOUT_SECS, OAUTH_MAX_TIMEOUT_SECS)
    } else {
        OAUTH_DEFAULT_TIMEOUT_SECS
    };
    let total = Duration::from_secs_f64(clamped);
    let connect = total.min(OAUTH_MAX_CONNECT_TIMEOUT);
    (connect, total)
}

fn oauth_client_build_error(err: reqwest::Error) -> AgentError {
    AgentError::Io(format!("build OAuth HTTP client: {err}"))
}

fn build_oauth_http_client(
    url: &reqwest::Url,
    timeout_secs: f64,
) -> Result<reqwest::Client, AgentError> {
    let (connect_timeout, total_timeout) = oauth_request_timeouts(timeout_secs);
    let mut builder = reqwest::Client::builder()
        .user_agent(format!("reformed-agent/{}", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(total_timeout);
    if url.scheme() == "http" {
        let port = url.port_or_known_default().unwrap_or(80);
        let addrs = [
            std::net::SocketAddr::from(([127u8, 0, 0, 1], port)),
            std::net::SocketAddr::from(([0u16, 0, 0, 0, 0, 0, 0, 1], port)),
        ];
        builder = builder.no_proxy().resolve_to_addrs("localhost", &addrs);
    }
    builder.build().map_err(oauth_client_build_error)
}

fn wrap_oauth_error(operation: &str, err: AgentError) -> AgentError {
    match err {
        AgentError::AuthFailed(detail) => AgentError::AuthFailed(format!("{operation}: {detail}")),
        AgentError::Io(detail) => AgentError::Io(format!("{operation}: {detail}")),
        other => other,
    }
}

fn prepare_oauth_http_client(
    raw_url: &str,
    timeout_secs: f64,
) -> Result<(reqwest::Url, reqwest::Client), AgentError> {
    let url = validate_oauth_endpoint_url(raw_url)?;
    let client = build_oauth_http_client(&url, timeout_secs)?;
    Ok((url, client))
}

fn prepare_endpoint_http_client_for(
    raw_url: &str,
    timeout_secs: f64,
    operation: &str,
) -> Result<(reqwest::Url, reqwest::Client), AgentError> {
    prepare_oauth_http_client(raw_url, timeout_secs).map_err(|err| wrap_oauth_error(operation, err))
}

async fn read_oauth_response_text(
    response: reqwest::Response,
    label: &str,
) -> Result<String, AgentError> {
    read_oauth_response_text_bounded(response, label, OAUTH_MAX_RESPONSE_BYTES).await
}

async fn read_oauth_response_text_bounded(
    mut response: reqwest::Response,
    label: &str,
    max_bytes: usize,
) -> Result<String, AgentError> {
    let status = response.status();
    if status.is_redirection() {
        return Err(AgentError::AuthFailed(format!(
            "{label} rejected HTTP redirect ({status})"
        )));
    }
    if response
        .content_length()
        .is_some_and(|len| !usize::try_from(len).is_ok_and(|n| n <= max_bytes))
    {
        return Err(AgentError::AuthFailed(format!(
            "{label} response exceeds {max_bytes} byte limit"
        )));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        AgentError::AuthFailed(format!("{label} response read failed: {}", e.without_url()))
    })? {
        let next = bytes.len().saturating_add(chunk.len());
        if next > max_bytes {
            return Err(AgentError::AuthFailed(format!(
                "{label} response exceeds {max_bytes} byte limit"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes)
        .map_err(|e| AgentError::AuthFailed(format!("{label} response is not valid UTF-8: {e}")))
}

fn check_oauth_success_status(
    status: reqwest::StatusCode,
    body: String,
    error_prefix: &str,
) -> Result<String, AgentError> {
    if !status.is_success() {
        let detail = extract_error_message(&body).unwrap_or(body);
        return Err(AgentError::AuthFailed(format!(
            "{error_prefix} ({status}): {detail}"
        )));
    }
    Ok(body)
}

async fn read_oauth_checked_body(
    response: reqwest::Response,
    read_label: &str,
    status_prefix: &str,
) -> Result<String, AgentError> {
    let status = response.status();
    let body = read_oauth_response_text(response, read_label).await?;
    check_oauth_success_status(status, body, status_prefix)
}

#[cfg(test)]
#[path = "http_client_tests.rs"]
mod oauth_http_client_tests;
