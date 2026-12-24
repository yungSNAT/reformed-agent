//! HTTP URL, voice-segment, client, redaction, and bounded-body guards for TTS backends.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use reqwest::{Client, Response, Url};

use super::super::delegation::{build_backend_http_client, validate_backend_http_url};
use hermes_core::ToolError;

pub(super) const TTS_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const TTS_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const TTS_MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
pub(super) const TTS_MAX_AUDIO_BYTES: usize = 32 * 1024 * 1024;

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

/// Accepts `https://` and plain `http://` for any host, the rule the Home
/// Assistant backend uses, so LAN and self-hosted speech servers keep working.
/// The flag says whether the host is loopback, which selects the proxy-free client.
pub(super) fn validate_tts_endpoint_url(
    raw: &str,
    service: &str,
) -> Result<(Url, bool), ToolError> {
    validate_backend_http_url(raw, service, false).map_err(|e| {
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

pub(super) fn build_tts_http_client(
    is_loopback: bool,
    connect_timeout: Duration,
    request_timeout: Duration,
) -> Result<Client, String> {
    build_backend_http_client(is_loopback, connect_timeout, request_timeout, "TTS")
}

fn is_token_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b',' | b';' | b'"' | b'\'' | b'}' | b']' | b')')
}

fn starts_with_ci(haystack: &str, needle: &str) -> bool {
    haystack
        .get(..needle.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(needle))
}

fn skip_ascii_hspace(bytes: &[u8], idx: usize) -> usize {
    let tail = bytes.get(idx..).unwrap_or_default();
    idx + tail
        .iter()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count()
}

fn scan_token_end(bytes: &[u8], idx: usize) -> usize {
    const MARKER: &[u8] = b"[REDACTED]";
    let mut pos = idx;
    while let Some(tail) = bytes.get(pos..) {
        if tail.starts_with(MARKER) {
            pos += MARKER.len();
        } else if let Some(&b) = tail.first() {
            if is_token_delimiter(b) {
                break;
            }
            pos += 1;
        } else {
            break;
        }
    }
    pos
}

fn match_auth_scheme(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    for scheme in ["bearer", "basic"] {
        let len = scheme.len();
        if starts_with_ci(rest, scheme) && bytes.get(len).is_some_and(|b| matches!(b, b' ' | b'\t'))
        {
            return Some(len + 1);
        }
    }
    None
}

fn header_secret_span(rest: &str) -> Option<(usize, usize)> {
    let name_len = if starts_with_ci(rest, "proxy-authorization") {
        "proxy-authorization".len()
    } else if starts_with_ci(rest, "authorization") {
        "authorization".len()
    } else if starts_with_ci(rest, "xi-api-key") {
        "xi-api-key".len()
    } else {
        return None;
    };
    let bytes = rest.as_bytes();
    let after_name = if bytes
        .get(name_len)
        .is_some_and(|b| matches!(b, b'"' | b'\''))
    {
        name_len + 1
    } else {
        name_len
    };
    let sep = skip_ascii_hspace(bytes, after_name);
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
    let mut token_pos = match_auth_scheme(&rest[val_start..])
        .map_or(val_start, |n| skip_ascii_hspace(bytes, val_start + n));
    if token_pos > val_start
        && bytes
            .get(token_pos)
            .is_some_and(|b| matches!(b, b'"' | b'\''))
    {
        token_pos += 1;
        val_start = token_pos;
    }
    let val_end = scan_token_end(bytes, token_pos);
    (val_end > token_pos).then_some((val_start, val_end))
}

fn bearer_secret_span(rest: &str) -> Option<(usize, usize)> {
    let scheme_len = match_auth_scheme(rest)?;
    let bytes = rest.as_bytes();
    let mut val_start = skip_ascii_hspace(bytes, scheme_len);
    if bytes
        .get(val_start)
        .is_some_and(|b| matches!(b, b'"' | b'\''))
    {
        val_start += 1;
    }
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
    let mut skip_to = 0;
    for (idx, ch) in input.char_indices() {
        if idx < skip_to {
            continue;
        }
        let rest = &input[idx..];
        let matched = is_word_boundary(input, idx)
            .then(|| header_secret_span(rest).or_else(|| bearer_secret_span(rest)))
            .flatten();
        if let Some((start, end)) = matched {
            out.push_str(&rest[..start]);
            out.push_str("[REDACTED]");
            skip_to = idx + end;
            continue;
        }
        out.push(ch);
    }
    out
}

pub(super) fn redact_tts_error_text(raw: &str, secret: Option<&str>) -> String {
    let replaced = match secret.filter(|s| !s.is_empty()) {
        Some(value) => raw.replace(value, "[REDACTED]"),
        None => raw.to_string(),
    };
    scrub_sensitive_headers(&replaced)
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
        .is_some_and(|len| !usize::try_from(len).is_ok_and(|n| n <= max_bytes))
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

fn write_tts_audio_file_sync(
    output_path: Option<PathBuf>,
    bytes: &[u8],
) -> std::io::Result<PathBuf> {
    let Some(path) = output_path else {
        let mut temp = tempfile::Builder::new()
            .prefix("hermes_tts_")
            .suffix(".mp3")
            .tempfile()?;
        temp.write_all(bytes)?;
        temp.flush()?;
        let (_, saved) = temp.keep().map_err(|e| e.error)?;
        return Ok(saved);
    };
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        let ftype = meta.file_type();
        if ftype.is_symlink() || !ftype.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to write TTS audio to a symlink or non-regular file",
            ));
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(&path)?;
    file.write_all(bytes)?;
    file.flush()?;
    Ok(path)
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
    let len = bytes.len();
    let explicit = output_path.map(PathBuf::from);
    let path = tokio::task::spawn_blocking(move || write_tts_audio_file_sync(explicit, &bytes))
        .await
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to write audio: {e}")))?
        .map_err(|e| ToolError::ExecutionFailed(format!("Failed to write audio: {e}")))?;
    Ok((path, len))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_redaction_covers_the_scheme_and_needs_a_value_and_a_word_start() {
        let cases = [
            ("Authorization: Bearer abc", "Authorization: [REDACTED]"),
            ("authorization: , ok", "authorization: , ok"),
            ("my_authorization: abc", "my_authorization: abc"),
            ("xauthorization: abc", "xauthorization: abc"),
        ];
        for (raw, expected) in cases {
            assert_eq!(redact_tts_error_text(raw, None), expected, "{raw}");
        }
    }

    #[tokio::test]
    async fn an_eight_kibibyte_error_body_fits_under_the_error_cap() {
        let server = wiremock::MockServer::start().await;
        let body = "e".repeat(8 * 1024);
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(500).set_body_string(body.clone()))
            .mount(&server)
            .await;
        let client = Client::builder().no_proxy().build().expect("client");
        let resp = client.get(server.uri()).send().await.expect("get");
        let cap = TtsHttpLimits::default().max_error_bytes;
        assert_eq!(read_bounded_error_body(resp, cap, None).await, body);
    }
}
