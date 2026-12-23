//! Mock JSON-RPC method handlers for the in-process loopback `hermes-gateway-v1` test server.

use std::time::Duration;

use futures_util::SinkExt;
use serde_json::Value;
use serde_json::json;
use tokio::net::TcpStream;
use tokio::time;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use super::MockBehavior;
use super::MockSession;
use super::ServerState;
use super::SetupMode;

pub(super) async fn handle_rpc_call(
    ws: &mut WebSocketStream<TcpStream>,
    state: &ServerState,
    id: u64,
    method: &str,
    params: &Value,
) -> bool {
    match method {
        "setup.status" => reply_setup_status(ws, state, id).await,
        "session.list" => reply_session_list(ws, state, id, params).await,
        "session.create" => reply_session_create(ws, state, id).await,
        "session.resume" => return reply_session_resume(ws, state, id, params).await,
        "prompt.submit" => reply_prompt_submit(ws, state, id, params).await,
        "session.interrupt" => reply_interrupt(ws, id, params).await,
        "model.options" => reply_model_options(ws, id).await,
        "session.defaults.get" | "session.defaults.update" => {
            reply_session_defaults(ws, state, id, method, params).await;
        }
        "provider.verify_key" | "model.save_key" => {
            reply_provider_key(ws, state, id, method, params).await;
        }
        _ => return handle_special_test_method(ws, id, method).await,
    }
    false
}

async fn reply_setup_status(ws: &mut WebSocketStream<TcpStream>, state: &ServerState, id: u64) {
    let key_saved = state
        .key_calls
        .lock()
        .expect("key calls should lock")
        .iter()
        .any(|(method, _)| method == "model.save_key");
    let mode = if key_saved {
        SetupMode::Ready
    } else {
        state.setup_mode
    };
    let reply = match mode {
        SetupMode::Ready => json!({
            "jsonrpc": "2.0", "id": id,
            "result": { "ready": true, "reason": "ready", "provider_configured": true }
        }),
        SetupMode::Unconfigured => json!({
            "jsonrpc": "2.0", "id": id,
            "result": { "ready": false, "reason": "no_key", "provider_configured": false }
        }),
        SetupMode::Malformed => json!({
            "jsonrpc": "2.0", "id": id,
            "result": {}
        }),
        SetupMode::Unsupported => json!({
            "jsonrpc": "2.0", "id": id,
            "error": { "code": -32601, "message": "setup.status unsupported" }
        }),
    };
    let _ = ws.send(Message::text(reply.to_string())).await;
}

async fn handle_special_test_method(
    ws: &mut WebSocketStream<TcpStream>,
    id: u64,
    method: &str,
) -> bool {
    match method {
        "test.ping" => {
            let _ = ws.send(Message::Ping(vec![9].into())).await;
            let _ = ws.send(Message::Pong(vec![9].into())).await;
            let stray = json!({"jsonrpc": "2.0", "id": 999_999, "result": {}});
            let _ = ws.send(Message::text(stray.to_string())).await;
            let ok = json!({"jsonrpc": "2.0", "id": id, "result": {"pong": true}});
            let _ = ws.send(Message::text(ok.to_string())).await;
            false
        }
        "test.slow" => {
            time::sleep(Duration::from_millis(80)).await;
            false
        }
        "test.binary" => {
            let _ = ws.send(Message::Binary(vec![7, 8].into())).await;
            true
        }
        "test.close_frame" => {
            let _ = ws.send(Message::Close(None)).await;
            true
        }
        "test.drop" => true,
        _ => {
            let err = json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("unknown method: {method}")}
            });
            let _ = ws.send(Message::text(err.to_string())).await;
            false
        }
    }
}

async fn reply_session_list(
    ws: &mut WebSocketStream<TcpStream>,
    state: &ServerState,
    id: u64,
    params: &Value,
) {
    let limit = params["limit"].as_u64().unwrap_or(50) as usize;
    let offset = params["offset"].as_u64().unwrap_or(0) as usize;
    if offset == 9999 {
        let err = json!({
            "jsonrpc": "2.0", "id": id,
            "error": { "code": 5000, "message": "sessions store unavailable" }
        });
        let _ = ws.send(Message::text(err.to_string())).await;
        return;
    }
    let guard = state.sessions.lock().await;
    let mut slice: Vec<Value> = guard
        .iter()
        .skip(offset)
        .take(limit)
        .map(session_summary_json)
        .collect();
    if state.faults.ghost_listed_session {
        slice.insert(
            0,
            json!({
                "id": "ghost-session-404",
                "title": "Ghost",
                "preview": "",
                "started_at": 1,
                "updated_at": 1,
                "message_count": 0,
                "source": "desktop"
            }),
        );
    }
    let next_offset = (offset + slice.len() < guard.len()).then_some(offset + slice.len());
    let reply = json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": { "sessions": slice, "next_offset": next_offset }
    });
    let _ = ws.send(Message::text(reply.to_string())).await;
}

fn session_summary_json(sess: &MockSession) -> Value {
    let preview = sess
        .messages
        .first()
        .map_or_else(String::new, |(_, text)| text.clone());
    json!({
        "id": sess.id,
        "title": sess.title,
        "preview": preview,
        "started_at": 1_766_052_000_i64,
        "updated_at": 1_766_052_060_i64,
        "message_count": sess.messages.len(),
        "source": "desktop",
    })
}

async fn reply_session_create(ws: &mut WebSocketStream<TcpStream>, state: &ServerState, id: u64) {
    if state.faults.fail_create {
        let err = json!({
            "jsonrpc": "2.0", "id": id,
            "error": { "code": 5001, "message": "create failed" }
        });
        let _ = ws.send(Message::text(err.to_string())).await;
        return;
    }
    if state.faults.empty_create_id {
        let bad = json!({ "jsonrpc": "2.0", "id": id, "result": { "session_id": "" } });
        let _ = ws.send(Message::text(bad.to_string())).await;
        return;
    }
    let mut guard = state.sessions.lock().await;
    let sid = format!("session-created-{}", guard.len() + 1);
    guard.push(MockSession {
        id: sid.clone(),
        title: String::new(),
        messages: Vec::new(),
        defaults: unset_defaults(),
    });
    let reply = json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "session_id": sid,
            "stored_session_id": sid,
            "messages": [],
            "message_count": 0,
            "running": false,
            "replay_epoch": "epoch-mock-1"
        }
    });
    let _ = ws.send(Message::text(reply.to_string())).await;
}

async fn reply_session_resume(
    ws: &mut WebSocketStream<TcpStream>,
    state: &ServerState,
    id: u64,
    params: &Value,
) -> bool {
    if state.faults.drop_on_resume {
        let _ = ws.send(Message::Close(None)).await;
        return true;
    }
    let target_id = params["session_id"].as_str().unwrap_or_default();
    let guard = state.sessions.lock().await;
    let reply = match guard.iter().find(|sess| sess.id == target_id) {
        Some(sess) => {
            let messages: Vec<Value> = sess
                .messages
                .iter()
                .map(|(role, content)| json!({ "role": role, "content": content }))
                .collect();
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "session_id": sess.id,
                    "messages": messages,
                    "message_count": sess.messages.len(),
                    "running": false
                }
            })
        }
        None => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": 4001, "message": "session_not_found" }
        }),
    };
    let _ = ws.send(Message::text(reply.to_string())).await;
    false
}

async fn reply_prompt_submit(
    ws: &mut WebSocketStream<TcpStream>,
    state: &ServerState,
    id: u64,
    params: &Value,
) {
    if let Some(record) = state.faults.record_at {
        assert!(record.exists(), "prompt.submit came before its record");
    }
    let sid = params["session_id"].as_str().unwrap_or_default().to_owned();
    let text = params["text"].as_str().unwrap_or_default().to_owned();
    if let Some(err) = submit_error_reply(state.behavior, id, params, &text) {
        let _ = ws.send(Message::text(err.to_string())).await;
        return;
    }
    let adm = format!("adm-{id}");
    let reply_text = format!("Echo: **{text}**");
    record_mock_turn(state, &sid, &text, &reply_text).await;
    emit_submit_turn(ws, state.behavior, id, &sid, &adm, &text, &reply_text).await;
}

fn submit_error_reply(
    behavior: MockBehavior,
    id: u64,
    params: &Value,
    text: &str,
) -> Option<Value> {
    if behavior == MockBehavior::SharedToken && params.get("submission_id").is_some() {
        return Some(json!({
            "jsonrpc": "2.0", "id": id,
            "error": { "code": 4000, "message": "submission_id is not accepted by this backend" }
        }));
    }
    if text == "__fail_submit__" {
        return Some(json!({
            "jsonrpc": "2.0", "id": id,
            "error": { "code": 4009, "message": "session busy" }
        }));
    }
    None
}

async fn record_mock_turn(state: &ServerState, sid: &str, text: &str, reply_text: &str) {
    let mut guard = state.sessions.lock().await;
    if let Some(sess) = guard.iter_mut().find(|s| s.id == sid) {
        sess.messages.push(("user".to_owned(), text.to_owned()));
        sess.messages
            .push(("assistant".to_owned(), reply_text.to_owned()));
    }
}

async fn emit_submit_turn(
    ws: &mut WebSocketStream<TcpStream>,
    behavior: MockBehavior,
    id: u64,
    sid: &str,
    adm: &str,
    text: &str,
    reply_text: &str,
) {
    if behavior == MockBehavior::SharedToken {
        let receipt = json!({
            "jsonrpc": "2.0", "id": id,
            "result": { "status": "streaming" }
        });
        let _ = ws.send(Message::text(receipt.to_string())).await;
        for frame in shared_turn_frames(sid, adm, text, reply_text) {
            let _ = ws.send(Message::text(frame.to_string())).await;
        }
        return;
    }
    let receipt = json!({
        "jsonrpc": "2.0", "id": id,
        "result": { "admission_id": adm, "status": "started", "outcome": null, "sequence": id }
    });
    let _ = ws.send(Message::text(receipt.to_string())).await;
    for frame in stream_turn_frames(sid, adm, text, reply_text) {
        let _ = ws.send(Message::text(frame.to_string())).await;
    }
}

fn shared_turn_frames(sid: &str, turn_id: &str, text: &str, reply_text: &str) -> [Value; 4] {
    let event = |kind: &str, seq: u64, payload: Value| {
        json!({
            "jsonrpc": "2.0",
            "method": "event",
            "params": {
                "type": kind,
                "session_id": sid,
                "seq": seq,
                "payload": payload
            }
        })
    };
    [
        event("message.start", 1, json!({ "turn_id": turn_id })),
        event(
            "message.delta",
            2,
            json!({ "turn_id": turn_id, "text": "Echo: " }),
        ),
        event(
            "message.delta",
            3,
            json!({ "turn_id": turn_id, "text": format!("**{text}**") }),
        ),
        event(
            "message.complete",
            4,
            json!({ "text": reply_text, "status": "complete" }),
        ),
    ]
}

fn stream_turn_frames(sid: &str, adm: &str, text: &str, reply_text: &str) -> [Value; 5] {
    let event = |kind: &str, seq: u64, payload: Value| {
        json!({
            "jsonrpc": "2.0",
            "method": "event",
            "params": {
                "type": kind,
                "session_id": sid,
                "seq": seq,
                "replay_epoch": "epoch-mock-1",
                "admission_id": adm,
                "payload": payload
            }
        })
    };
    [
        event("session.info", 0, json!({ "running": true })),
        event("message.start", 1, json!({ "turn_id": adm })),
        event(
            "message.delta",
            2,
            json!({ "turn_id": adm, "text": "Echo: " }),
        ),
        event(
            "message.delta",
            3,
            json!({ "turn_id": adm, "text": format!("**{text}**") }),
        ),
        event(
            "message.complete",
            4,
            json!({ "turn_id": adm, "text": reply_text, "status": "complete" }),
        ),
    ]
}

async fn reply_interrupt(ws: &mut WebSocketStream<TcpStream>, id: u64, params: &Value) {
    let sid = params["session_id"].as_str().unwrap_or_default().to_owned();
    if sid == "fail-cancel" {
        let err = json!({
            "jsonrpc": "2.0", "id": id,
            "error": { "code": 4001, "message": "session not found" }
        });
        let _ = ws.send(Message::text(err.to_string())).await;
        return;
    }
    let ok = json!({"jsonrpc": "2.0", "id": id, "result": {"ok": true}});
    let _ = ws.send(Message::text(ok.to_string())).await;
    let interrupted = json!({
        "jsonrpc": "2.0",
        "method": "event",
        "params": {
            "type": "message.complete",
            "session_id": sid,
            "seq": 99,
            "replay_epoch": "epoch-mock-1",
            "admission_id": "adm-cancelled",
            "payload": {
                "text": "Partial reply",
                "status": "interrupted"
            }
        }
    });
    let _ = ws.send(Message::text(interrupted.to_string())).await;
}

pub(super) fn unset_defaults() -> Value {
    json!({ "model": null, "reasoning_effort": null })
}

async fn reply_model_options(ws: &mut WebSocketStream<TcpStream>, id: u64) {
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
async fn reply_session_defaults(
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

/// Answers and records both provider key methods. As on the gateway, a check without a key passes
/// only for Ollama, and a provider that the gateway does not know passes the check but not the
/// save.
async fn reply_provider_key(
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
