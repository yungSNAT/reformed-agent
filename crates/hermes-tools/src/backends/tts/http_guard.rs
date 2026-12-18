//! HTTP URL, voice-segment, client, redaction, and bounded-body guards for TTS backends.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder, Response, Url};
use url::Host;

use hermes_core::ToolError;

pub(super) const TTS_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const TTS_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const TTS_MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub(super) const TTS_MAX_AUDIO_BYTES: usize = 32 * 1024 * 1024;

const LOOPBACK_ADDRS: [SocketAddr; 2] = [
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
    SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0),
];

#[derive(Debug, Clone, Copy)]
pub(super) struct TtsHttpLimits {
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub max_error_bytes: usize,
    pub max_audio_bytes: usize,
}

impl Default for TtsHttpLimits {
    fn default() -> Self {
        Self {
            connect_timeout: TTS_CONNECT_TIMEOUT,
            request_timeout: TTS_REQUEST_TIMEOUT,
            max_error_bytes: TTS_MAX_ERROR_BODY_BYTES,
            max_audio_bytes: TTS_MAX_AUDIO_BYTES,
        }
    }
}

fn is_canonical_loopback_raw_host(raw_host: &str) -> bool {
    raw_host == "127.0.0.1" || raw_host == "[::1]" || raw_host.eq_ignore_ascii_case("localhost")
}

fn is_any_loopback_host(host: Host<&str>) -> bool {
    match host {
        Host::Ipv4(v4) => v4.is_loopback(),
        Host::Ipv6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Host::Domain(domain) => {
            let bare = domain.trim_end_matches('.');
            bare.eq_ignore_ascii_case("localhost")
                || bare
                    .rsplit_once('.')
                    .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("localhost"))
        }
    }
}

fn extract_raw_host(authority: &str) -> Option<&str> {
    if authority.starts_with('[') {
        authority.find(']').map(|end| &authority[..=end])
    } else {
        let host = authority.split_once(':').map_or(authority, |(h, _)| h);
        (!host.is_empty()).then_some(host)
    }
}

fn validate_raw_url_chars(raw: &str, label: &str) -> Result<(), String> {
    if raw.is_empty()
        || raw
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err(format!(
            "invalid {label} URL: disallowed empty, control, whitespace, or backslash character"
        ));
    }
    if raw.contains('?') || raw.contains('#') {
        return Err(format!(
            "invalid {label} URL: query and fragment components are not allowed"
        ));
    }
    Ok(())
}

fn validate_raw_url_structure<'a>(raw: &'a str, label: &str) -> Result<&'a str, String> {
    validate_raw_url_chars(raw, label)?;
    let Some((scheme, after_scheme)) = raw.split_once("://") else {
        return Err(format!(
            "invalid {label} URL: must use https:// or canonical loopback http://"
        ));
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) {
        return Err(format!(
            "invalid {label} URL scheme '{scheme}': only https:// and loopback http:// are allowed"
        ));
    }
    let authority = after_scheme
        .split_once('/')
        .map_or(after_scheme, |(auth, _)| auth);
    if authority.is_empty() || authority.contains('@') || authority.contains('%') {
        return Err(format!(
            "invalid {label} URL: authority must not be empty or contain userinfo or percent-encoding"
        ));
    }
    extract_raw_host(authority)
        .ok_or_else(|| format!("invalid {label} URL: missing or malformed host"))
}

pub(super) fn validate_tts_base_url(raw: &str, label: &str) -> Result<(Url, bool), String> {
    let raw_host = validate_raw_url_structure(raw, label)?;
    let url = Url::parse(raw).map_err(|e| format!("invalid {label} URL: {e}"))?;
    let canonical_loopback = is_canonical_loopback_raw_host(raw_host);
    let parsed_loopback = url.host().is_some_and(is_any_loopback_host);
    if parsed_loopback && !canonical_loopback {
        return Err(format!(
            "invalid {label} URL: non-canonical loopback host is not allowed"
        ));
    }
    if url.scheme() == "http" && !canonical_loopback {
        return Err(format!(
            "invalid {label} URL: remote http:// is not allowed; use https:// or canonical loopback http://"
        ));
    }
    Ok((url, canonical_loopback))
}

pub(super) fn validate_tts_endpoint_url(
    raw: &str,
    service: &str,
) -> Result<(Url, bool), ToolError> {
    validate_tts_base_url(raw, service).map_err(|e| {
        ToolError::ExecutionFailed(format!("{service} API failed: builder error: {e}"))
    })
}

pub(super) fn validate_elevenlabs_voice(voice: &str) -> Result<&str, ToolError> {
    let invalid = voice.is_empty()
        || voice == "."
        || voice.contains("..")
        || voice.chars().any(|c| {
            matches!(c, '/' | '\\' | '?' | '#' | '%') || c.is_whitespace() || c.is_control()
        });
    if invalid {
        return Err(ToolError::InvalidParams(
            "Invalid ElevenLabs voice identifier: must be a single safe path segment".into(),
        ));
    }
    Ok(voice)
}

pub(super) fn format_elevenlabs_endpoint(base_url: &Url, safe_voice: &str) -> String {
    format!(
        "{}/text-to-speech/{safe_voice}",
        base_url.as_str().trim_end_matches('/')
    )
}

pub(super) fn build_tts_http_client_from_builder(builder: ClientBuilder) -> Result<Client, String> {
    builder
        .build()
        .map_err(|e| format!("Failed to build TTS HTTP client: {e}"))
}

pub(super) fn build_tts_http_client(
    is_loopback: bool,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(request_timeout)
        .redirect(Policy::none())
        .referer(false);
    if is_loopback {
        builder = builder
            .no_proxy()
            .resolve_to_addrs("localhost", &LOOPBACK_ADDRS);
    }
    build_tts_http_client_from_builder(builder)
}

fn is_token_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b',' | b';' | b'"' | b'\'' | b'}' | b']' | b')')
}

fn starts_with_ci(haystack: &str, needle: &str) -> bool {
    haystack
        .get(..needle.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(needle))
}

fn skip_ascii_hspace(bytes: &[u8], mut idx: usize) -> usize {
    while bytes.get(idx).is_some_and(|b| matches!(b, b' ' | b'\t')) {
        idx += 1;
    }
    idx
}

fn scan_token_end(bytes: &[u8], mut idx: usize) -> usize {
    while bytes.get(idx).is_some_and(|b| !is_token_delimiter(*b)) {
        idx += 1;
    }
    idx
}

fn header_secret_span(rest: &str) -> Option<(usize, usize)> {
    let name_len = if starts_with_ci(rest, "authorization") {
        "authorization".len()
    } else if starts_with_ci(rest, "xi-api-key") {
        "xi-api-key".len()
    } else {
        return None;
    };
    let bytes = rest.as_bytes();
    let sep = skip_ascii_hspace(bytes, name_len);
    if !bytes.get(sep).is_some_and(|b| matches!(b, b':' | b'=')) {
        return None;
    }
    let mut val_start = skip_ascii_hspace(bytes, sep + 1);
    if bytes
        .get(val_start)
        .is_some_and(|b| matches!(b, b'"' | b'\''))
    {
        val_start += 1;
    }
    let mut token_pos = val_start;
    if starts_with_ci(&rest[val_start..], "bearer ") {
        token_pos = skip_ascii_hspace(bytes, val_start + 7);
    } else if starts_with_ci(&rest[val_start..], "basic ") {
        token_pos = skip_ascii_hspace(bytes, val_start + 6);
    }
    let val_end = scan_token_end(bytes, token_pos);
    (val_end > val_start).then_some((val_start, val_end))
}

fn bearer_secret_span(rest: &str) -> Option<(usize, usize)> {
    if !starts_with_ci(rest, "bearer ") {
        return None;
    }
    let bytes = rest.as_bytes();
    let val_start = skip_ascii_hspace(bytes, 7);
    let val_end = scan_token_end(bytes, val_start);
    (val_end > val_start).then_some((val_start, val_end))
}

fn is_word_boundary(input: &str, idx: usize) -> bool {
    idx == 0
        || (!input.as_bytes()[idx - 1].is_ascii_alphanumeric()
            && !matches!(input.as_bytes()[idx - 1], b'-' | b'_'))
}

fn scrub_sensitive_headers(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut idx = 0;
    while let Some(ch) = input[idx..].chars().next() {
        let rest = &input[idx..];
        let matched = is_word_boundary(input, idx)
            .then(|| header_secret_span(rest).or_else(|| bearer_secret_span(rest)))
            .flatten();
        if let Some((start, end)) = matched {
            out.push_str(&rest[..start]);
            out.push_str("[REDACTED]");
            idx += end;
            continue;
        }
        out.push(ch);
        idx += ch.len_utf8();
    }
    out
}

pub(super) fn redact_tts_error_text(raw: &str, secret: Option<&str>) -> String {
    let scrubbed = scrub_sensitive_headers(raw);
    match secret.filter(|s| !s.is_empty()) {
        Some(value) => scrubbed.replace(value, "[REDACTED]"),
        None => scrubbed,
    }
}

pub(super) fn format_request_send_error(
    service: &str,
    err: reqwest::Error,
    secret: Option<&str>,
) -> ToolError {
    let msg = redact_tts_error_text(&err.without_url().to_string(), secret);
    ToolError::ExecutionFailed(format!("{service} API failed: {msg}"))
}

pub(super) async fn read_bounded_error_body(
    mut resp: Response,
    max_bytes: usize,
    secret: Option<&str>,
) -> String {
    let mut buf = Vec::new();
    let mut truncated = false;
    while let Ok(Some(chunk)) = resp.chunk().await {
        let remaining = max_bytes.saturating_sub(buf.len());
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    let mut text = redact_tts_error_text(&String::from_utf8_lossy(&buf), secret);
    if truncated {
        text.push_str("...[truncated]");
    }
    text
}

pub(super) async fn read_bounded_audio_bytes(
    mut resp: Response,
    max_bytes: usize,
) -> Result<Vec<u8>, ToolError> {
    if resp
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(ToolError::ExecutionFailed(format!(
            "Failed to read audio: response exceeded maximum size of {max_bytes} bytes"
        )));
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| {
        ToolError::ExecutionFailed(format!("Failed to read audio: {}", e.without_url()))
    })? {
        if chunk.len() > max_bytes.saturating_sub(body.len()) {
            return Err(ToolError::ExecutionFailed(format!(
                "Failed to read audio: response exceeded maximum size of {max_bytes} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

pub(super) async fn save_tts_audio_response_bounded(
    response: Response,
    output_path: Option<&str>,
    service: &str,
    max_error_bytes: usize,
    max_audio_bytes: usize,
    secret: Option<&str>,
) -> Result<(PathBuf, usize), ToolError> {
    let status = response.status();
    if status.is_redirection() {
        return Err(ToolError::ExecutionFailed(format!(
            "{service} redirect blocked ({status})"
        )));
    }
    if !status.is_success() {
        let text = read_bounded_error_body(response, max_error_bytes, secret).await;
        return Err(ToolError::ExecutionFailed(format!(
            "{service} error ({status}): {text}"
        )));
    }
    let bytes = read_bounded_audio_bytes(response, max_audio_bytes).await?;
    let path = output_path.map(PathBuf::from).unwrap_or_else(|| {
        std::env::temp_dir().join(format!("hermes_tts_{}.mp3", uuid::Uuid::new_v4()))
    });
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to write audio: {e}")))?;
    Ok((path, bytes.len()))
}
