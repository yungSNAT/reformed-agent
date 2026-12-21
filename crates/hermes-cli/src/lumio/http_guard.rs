//! Secret redaction and hardened blocking HTTP helpers for Lumio OAuth.

use std::io::Read;
use std::time::Duration;

use reqwest::blocking::{Client, ClientBuilder, Response};
use reqwest::redirect::Policy;

pub(crate) use crate::http_guard::validate_base_url;
use crate::http_guard::{loopback_addrs, ValidatedBaseUrl, CONNECT_TIMEOUT};

pub(crate) const LUMIO_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const LUMIO_USERINFO_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const LUMIO_MAX_RESPONSE_BYTES: usize = 256 * 1024;

fn find_ascii_case_insensitive(haystack: &str, needle: &str) -> Option<usize> {
    let needle_bytes = needle.as_bytes();
    haystack
        .as_bytes()
        .windows(needle_bytes.len())
        .position(|window| window.eq_ignore_ascii_case(needle_bytes))
}

fn redact_bearer_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = find_ascii_case_insensitive(rest, "bearer ") {
        let token_start = pos + "bearer ".len();
        out.push_str(&rest[..token_start]);
        let after = &rest[token_start..];
        let token_end = after
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';'))
            .unwrap_or(after.len());
        if token_end > 0 {
            out.push_str("[REDACTED]");
        }
        rest = &after[token_end..];
    }
    out.push_str(rest);
    out
}

#[must_use]
pub(crate) fn redact_secrets(text: &str, secrets: &[&str]) -> String {
    let mut out = redact_bearer_tokens(text);
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
}

#[must_use]
pub(crate) fn redact_reqwest_error(err: reqwest::Error, secrets: &[&str]) -> String {
    let detail = if err.is_timeout() {
        "request timed out".to_string()
    } else {
        err.without_url().to_string()
    };
    redact_secrets(&detail, secrets)
}

pub(crate) fn finalize_blocking_client(builder: ClientBuilder) -> Result<Client, String> {
    builder
        .build()
        .map_err(|_| "Failed to initialize HTTP client".to_string())
}

pub(crate) fn build_blocking_client(
    validated: &ValidatedBaseUrl,
    timeout: Duration,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .referer(false);
    if validated.is_loopback() {
        let addrs = loopback_addrs(validated.port());
        builder = builder.no_proxy().resolve_to_addrs("localhost", &addrs);
    }
    finalize_blocking_client(builder)
}

pub(crate) fn ensure_blocking_success(resp: Response) -> Result<Response, String> {
    let status = resp.status();
    if status.is_redirection() {
        return Err(format!("Redirect rejected (HTTP {})", status.as_u16()));
    }
    if !status.is_success() {
        return Err(format!("HTTP {status}"));
    }
    Ok(resp)
}

pub(crate) fn read_bounded_reader<R: Read>(
    reader: R,
    content_length: Option<u64>,
    max_bytes: usize,
    secrets: &[&str],
) -> Result<Vec<u8>, String> {
    let limit = max_bytes as u64;
    if content_length.is_some_and(|len| len > limit) {
        return Err(format!("Response exceeded size limit of {max_bytes} bytes"));
    }
    let mut buf = Vec::new();
    let mut limited = reader.take(limit.saturating_add(1));
    limited
        .read_to_end(&mut buf)
        .map_err(|err| redact_secrets(&format!("Failed to read response: {err}"), secrets))?;
    if buf.len() > max_bytes {
        return Err(format!("Response exceeded size limit of {max_bytes} bytes"));
    }
    Ok(buf)
}

pub(crate) fn read_blocking_bounded_body(
    resp: Response,
    max_bytes: usize,
    secrets: &[&str],
) -> Result<Vec<u8>, String> {
    let content_length = resp.content_length();
    read_bounded_reader(resp, content_length, max_bytes, secrets)
}
