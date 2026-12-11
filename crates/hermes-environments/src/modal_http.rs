//! Shared HTTP client, configured-endpoint validation, and timeout helpers for
//! the Modal terminal backends.

use std::net::IpAddr;
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, Method, RequestBuilder, Response, Url};
use serde::de::DeserializeOwned;

use hermes_core::AgentError;

pub(crate) const MODAL_API_ROOT: &str = "https://api.modal.com";
const TIMEOUT_BUFFER_SECS: u64 = 10;

pub(crate) struct ModalRequestSpec<'a> {
    pub(crate) method: Method,
    pub(crate) root: &'a str,
    pub(crate) segments: &'a [&'a str],
    pub(crate) query: &'a [(&'a str, &'a str)],
    pub(crate) bearer: Option<&'a str>,
    pub(crate) timeout: Duration,
}

pub(crate) fn build_modal_http_client() -> Client {
    Client::builder()
        .redirect(Policy::none())
        .build()
        .expect("initialise Modal HTTP client")
}

pub(crate) fn request_timeout(base_secs: u64) -> Duration {
    Duration::from_secs(base_secs.saturating_add(TIMEOUT_BUFFER_SECS))
}

fn is_loopback_host(url: &Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    })
}

pub(crate) fn validate_configured_endpoint(url: &Url) -> Result<(), AgentError> {
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && is_loopback_host(url));
    if !scheme_ok || !url.username().is_empty() || url.password().is_some() {
        return Err(AgentError::Config(
            "Modal endpoint URL must be HTTPS or loopback HTTP without user information".into(),
        ));
    }
    Ok(())
}

fn authority_has_at(raw: &str) -> bool {
    raw.split_once("://")
        .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
        .is_some_and(|authority| authority.contains('@'))
}

pub(crate) fn validate_root_url(raw: &str) -> Result<Url, AgentError> {
    let trimmed = raw.trim();
    let url =
        Url::parse(trimmed).map_err(|_| AgentError::Config("Invalid Modal endpoint URL".into()))?;
    if authority_has_at(trimmed) {
        return Err(AgentError::Config(
            "Modal endpoint URL must not include user information".into(),
        ));
    }
    validate_configured_endpoint(&url)?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err(AgentError::Config(
            "Modal endpoint root URL must not include a query or fragment".into(),
        ));
    }
    Ok(url)
}

pub(crate) fn validate_final_url(root: &Url, final_url: &Url) -> Result<(), AgentError> {
    validate_configured_endpoint(final_url)?;
    if final_url.origin() != root.origin() {
        return Err(AgentError::Config(
            "Modal request URL must stay on the configured endpoint origin".into(),
        ));
    }
    Ok(())
}

pub(crate) fn build_endpoint_url(
    root_raw: &str,
    segments: &[&str],
    query: &[(&str, &str)],
) -> Result<Url, AgentError> {
    let root = validate_root_url(root_raw)?;
    let mut url = root.clone();
    {
        let mut path = url
            .path_segments_mut()
            .expect("validated Modal endpoint URL");
        path.pop_if_empty();
        for segment in segments {
            if segment.is_empty()
                || matches!(*segment, "." | "..")
                || segment.contains(['/', '\\', '?', '#'])
            {
                return Err(AgentError::Config(
                    "Invalid Modal endpoint path segment".into(),
                ));
            }
            path.push(segment);
        }
    }
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query.iter().copied());
    }
    validate_final_url(&root, &url)?;
    Ok(url)
}

pub(crate) fn build_request(
    client: &Client,
    spec: &ModalRequestSpec<'_>,
) -> Result<RequestBuilder, AgentError> {
    let url = build_endpoint_url(spec.root, spec.segments, spec.query)?;
    let mut req = client
        .request(spec.method.clone(), url)
        .timeout(spec.timeout);
    if let Some(token) = spec.bearer {
        req = req.bearer_auth(token);
    }
    Ok(req)
}

fn map_http_error(operation: &str, err: reqwest::Error) -> AgentError {
    if err.is_timeout() {
        AgentError::Timeout(format!("{operation} timed out"))
    } else {
        AgentError::Io(format!("{operation} failed: {err}"))
    }
}

pub(crate) async fn send_request(
    req: RequestBuilder,
    operation: &str,
) -> Result<Response, AgentError> {
    req.send()
        .await
        .map_err(|err| map_http_error(operation, err))
}

pub(crate) async fn read_error_body(resp: Response, operation: &str) -> Result<String, AgentError> {
    resp.text()
        .await
        .map_err(|err| map_http_error(operation, err))
}

pub(crate) async fn parse_json<T: DeserializeOwned>(
    resp: Response,
    operation: &str,
) -> Result<T, AgentError> {
    resp.json()
        .await
        .map_err(|err| map_http_error(operation, err))
}

#[cfg(test)]
#[path = "modal_http_tests.rs"]
pub(crate) mod tests;
