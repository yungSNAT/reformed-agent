// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Loopback OpenAI-compatible ingress. The body owns the lease until the stream ends.

use super::controller::{Controller, Demand};
use super::policy::{Config, Selection, AUX, MAIN};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{header, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{body::Body, Json, Router};
use futures::StreamExt;
use serde_json::{json, Value};
use std::sync::Arc;
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio::time::Instant;

#[derive(Clone)]
pub struct App {
    pub config: Arc<Config>,
    pub controller: Arc<Mutex<Controller>>,
    in_flight: Arc<Mutex<Option<Instant>>>,
}

struct Completion(OwnedMutexGuard<Option<Instant>>);

impl Drop for Completion {
    fn drop(&mut self) {
        *self.0 = Some(Instant::now());
    }
}

type Failure = (StatusCode, Json<Value>);
type Result<T> = std::result::Result<T, Failure>;

fn error(code: StatusCode, message: &'static str) -> Failure {
    (
        code,
        Json(json!({"error": {"message": message, "type": "local_inference"}})),
    )
}

fn busy(message: &'static str) -> Failure {
    error(StatusCode::SERVICE_UNAVAILABLE, message)
}

fn invalid(message: &'static str) -> Failure {
    error(StatusCode::BAD_REQUEST, message)
}

impl App {
    pub fn new(controller: Controller) -> Self {
        Self {
            config: controller.config.clone(),
            controller: Arc::new(Mutex::new(controller)),
            in_flight: Arc::new(Mutex::new(None)),
        }
    }

    fn lease(&self) -> Result<OwnedMutexGuard<Option<Instant>>> {
        self.in_flight
            .clone()
            .try_lock_owned()
            .map_err(|_| busy("local inference is busy"))
    }

    // A disconnected caller can leave a selection running outside the HTTP handler.
    // Wait for it to finish recording its load before releasing the last preset.
    pub async fn drain(&self) -> std::result::Result<(), &'static str> {
        let _lease = self.in_flight.lock().await;
        self.controller.lock().await.release().await
    }

    pub async fn monitor(&self) -> std::result::Result<(), &'static str> {
        // A new request can wait behind a probe, but never behind a live completion.
        let Ok(mut control) = self.controller.try_lock() else {
            return Ok(());
        };
        let ended = match self.in_flight.try_lock() {
            Ok(mut lease) => lease.take(),
            Err(_) => return Ok(()),
        };
        if let Some(time) = ended {
            control.completed(time);
        }
        control.tick().await
    }

    pub fn routes(self) -> Router {
        Router::new()
            .route("/v1/models", get(models))
            .route("/v1/chat/completions", post(chat))
            .route("/turbofit/status", get(status))
            .route("/turbofit/rescan", post(rescan))
            .route("/turbofit/shift", post(shift))
            .layer(DefaultBodyLimit::max(2 * 1024 * 1024))
            .layer(middleware::from_fn_with_state(self.clone(), local))
            .with_state(self)
    }
}

async fn local(State(app): State<App>, request: Request, next: Next) -> Result<Response> {
    let headers = request.headers();
    let port = app.config.listen_port;
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    if headers.contains_key(header::ORIGIN)
        || (host != format!("127.0.0.1:{port}") && host != format!("localhost:{port}"))
    {
        return Err(error(StatusCode::FORBIDDEN, "local clients only"));
    }
    Ok(next.run(request).await)
}

async fn models(State(app): State<App>) -> Json<Value> {
    let list = [MAIN, AUX]
        .into_iter()
        .filter(|name| app.config.accepts(name))
        .chain(app.config.models.iter().map(|m| m.name.as_str()))
        .map(|id| json!({"id": id, "object": "model", "owned_by": "local"}))
        .collect::<Vec<_>>();
    Json(json!({"object": "list", "data": list}))
}

async fn status(State(app): State<App>) -> Result<Json<Value>> {
    let control = app
        .controller
        .try_lock()
        .map_err(|_| busy("selection in progress"))?;
    let mut status = control.status();
    status["in_flight"] = json!(app.in_flight.try_lock().is_err());
    Ok(Json(status))
}

async fn rescan(State(app): State<App>) -> Result<Json<Value>> {
    let _lease = app.lease()?;
    let mut control = app.controller.lock().await;
    control.sample().await.map_err(busy)?;
    Ok(Json(control.status()))
}

async fn shift(State(app): State<App>, Json(selection): Json<Selection>) -> Result<Json<Value>> {
    let _lease = app.lease()?;
    let mut control = app.controller.lock().await;
    control.shift(selection).map_err(invalid)?;
    Ok(Json(control.status()))
}

// Text presets have no measured budget for fetching or encoding media.
fn text_message(message: &Value) -> bool {
    if !message["role"].is_string() {
        return false;
    }
    match &message["content"] {
        Value::String(_) => true,
        Value::Null => {
            message["role"] == "assistant"
                && message["tool_calls"]
                    .as_array()
                    .is_some_and(|calls| !calls.is_empty())
        }
        Value::Array(parts) => {
            !parts.is_empty()
                && parts
                    .iter()
                    .all(|part| part["type"] == "text" && part["text"].is_string())
        }
        _ => false,
    }
}

// Charge the complete UTF-8 request plus framing before choosing a context. The model's
// tokenizer remains authoritative. Never truncate messages or lower an explicit output limit.
fn demand(config: &Config, body: &mut Value) -> Result<Demand> {
    let name = body["model"]
        .as_str()
        .filter(|id| config.accepts(id))
        .ok_or_else(|| invalid("unknown local model"))?
        .to_owned();
    let messages = body["messages"]
        .as_array()
        .filter(|m| !m.is_empty())
        .ok_or_else(|| invalid("messages must be a non-empty array"))?;
    if !messages.iter().all(text_message) {
        return Err(invalid("only text and tool calls are supported"));
    }
    if body.get("stream").is_some_and(|v| !v.is_boolean()) {
        return Err(invalid("stream must be a boolean"));
    }
    let framing = 512 + messages.len() * 64;
    let tokens = output_tokens(body)?;
    let wire_bytes = body.to_string().len();
    let minimum = u32::try_from(wire_bytes + framing)
        .ok()
        .and_then(|n| n.checked_add(tokens))
        .ok_or_else(|| invalid("request too large"))?;
    if config
        .candidates(&name, &Selection::default(), minimum)
        .is_empty()
    {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request exceeds measured contexts",
        ));
    }
    Ok(Demand { name, minimum })
}

fn output_tokens(body: &mut Value) -> Result<u32> {
    if body.get("n").is_some_and(|v| v.as_u64() != Some(1))
        || [
            "n_predict",
            "n_ctx",
            "num_ctx",
            "cache_prompt",
            "id_slot",
            "model_path",
            "lora",
            "chat_template",
            "image_data",
            "audio",
        ]
        .iter()
        .any(|key| body.get(key).is_some())
    {
        return Err(invalid("unsupported runtime override"));
    }
    let count = match (body.get("max_tokens"), body.get("max_completion_tokens")) {
        (Some(_), Some(_)) => return Err(invalid("choose one output limit")),
        (Some(n), None) | (None, Some(n)) => n.as_u64(),
        (None, None) => {
            body["max_tokens"] = json!(4096);
            Some(4096)
        }
    };
    count
        .and_then(|v| u32::try_from(v).ok())
        .filter(|v| *v > 0)
        .ok_or_else(|| invalid("invalid output limit"))
}

async fn chat(State(app): State<App>, Json(mut body): Json<Value>) -> Result<Response> {
    let request = demand(&app.config, &mut body)?;
    let lease = app.lease()?;
    // A disconnected caller must not interrupt a load between acknowledgement and bookkeeping.
    let (lease, router, chosen) = tokio::spawn(async move {
        let mut control = app.controller.lock().await;
        let selected = control.request(request).await;
        (lease, control.router.clone(), selected)
    })
    .await
    .map_err(|_| busy("local controller stopped"))?;
    body["model"] = Value::String(chosen.map_err(busy)?);
    let lease = Completion(lease);
    let upstream = router.chat(&mut body).await.map_err(busy)?;
    if !upstream.status().is_success() {
        return Err(error(StatusCode::BAD_GATEWAY, "local completion failed"));
    }
    let content_type = if body["stream"] == true {
        "text/event-stream"
    } else {
        "application/json"
    };
    let stream = upstream.bytes_stream().map(move |chunk| {
        let _held = &lease;
        chunk
    });
    Ok((
        [(header::CONTENT_TYPE, content_type)],
        Body::from_stream(stream),
    )
        .into_response())
}

#[test]
fn completion_marks_the_time_the_body_releases_the_lease() {
    let slot = Arc::new(Mutex::new(None));
    let held = Completion(slot.clone().try_lock_owned().unwrap());
    let before = Instant::now();
    drop(held);
    let after = Instant::now();
    let end = slot.try_lock().unwrap().unwrap();
    assert!((before..=after).contains(&end));
}
