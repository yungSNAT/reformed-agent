// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Model, default and provider key replies of the mock gateway.

use futures_util::SinkExt;
use serde_json::Value;
use serde_json::json;
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use super::ServerState;

pub(super) fn unset_defaults() -> Value {
    json!({ "model": null, "reasoning_effort": null })
}

pub(super) async fn reply_model_options(ws: &mut WebSocketStream<TcpStream>, id: u64) {
    let reply = json!({
        "jsonrpc": "2.0", "id": id,
        "result": {
            "providers": [
                {
                    "slug": "ollama", "name": "ollama", "models": ["llama3:8b"],
                    "total_models": 1, "is_current": false, "source": "configured"
                },
                {
                    "slug": "openai", "name": "openai", "models": [],
                    "total_models": 0, "is_current": true, "source": "env"
                }
            ],
            "model": "gpt-5",
            "provider": "openai"
        }
    });
    let _ = ws.send(Message::text(reply.to_string())).await;
}

/// Answers both `session.defaults` methods. As on the gateway, only `get` reports `override`.
pub(super) async fn reply_session_defaults(
    ws: &mut WebSocketStream<TcpStream>,
    state: &ServerState,
    id: u64,
    method: &str,
    params: &Value,
) {
    let target_id = params["session_id"].as_str().unwrap_or_default();
    let mut guard = state.sessions.lock().await;
    let changed = match guard.iter_mut().find(|sess| sess.id == target_id) {
        Some(sess) => change_defaults(&mut sess.defaults, params),
        None => Err((4001, "session not found")),
    };
    let reply = match changed {
        Ok(defaults) => {
            let mut result = json!({
                "session_id": target_id,
                "effective": defaults,
                "supported_efforts": ["low", "high"],
                "applies_from": "next_admission"
            });
            if method == "session.defaults.get" {
                result["override"] = defaults;
            }
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        Err((code, message)) => json!({
            "jsonrpc": "2.0", "id": id,
            "error": { "code": code, "message": message }
        }),
    };
    let _ = ws.send(Message::text(reply.to_string())).await;
}

/// Reads or sets a chat's name as the gateway does, with each run of spaces as one. `Unanswered`
/// gets no name back.
pub(super) async fn reply_session_title(
    ws: &mut WebSocketStream<TcpStream>,
    state: &ServerState,
    id: u64,
    params: &Value,
) {
    let target_id = params["session_id"].as_str().unwrap_or_default();
    let given = params["title"].as_str().unwrap_or_default();
    let title = given.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut guard = state.sessions.lock().await;
    let reply = match guard.iter_mut().find(|sess| sess.id == target_id) {
        Some(_) if title == "Unanswered" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        Some(sess) => {
            if params.get("title").is_some() {
                sess.title = title;
            }
            let result = json!({ "title": sess.title, "session_key": target_id });
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        None => json!({
            "jsonrpc": "2.0", "id": id,
            "error": { "code": 4001, "message": "session not found" }
        }),
    };
    let _ = ws.send(Message::text(reply.to_string())).await;
}

/// Applies the fields `params` names, refusing the whole change when the result pairs an effort
/// with a model outside the capability registry.
fn change_defaults(defaults: &mut Value, params: &Value) -> Result<Value, (i64, &'static str)> {
    let mut next = defaults.clone();
    for field in ["model", "reasoning_effort"] {
        if let Some(value) = params.get(field) {
            next[field] = value.clone();
        }
    }
    if next["model"] == "ollama:llama3:8b" && !next["reasoning_effort"].is_null() {
        return Err((4002, "model 'llama3:8b' is not in the capability registry"));
    }
    *defaults = next.clone();
    Ok(next)
}

/// Answers and records the provider key methods and the default model's, which refuses the model
/// `unsaved`. As on the gateway, a check without a key passes
/// only for Ollama, and a provider that the gateway does not know passes the check but not the
/// save.
pub(super) async fn reply_provider_key(
    ws: &mut WebSocketStream<TcpStream>,
    state: &ServerState,
    id: u64,
    method: &str,
    params: &Value,
) {
    state
        .key_calls
        .lock()
        .expect("key calls should lock")
        .push((method.to_owned(), params.clone()));
    let outcome = if method == "model.save_key" {
        if params["slug"] == "mylab" {
            Err((4002, "unknown provider: mylab"))
        } else {
            Ok(json!({ "provider": { "slug": params["slug"], "authenticated": true } }))
        }
    } else if method == "model.save_default" {
        if params["model"] == "unsaved" {
            Err((5034, "could not save the default model"))
        } else {
            Ok(json!({ "provider": params["slug"], "model": params["model"] }))
        }
    } else if params["api_key"] == "" && params["provider"] != "ollama" {
        Err((4000, "api_key is required for this provider"))
    } else {
        Ok(json!({ "valid": params["api_key"] != "refused-test-key" }))
    };
    let reply = match outcome {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => json!({
            "jsonrpc": "2.0", "id": id,
            "error": { "code": code, "message": message }
        }),
    };
    let _ = ws.send(Message::text(reply.to_string())).await;
}
