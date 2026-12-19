//! HTTP framing, admission, and response helpers for the webhook adapter.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncReadExt;
use tokio::sync::RwLock;
use tracing::warn;

use hermes_core::errors::GatewayError;

use crate::platforms::webhook_auth::{verify_pinned_auth, ParsedHeaders};
use crate::platforms::webhook_replay::WebhookReplayStore;

use super::routing::{
    find_header_end, handle_route_payload, route_name_for_path, write_empty_response,
    write_json_response, RoutePayloadContext,
};
use super::{
    OutboundMessage, RateWindow, WebhookClock, WebhookConfig, WebhookPayload,
    WebhookSignatureScheme,
};

pub(super) const MAX_HEADER_BYTES: usize = 16_384;
pub(super) const REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(10);
pub(super) const MAX_CONCURRENT_WEBHOOK_CONNECTIONS: usize = 256;
pub(super) const MAX_OUTBOUND_QUEUE: usize = 1_024;

pub(super) const INVALID_JSON_ERROR_BODY: &str = r#"{"error":"invalid JSON payload"}"#;
const BUSY_RESPONSE: &[u8] =
    b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: 23\r\n\r\n{\"error\":\"server busy\"}";

pub(super) fn try_acquire_conn_permit(
    semaphore: &Arc<tokio::sync::Semaphore>,
    stream: tokio::net::TcpStream,
) -> Option<(tokio::net::TcpStream, tokio::sync::OwnedSemaphorePermit)> {
    match semaphore.clone().try_acquire_owned() {
        Ok(permit) => Some((stream, permit)),
        Err(_) => {
            warn!("Webhook connection rejected: max concurrency reached");
            let _ = stream.try_write(BUSY_RESPONSE);
            None
        }
    }
}

pub(super) async fn enqueue_outbound(
    outbound_queue: &Arc<RwLock<VecDeque<OutboundMessage>>>,
    message: OutboundMessage,
) -> Result<(), GatewayError> {
    let mut queue = outbound_queue.write().await;
    if queue.len() >= MAX_OUTBOUND_QUEUE {
        return Err(GatewayError::SendFailed(
            "webhook outbound queue is full".to_string(),
        ));
    }
    queue.push_back(message);
    Ok(())
}

pub(super) fn invalid_json_error_body() -> String {
    serde_json::json!({"error": "invalid JSON payload"}).to_string()
}

pub(super) struct WebhookRequestState {
    pub(super) config: WebhookConfig,
    pub(super) outbound_queue: Arc<RwLock<VecDeque<OutboundMessage>>>,
    pub(super) inbound_tx: Arc<RwLock<Option<tokio::sync::mpsc::Sender<WebhookPayload>>>>,
    pub(super) seen_deliveries: Arc<RwLock<HashMap<String, Instant>>>,
    pub(super) rate_windows: Arc<RwLock<HashMap<String, RateWindow>>>,
    pub(super) replay_store: Result<Arc<WebhookReplayStore>, String>,
    pub(super) clock: WebhookClock,
}

pub(super) async fn handle_webhook_request(
    stream: tokio::net::TcpStream,
    _peer: SocketAddr,
    state: WebhookRequestState,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (mut reader, mut writer) = stream.into_split();
    let deadline = tokio::time::Instant::now() + REQUEST_READ_TIMEOUT;
    let Some((method, path, headers, body_bytes)) = read_request_head_and_body(
        &mut reader,
        &mut writer,
        deadline,
        state.config.max_body_bytes,
    )
    .await?
    else {
        return Ok(());
    };
    dispatch_request(&mut writer, &method, &path, &headers, &body_bytes, state).await
}

async fn parse_strict_content_len(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    headers: &ParsedHeaders,
    buf_len: usize,
    body_start: usize,
    max_body_bytes: usize,
) -> Result<Option<usize>, std::io::Error> {
    let Ok(declared_len) = headers.strict_content_length() else {
        write_json_response(writer, 400, r#"{"error":"invalid content-length"}"#).await?;
        return Ok(None);
    };
    let Some(content_len) = resolve_content_len(writer, declared_len, buf_len, body_start).await?
    else {
        return Ok(None);
    };
    if content_len > max_body_bytes {
        write_json_response(writer, 413, r#"{"error":"body too large"}"#).await?;
        return Ok(None);
    }
    Ok(Some(content_len))
}

async fn parse_head_and_content_len(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    head: &[u8],
    buf_len: usize,
    body_start: usize,
    max_body_bytes: usize,
) -> Result<Option<(String, String, ParsedHeaders, usize)>, Box<dyn std::error::Error + Send + Sync>>
{
    let Ok((method, path, headers)) = ParsedHeaders::parse_strict(head) else {
        write_json_response(writer, 400, r#"{"error":"malformed headers"}"#).await?;
        return Ok(None);
    };
    let Some(content_len) =
        parse_strict_content_len(writer, &headers, buf_len, body_start, max_body_bytes).await?
    else {
        return Ok(None);
    };
    Ok(Some((method, path, headers, content_len)))
}

async fn read_request_head_and_body(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    deadline: tokio::time::Instant,
    max_body_bytes: usize,
) -> Result<
    Option<(String, String, ParsedHeaders, Vec<u8>)>,
    Box<dyn std::error::Error + Send + Sync>,
> {
    let Some((mut buf, header_end)) = read_request_head(reader, writer, deadline).await? else {
        return Ok(None);
    };
    let body_start = header_end + 4;
    let Some((method, path, headers, content_len)) = parse_head_and_content_len(
        writer,
        &buf[..header_end],
        buf.len(),
        body_start,
        max_body_bytes,
    )
    .await?
    else {
        return Ok(None);
    };
    if !read_request_body(reader, writer, deadline, &mut buf, body_start, content_len).await? {
        return Ok(None);
    }
    let body_bytes = buf[body_start..body_start + content_len].to_vec();
    Ok(Some((method, path, headers, body_bytes)))
}

pub(super) async fn read_head_chunk(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    deadline: tokio::time::Instant,
    buf: &mut Vec<u8>,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    let mut chunk = [0u8; 4096];
    let read = match tokio::time::timeout_at(deadline, reader.read(&mut chunk)).await {
        Ok(res) => res?,
        Err(_) => {
            write_json_response(writer, 400, r#"{"error":"request head timeout"}"#).await?;
            return Ok(false);
        }
    };
    if read == 0 {
        if !buf.is_empty() {
            write_json_response(writer, 400, r#"{"error":"malformed request head"}"#).await?;
        }
        return Ok(false);
    }
    buf.extend_from_slice(&chunk[..read]);
    Ok(true)
}

pub(super) async fn head_ready(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    buf: &[u8],
) -> Result<Option<Option<usize>>, std::io::Error> {
    if let Some(pos) = find_header_end(buf) {
        if pos > MAX_HEADER_BYTES {
            write_json_response(writer, 400, r#"{"error":"request head too large"}"#).await?;
            return Ok(Some(None));
        }
        return Ok(Some(Some(pos)));
    }
    if buf.len() > MAX_HEADER_BYTES {
        write_json_response(writer, 400, r#"{"error":"request head too large"}"#).await?;
        return Ok(Some(None));
    }
    Ok(None)
}

async fn read_request_head(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    deadline: tokio::time::Instant,
) -> Result<Option<(Vec<u8>, usize)>, Box<dyn std::error::Error + Send + Sync>> {
    let mut buf = Vec::with_capacity(4096);
    loop {
        if let Some(done) = head_ready(writer, &buf).await? {
            return Ok(done.map(|pos| (buf, pos)));
        }
        if !read_head_chunk(reader, writer, deadline, &mut buf).await? {
            return Ok(None);
        }
    }
}

async fn resolve_content_len(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    declared_len: Option<usize>,
    buf_len: usize,
    body_start: usize,
) -> Result<Option<usize>, std::io::Error> {
    if let Some(len) = declared_len {
        return Ok(Some(len));
    }
    if buf_len > body_start {
        write_json_response(writer, 400, r#"{"error":"missing content-length"}"#).await?;
        return Ok(None);
    }
    Ok(Some(0))
}

pub(super) async fn read_request_body(
    reader: &mut tokio::net::tcp::OwnedReadHalf,
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    deadline: tokio::time::Instant,
    buf: &mut Vec<u8>,
    body_start: usize,
    content_len: usize,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    while buf.len().saturating_sub(body_start) < content_len {
        let remaining = content_len - buf.len().saturating_sub(body_start);
        let mut chunk = vec![0u8; remaining.min(8192)];
        let read = match tokio::time::timeout_at(deadline, reader.read(&mut chunk)).await {
            Ok(res) => res?,
            Err(_) => {
                write_json_response(writer, 400, r#"{"error":"body read timeout"}"#).await?;
                return Ok(false);
            }
        };
        if read == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..read]);
    }
    if buf.len().saturating_sub(body_start) != content_len {
        write_json_response(writer, 400, r#"{"error":"body length mismatch"}"#).await?;
        return Ok(false);
    }
    Ok(true)
}

async fn dispatch_root_post(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    headers: &ParsedHeaders,
    body_bytes: &[u8],
    state: WebhookRequestState,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let cfg = &state.config;
    let admitted = admit_authenticated(
        cfg.signature_scheme,
        headers,
        body_bytes,
        &cfg.secret,
        &cfg.profile,
        "__root__",
        &state.replay_store,
        &state.clock,
    )
    .await;
    if !admitted {
        write_empty_response(writer, 404).await?;
        return Ok(());
    }
    handle_simple_payload(writer, body_bytes, state.inbound_tx).await
}

async fn dispatch_route_post(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    path: &str,
    headers: &ParsedHeaders,
    body_bytes: &[u8],
    state: WebhookRequestState,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(route_name) = route_name_for_path(path, &state.config.path) else {
        write_empty_response(writer, 404).await?;
        return Ok(());
    };
    let route_ctx = RoutePayloadContext {
        config: &state.config,
        outbound_queue: state.outbound_queue,
        inbound_tx: state.inbound_tx,
        seen_deliveries: state.seen_deliveries,
        rate_windows: state.rate_windows,
        replay_store: state.replay_store,
        clock: state.clock,
    };
    handle_route_payload(writer, route_name, headers, body_bytes, route_ctx).await
}

async fn dispatch_request(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    method: &str,
    path: &str,
    headers: &ParsedHeaders,
    body_bytes: &[u8],
    state: WebhookRequestState,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if method == "POST" && path == state.config.path {
        return dispatch_root_post(writer, headers, body_bytes, state).await;
    }
    if method == "POST" {
        return dispatch_route_post(writer, path, headers, body_bytes, state).await;
    }
    if method == "GET" && path == format!("{}/outbound", state.config.path).as_str() {
        return handle_outbound_poll(writer, headers, body_bytes, &state.config, &state).await;
    }
    write_empty_response(writer, 404).await?;
    Ok(())
}

async fn handle_outbound_poll(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    headers: &ParsedHeaders,
    body_bytes: &[u8],
    config: &WebhookConfig,
    state: &WebhookRequestState,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // Outbound polling is a Hermes-owned endpoint and always requires timestamped
    // Generic V2 HMAC with the global secret so non-timestamped inbound schemes
    // (GitHub, Linear, GitLab) can poll repeatedly whilst retaining replay protection.
    let admitted = admit_authenticated(
        WebhookSignatureScheme::Generic,
        headers,
        body_bytes,
        &config.secret,
        &config.profile,
        "__outbound__",
        &state.replay_store,
        &state.clock,
    )
    .await;
    if !admitted {
        write_empty_response(writer, 404).await?;
        return Ok(());
    }
    let messages = state
        .outbound_queue
        .write()
        .await
        .drain(..)
        .collect::<Vec<_>>();
    let body = serde_json::to_string(&messages)?;
    write_json_response(writer, 200, &body).await?;
    Ok(())
}

pub(super) enum AdmissionOutcome {
    Admitted,
    Rejected,
    DuplicateDeliveryHeader,
}

pub(super) struct AdmissionRequest<'a> {
    pub(super) scheme: WebhookSignatureScheme,
    pub(super) headers: &'a ParsedHeaders,
    pub(super) body_bytes: &'a [u8],
    pub(super) secret: &'a str,
    pub(super) profile: &'a str,
    pub(super) route_scope: &'a str,
    pub(super) custom_id_header: Option<&'a str>,
    pub(super) replay_store: &'a Result<Arc<WebhookReplayStore>, String>,
    pub(super) clock: &'a WebhookClock,
}

fn verify_with_custom_id_header(
    scheme: WebhookSignatureScheme,
    headers: &ParsedHeaders,
    body: &[u8],
    secret: &str,
    custom_id: Option<&str>,
    now: i64,
) -> Result<Option<String>, ()> {
    let Some(digest) = verify_pinned_auth(scheme, headers, body, secret, now) else {
        return Ok(None);
    };
    if let Some(id_hdr) = custom_id {
        if headers.unique(id_hdr).is_err() {
            return Err(());
        }
    }
    Ok(Some(digest))
}

pub(super) async fn admit_authenticated_with_idempotency(
    req: AdmissionRequest<'_>,
) -> AdmissionOutcome {
    let store = match req.replay_store {
        Ok(store) => Arc::clone(store),
        Err(err) => {
            warn!("webhook admission failed closed: replay store unavailable ({err})");
            return AdmissionOutcome::Rejected;
        }
    };
    let (scheme, headers, body, secret) = (
        req.scheme,
        req.headers.clone(),
        req.body_bytes.to_vec(),
        req.secret.to_string(),
    );
    let (profile, route) = (req.profile.to_string(), req.route_scope.to_string());
    let custom_id = req.custom_id_header.map(str::to_ascii_lowercase);
    let clock = Arc::clone(req.clock);
    let res = tokio::task::spawn_blocking(move || {
        store.admit_with_clock(
            &profile,
            &route,
            || clock(),
            |now| {
                verify_with_custom_id_header(
                    scheme,
                    &headers,
                    &body,
                    &secret,
                    custom_id.as_deref(),
                    now,
                )
            },
        )
    })
    .await
    .unwrap_or_else(|err| Err(format!("replay task failed: {err}")));
    match res {
        Ok(Ok(true)) => AdmissionOutcome::Admitted,
        Ok(Ok(false)) => AdmissionOutcome::Rejected,
        Ok(Err(())) => AdmissionOutcome::DuplicateDeliveryHeader,
        Err(err) => {
            warn!("webhook admission failed closed: {err}");
            AdmissionOutcome::Rejected
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn admit_authenticated(
    scheme: WebhookSignatureScheme,
    headers: &ParsedHeaders,
    body_bytes: &[u8],
    secret: &str,
    profile: &str,
    route_scope: &str,
    replay_store: &Result<Arc<WebhookReplayStore>, String>,
    clock: &WebhookClock,
) -> bool {
    matches!(
        admit_authenticated_with_idempotency(AdmissionRequest {
            scheme,
            headers,
            body_bytes,
            secret,
            profile,
            route_scope,
            custom_id_header: None,
            replay_store,
            clock,
        })
        .await,
        AdmissionOutcome::Admitted
    )
}

async fn handle_simple_payload(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    body_bytes: &[u8],
    inbound_tx: Arc<RwLock<Option<tokio::sync::mpsc::Sender<WebhookPayload>>>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match serde_json::from_slice::<WebhookPayload>(body_bytes) {
        Ok(payload) => {
            if let Some(tx) = inbound_tx.read().await.as_ref() {
                let _ = tx.send(payload).await;
            }
            write_json_response(writer, 200, r#"{"status":"ok"}"#).await?;
        }
        Err(_) => {
            let body = invalid_json_error_body();
            write_json_response(writer, 400, &body).await?;
        }
    }
    Ok(())
}
