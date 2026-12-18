//! Hardened HTTP discovery (`/json/version`) for Chrome DevTools Protocol endpoints.

use serde_json::Value;
use url::Url;

use super::http_guard::{
    self, BoundedHttpBody, DEFAULT_REQUEST_TIMEOUT, MAX_ERROR_BODY_BYTES, MAX_JSON_RESPONSE_BYTES,
};

enum DiscoveryEndpoint {
    DirectWs(String),
    HttpDiscovery {
        url: Url,
        origin: String,
        loopback: http_guard::LoopbackTarget,
    },
}

fn should_keep_direct_ws(url: &Url) -> bool {
    url.port().is_none() || url.path() != "/" || url.query().is_some()
}

fn normalize_discovery_url(raw: &str) -> Result<Option<Url>, String> {
    let mut discovery = Url::parse(raw).map_err(|err| format!("Invalid CDP URL: {err}"))?;
    match discovery.scheme() {
        "ws" | "wss" => {
            if should_keep_direct_ws(&discovery) {
                return Ok(None);
            }
            let target = if discovery.scheme() == "ws" {
                "http"
            } else {
                "https"
            };
            let _ = discovery.set_scheme(target);
        }
        "http" | "https" => {}
        _ => return Err("Unsupported CDP URL scheme".to_string()),
    }
    if !discovery.path().ends_with("/json/version") {
        let path = format!("{}/json/version", discovery.path().trim_end_matches('/'));
        discovery.set_path(&path);
    }
    Ok(Some(discovery))
}

fn prepare_discovery_endpoint(cdp_url: &str) -> Result<DiscoveryEndpoint, String> {
    if cdp_url.chars().any(char::is_control) {
        return Err("Invalid CDP URL: contains control characters".to_string());
    }
    let raw = cdp_url.trim();
    let Some(discovery) = normalize_discovery_url(raw)? else {
        return Ok(DiscoveryEndpoint::DirectWs(raw.to_string()));
    };
    let origin = discovery.origin().ascii_serialization();
    let loopback = http_guard::inspect_cdp_discovery_url(raw, &discovery)
        .map_err(|detail| format_discovery_failure(&origin, &detail))?;
    Ok(DiscoveryEndpoint::HttpDiscovery {
        url: discovery,
        origin,
        loopback,
    })
}

fn format_discovery_failure(origin: &str, detail: &str) -> String {
    format!("CDP discovery (/json/version) at {origin} failed: {detail}")
}

fn parse_ws_debugger_url(origin: &str, body: &[u8]) -> Result<String, String> {
    let payload: Value = serde_json::from_slice(body)
        .map_err(|err| format_discovery_failure(origin, &err.to_string()))?;
    match payload["webSocketDebuggerUrl"].as_str().map(str::trim) {
        Some(ws_url) if !ws_url.is_empty() => {
            tracing::info!("resolved CDP endpoint at {origin} to the browser WebSocket");
            Ok(ws_url.to_string())
        }
        _ => Err(format_discovery_failure(
            origin,
            "no webSocketDebuggerUrl in the response",
        )),
    }
}

pub(super) async fn resolve_cdp_ws_url(cdp_url: &str) -> Result<String, String> {
    resolve_cdp_ws_url_with_limits(cdp_url, MAX_JSON_RESPONSE_BYTES, MAX_ERROR_BODY_BYTES).await
}

pub(super) async fn resolve_cdp_ws_url_with_limits(
    cdp_url: &str,
    max_json_bytes: usize,
    max_err_bytes: usize,
) -> Result<String, String> {
    let (discovery, origin, loopback) = match prepare_discovery_endpoint(cdp_url)? {
        DiscoveryEndpoint::DirectWs(ws_url) => return Ok(ws_url),
        DiscoveryEndpoint::HttpDiscovery {
            url,
            origin,
            loopback,
        } => (url, origin, loopback),
    };
    let client = http_guard::finalize_infallible_client(http_guard::configure_api_client_builder(
        loopback,
        DEFAULT_REQUEST_TIMEOUT,
    ));
    let response = client
        .get(discovery)
        .send()
        .await
        .map_err(|err| format_discovery_failure(&origin, &err.without_url().to_string()))?;
    match http_guard::read_bounded_status_body(
        response,
        max_json_bytes,
        max_err_bytes,
        "response body",
    )
    .await
    .map_err(|err| format_discovery_failure(&origin, &err))?
    {
        BoundedHttpBody::HttpError { status, body } => {
            let trimmed = body.trim();
            let detail = if trimmed.is_empty() {
                format!("HTTP {status}")
            } else {
                format!(
                    "HTTP {status}: {}",
                    super::redact_browser_observation(trimmed)
                )
            };
            Err(format_discovery_failure(&origin, &detail))
        }
        BoundedHttpBody::Success(body) => parse_ws_debugger_url(&origin, &body),
    }
}
