//! Route matching, dedup, rate limiting, and template rendering for webhooks.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio::sync::RwLock;

use crate::platforms::webhook_auth::ParsedHeaders;
use crate::platforms::webhook_replay::WebhookReplayStore;

use super::handler::{
    admit_authenticated_with_idempotency, enqueue_outbound, AdmissionOutcome, AdmissionRequest,
    INVALID_JSON_ERROR_BODY,
};
use super::{
    OutboundMessage, RateWindow, WebhookClock, WebhookConfig, WebhookPayload, WebhookRouteConfig,
};

pub(super) const DELIVERY_TTL: Duration = Duration::from_secs(60 * 60);
pub(super) const RATE_WINDOW: Duration = Duration::from_secs(60);
pub(super) const MAX_SEEN_DELIVERIES: usize = 10_000;

pub(super) struct RoutePayloadContext<'a> {
    pub(super) config: &'a WebhookConfig,
    pub(super) outbound_queue: Arc<RwLock<VecDeque<OutboundMessage>>>,
    pub(super) inbound_tx: Arc<RwLock<Option<tokio::sync::mpsc::Sender<WebhookPayload>>>>,
    pub(super) seen_deliveries: Arc<RwLock<HashMap<String, Instant>>>,
    pub(super) rate_windows: Arc<RwLock<HashMap<String, RateWindow>>>,
    pub(super) replay_store: Result<Arc<WebhookReplayStore>, String>,
    pub(super) clock: WebhookClock,
}

async fn admit_route_request(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    route_name: &str,
    route: &WebhookRouteConfig,
    headers: &ParsedHeaders,
    body_bytes: &[u8],
    ctx: &RoutePayloadContext<'_>,
) -> Result<bool, std::io::Error> {
    let secret = route.secret.as_deref().unwrap_or(&ctx.config.secret);
    match admit_authenticated_with_idempotency(AdmissionRequest {
        scheme: route.signature_scheme,
        headers,
        body_bytes,
        secret,
        profile: &ctx.config.profile,
        route_scope: route_name,
        custom_id_header: route.idempotency_header.as_deref(),
        replay_store: &ctx.replay_store,
        clock: &ctx.clock,
    })
    .await
    {
        AdmissionOutcome::Admitted => Ok(true),
        AdmissionOutcome::Rejected => {
            // The unknown-route reply, so a probe cannot tell which route names exist.
            write_empty_response(writer, 404).await?;
            Ok(false)
        }
        AdmissionOutcome::DuplicateDeliveryHeader => {
            write_json_response(writer, 400, r#"{"error":"duplicate delivery header"}"#).await?;
            Ok(false)
        }
    }
}

async fn check_route_guards(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    route_name: &str,
    route: &WebhookRouteConfig,
    headers: &ParsedHeaders,
    event_type: &str,
    ctx: &RoutePayloadContext<'_>,
) -> Result<bool, std::io::Error> {
    if !event_allowed(route, event_type) {
        write_json_response(writer, 202, r#"{"status":"ignored"}"#).await?;
        return Ok(false);
    }
    if let Some(id) = delivery_id(headers, route) {
        let mut seen = ctx.seen_deliveries.write().await;
        if !record_delivery_seen(&mut seen, format!("{route_name}:{id}")) {
            write_json_response(writer, 202, r#"{"status":"duplicate"}"#).await?;
            return Ok(false);
        }
    }
    let limit = route.rate_limit.unwrap_or(ctx.config.rate_limit);
    if !check_rate_limit(route_name, limit, ctx.rate_windows.clone()).await {
        write_json_response(writer, 429, r#"{"error":"rate limit"}"#).await?;
        return Ok(false);
    }
    Ok(true)
}

async fn parse_and_guard_route(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    route_name: &str,
    route: &WebhookRouteConfig,
    headers: &ParsedHeaders,
    body_bytes: &[u8],
    ctx: &RoutePayloadContext<'_>,
) -> Result<Option<(serde_json::Value, String)>, std::io::Error> {
    if !admit_route_request(writer, route_name, route, headers, body_bytes, ctx).await? {
        return Ok(None);
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(body_bytes) else {
        write_json_response(writer, 400, INVALID_JSON_ERROR_BODY).await?;
        return Ok(None);
    };
    let event = event_type(headers, &payload);
    if !check_route_guards(writer, route_name, route, headers, &event, ctx).await? {
        return Ok(None);
    }
    Ok(Some((payload, event)))
}

pub(super) async fn handle_route_payload(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    route_name: &str,
    headers: &ParsedHeaders,
    body_bytes: &[u8],
    ctx: RoutePayloadContext<'_>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(route) = ctx.config.routes.get(route_name) else {
        write_empty_response(writer, 404).await?;
        return Ok(());
    };
    let Some((payload, event)) =
        parse_and_guard_route(writer, route_name, route, headers, body_bytes, &ctx).await?
    else {
        return Ok(());
    };
    let rendered = render_prompt(route.prompt.as_deref(), &payload, &event, route_name);
    if route.deliver_only {
        return handle_deliver_only_route(
            writer,
            route,
            route_name,
            &payload,
            &event,
            rendered,
            &ctx.outbound_queue,
        )
        .await;
    }
    dispatch_inbound_route(writer, route, route_name, payload, &event, rendered, &ctx).await
}

fn event_allowed(route: &WebhookRouteConfig, event_type: &str) -> bool {
    route.event_types.is_empty()
        || route
            .event_types
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(event_type))
}

async fn handle_deliver_only_route(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    route: &WebhookRouteConfig,
    route_name: &str,
    payload: &serde_json::Value,
    event_type: &str,
    rendered: String,
    outbound_queue: &Arc<RwLock<VecDeque<OutboundMessage>>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let Some(chat_id) = resolve_delivery_chat_id(route, payload, event_type, route_name) else {
        write_json_response(writer, 502, r#"{"error":"missing delivery chat_id"}"#).await?;
        return Ok(());
    };
    let msg = OutboundMessage {
        platform: route.deliver.clone(),
        chat_id,
        text: rendered,
    };
    enqueue_outbound(outbound_queue, msg).await;
    write_json_response(writer, 200, r#"{"status":"delivered"}"#).await?;
    Ok(())
}

fn resolve_delivery_chat_id(
    route: &WebhookRouteConfig,
    payload: &serde_json::Value,
    event_type: &str,
    route_name: &str,
) -> Option<String> {
    route
        .deliver_extra
        .get("chat_id")
        .and_then(|v| render_value(v, payload, event_type, route_name))
        .or_else(|| {
            route
                .chat_id
                .as_deref()
                .map(|s| render_template(s, payload, event_type, route_name))
        })
        .filter(|s| !s.trim().is_empty())
}

async fn dispatch_inbound_route(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    route: &WebhookRouteConfig,
    route_name: &str,
    payload: serde_json::Value,
    event_type: &str,
    rendered: String,
    ctx: &RoutePayloadContext<'_>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let chat_id = route
        .chat_id
        .as_deref()
        .map(|s| render_template(s, &payload, event_type, route_name))
        .or_else(|| lookup_string(&payload, "chat_id"))
        .unwrap_or_else(|| route_name.to_string());
    let user_id = route
        .user_id
        .as_deref()
        .map(|s| render_template(s, &payload, event_type, route_name))
        .or_else(|| lookup_string(&payload, "user_id"))
        .unwrap_or_else(|| "webhook-client".to_string());
    let outbound_payload = WebhookPayload {
        chat_id,
        user_id: Some(user_id),
        text: rendered,
        metadata: payload,
    };
    if let Some(tx) = ctx.inbound_tx.read().await.as_ref() {
        let _ = tx.send(outbound_payload).await;
    }
    write_json_response(writer, 202, r#"{"status":"accepted"}"#).await?;
    Ok(())
}

pub(super) fn route_name_for_path<'a>(path: &'a str, base_path: &str) -> Option<&'a str> {
    if let Some(rest) = path.strip_prefix("/webhooks/") {
        return rest.split('/').next().filter(|s| !s.is_empty());
    }
    let prefix = format!("{}/", base_path.trim_end_matches('/'));
    path.strip_prefix(&prefix)
        .and_then(|rest| rest.split('/').next())
        .filter(|s| !s.is_empty())
}

pub(super) fn event_type(headers: &ParsedHeaders, payload: &serde_json::Value) -> String {
    for key in ["x-github-event", "x-gitlab-event", "x-webhook-event"] {
        if let Some(value) = headers
            .unique(key)
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty())
        {
            return value.trim().to_string();
        }
    }
    for key in ["event_type", "event", "action", "type"] {
        if let Some(value) = lookup_string(payload, key).filter(|v| !v.trim().is_empty()) {
            return value;
        }
    }
    "webhook".to_string()
}

pub(super) fn delivery_id(headers: &ParsedHeaders, route: &WebhookRouteConfig) -> Option<String> {
    if let Some(header) = route.idempotency_header.as_deref() {
        if let Some(value) = headers
            .unique(&header.to_ascii_lowercase())
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty())
        {
            return Some(value.trim().to_string());
        }
    }
    for key in [
        "x-github-delivery",
        "x-gitlab-event-uuid",
        "x-webhook-delivery",
        "svix-id",
        "idempotency-key",
    ] {
        if let Some(value) = headers
            .unique(key)
            .ok()
            .flatten()
            .filter(|v| !v.trim().is_empty())
        {
            return Some(value.trim().to_string());
        }
    }
    None
}

pub(super) fn prune_seen(seen: &mut HashMap<String, Instant>, now: Instant) {
    seen.retain(|_, at| now.duration_since(*at) <= DELIVERY_TTL);
}

pub(super) fn record_delivery_seen(seen: &mut HashMap<String, Instant>, key: String) -> bool {
    prune_seen(seen, Instant::now());
    if seen.contains_key(&key) {
        return false;
    }
    if seen.len() >= MAX_SEEN_DELIVERIES {
        if let Some(oldest) = seen
            .iter()
            .min_by_key(|(_, at)| **at)
            .map(|(k, _)| k.clone())
        {
            seen.remove(&oldest);
        }
    }
    seen.insert(key, Instant::now());
    true
}

pub(super) async fn check_rate_limit(
    route_name: &str,
    limit: u32,
    rate_windows: Arc<RwLock<HashMap<String, RateWindow>>>,
) -> bool {
    if limit == 0 {
        return true;
    }
    let now = Instant::now();
    let mut windows = rate_windows.write().await;
    let window = windows.entry(route_name.to_string()).or_insert(RateWindow {
        started_at: now,
        count: 0,
    });
    if now.duration_since(window.started_at) >= RATE_WINDOW {
        window.started_at = now;
        window.count = 0;
    }
    if window.count >= limit {
        return false;
    }
    window.count += 1;
    true
}

pub(super) fn render_prompt(
    template: Option<&str>,
    payload: &serde_json::Value,
    event_type: &str,
    route_name: &str,
) -> String {
    match template.map(str::trim).filter(|s| !s.is_empty()) {
        Some(template) => render_template(template, payload, event_type, route_name),
        None => format!(
            "Webhook event {event_type} on {route_name}:\n{}",
            serde_json::to_string_pretty(payload).unwrap_or_else(|_| payload.to_string())
        ),
    }
}

pub(super) fn render_template(
    template: &str,
    payload: &serde_json::Value,
    event_type: &str,
    route_name: &str,
) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let (before, after_start) = rest.split_at(start);
        out.push_str(before);
        if let Some(end) = after_start.find('}') {
            let key = after_start[1..end].trim();
            if let Some(value) = lookup_template_value(payload, key, event_type, route_name) {
                out.push_str(&value);
            } else {
                out.push_str(&after_start[..=end]);
            }
            rest = &after_start[end + 1..];
        } else {
            out.push_str(after_start);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

fn lookup_template_value(
    payload: &serde_json::Value,
    key: &str,
    event_type: &str,
    route_name: &str,
) -> Option<String> {
    match key {
        "event" | "event_type" => return Some(event_type.to_string()),
        "route" | "route_name" => return Some(route_name.to_string()),
        _ => {}
    }
    lookup_payload_template_value(payload, key)
}

fn lookup_payload_template_value(payload: &serde_json::Value, key: &str) -> Option<String> {
    if let Some(value) = lookup_string(payload, key) {
        return Some(value);
    }
    key.strip_prefix("payload.")
        .and_then(|stripped| lookup_string(payload, stripped))
}

fn lookup_string(payload: &serde_json::Value, path: &str) -> Option<String> {
    let mut current = payload;
    for part in path.split('.') {
        current = current.get(part)?;
    }
    match current {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn render_value(
    value: &serde_json::Value,
    payload: &serde_json::Value,
    event_type: &str,
    route_name: &str,
) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(render_template(s, payload, event_type, route_name)),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

pub(super) fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

pub(super) async fn write_empty_response(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    status: u16,
) -> Result<(), std::io::Error> {
    let reason = reason_phrase(status);
    let resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\n\r\n");
    writer.write_all(resp.as_bytes()).await
}

pub(super) async fn write_json_response(
    writer: &mut tokio::net::tcp::OwnedWriteHalf,
    status: u16,
    body: &str,
) -> Result<(), std::io::Error> {
    let reason = reason_phrase(status);
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    writer.write_all(resp.as_bytes()).await
}

pub(super) fn reason_phrase(status: u16) -> &'static str {
    const PHRASES: &[(u16, &str)] = &[
        (200, "OK"),
        (202, "Accepted"),
        (400, "Bad Request"),
        (403, "Forbidden"),
        (404, "Not Found"),
        (413, "Payload Too Large"),
        (429, "Too Many Requests"),
        (502, "Bad Gateway"),
        (503, "Service Unavailable"),
    ];
    PHRASES
        .iter()
        .find_map(|(code, phrase)| (*code == status).then_some(*phrase))
        .unwrap_or("OK")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_seen_keeps_deliveries_for_one_hour() {
        let start = Instant::now();
        for (age_secs, kept) in [(0, true), (600, true), (3_600, true), (3_601, false)] {
            let mut seen = HashMap::from([("delivery".to_string(), start)]);
            prune_seen(&mut seen, start + Duration::from_secs(age_secs));
            assert_eq!(seen.contains_key("delivery"), kept, "age {age_secs}s");
        }
    }
}
