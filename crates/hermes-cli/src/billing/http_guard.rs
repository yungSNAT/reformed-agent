//! Hardened async HTTP client and bounded response decoding for Nous billing.

use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Response};
use serde_json::{json, Value};

use crate::lumio::http_guard::{
    loopback_addrs, validate_base_url, ValidatedBaseUrl, CONNECT_TIMEOUT,
};

use super::{BillingError, DEFAULT_TIMEOUT_SECONDS};

pub(super) const BILLING_MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BoundedReadError {
    TooLarge,
    Transport,
}

pub(super) fn validate_portal_base_url(raw: &str) -> Result<ValidatedBaseUrl, BillingError> {
    validate_base_url(raw, "Nous Portal").map_err(|_| {
        BillingError::invalid_request(
            "Nous Portal needs a valid base URL using HTTPS or loopback HTTP without credentials, a query or a fragment.",
            "invalid_portal_base_url",
        )
    })
}

pub(super) fn finalize_billing_client(builder: ClientBuilder) -> Result<Client, BillingError> {
    builder
        .build()
        .map_err(|_| BillingError::network("Could not initialize Nous Portal HTTP client."))
}

pub(super) fn build_billing_client(validated: &ValidatedBaseUrl) -> Result<Client, BillingError> {
    let mut builder = Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(Duration::from_secs_f64(DEFAULT_TIMEOUT_SECONDS))
        .redirect(Policy::none())
        .referer(false)
        .user_agent(format!("reformed-agent/{}", env!("CARGO_PKG_VERSION")));
    if validated.is_loopback() {
        let addrs = loopback_addrs(validated.port());
        builder = builder.no_proxy().resolve_to_addrs("localhost", &addrs);
    }
    finalize_billing_client(builder)
}

pub(super) async fn read_bounded_response_bytes(
    mut response: Response,
    max_bytes: usize,
) -> Result<Vec<u8>, BoundedReadError> {
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(BoundedReadError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| BoundedReadError::Transport)?
    {
        if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
            return Err(BoundedReadError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(super) fn parse_lenient_json(bytes: &[u8]) -> Value {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return json!({});
    }
    serde_json::from_slice::<Value>(bytes).unwrap_or_else(|_| json!({}))
}
