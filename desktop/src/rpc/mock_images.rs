// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! How the mock gateway keeps images with a chat until a message takes them.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;

use futures_util::SinkExt;
use serde_json::Value;
use serde_json::json;
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

use super::ServerState;

/// The images of each chat. The path of one is its content, so a test can tell them apart.
pub(super) type Images = Arc<Mutex<HashMap<String, Vec<String>>>>;

fn answer(state: &ServerState, method: &str, params: &Value) -> Result<Value, (i64, &'static str)> {
    let call = (method.to_owned(), params.clone());
    let mut calls = state.key_calls.lock().expect("key calls should lock");
    calls.push(call);
    let mut staged = state.images.lock().expect("images should lock");
    let chat = params["session_id"].as_str().expect("a chat");
    let images = staged.entry(chat.to_owned()).or_default();
    if method == "image.attach_bytes" {
        let image = params["content_base64"].as_str().expect("an image");
        match image {
            "text" => return Err((4016, "unsupported image")),
            "damaged" => return Err((4017, "not valid base64")),
            "large" => return Err((4018, "image larger than 1 bytes")),
            "disk" => return Err((5027, "cannot write C:/private/images")),
            _ => images.push(image.to_owned()),
        }
        if image == "nameless" {
            return Ok(json!({ "attached": true }));
        }
        return Ok(json!({ "attached": true, "path": image, "count": images.len() }));
    }
    let path = params["path"].as_str().expect("a path");
    match (chat, path) {
        ("gone", _) => return Err((4001, "session not found")),
        (_, "stuck") => return Err((5027, "cannot remove staged image")),
        _ => {}
    }
    let before = images.len();
    images.retain(|image| image != path);
    Ok(json!({ "detached": images.len() < before, "count": images.len() }))
}

/// Returns whether the connection ends. An image that is `lost` gets no answer in time.
pub(super) async fn reply_image(
    ws: &mut WebSocketStream<TcpStream>,
    state: &ServerState,
    id: u64,
    method: &str,
    params: &Value,
) -> bool {
    let reply = match answer(state, method, params) {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
        }
    };
    match params["content_base64"].as_str() {
        Some("lost") => false,
        Some("cut") => true,
        _ => ws.send(Message::text(reply.to_string())).await.is_err(),
    }
}

/// The text that the chat shows for a message with its images.
pub(super) fn take(state: &ServerState, chat: &str, text: &str) -> String {
    let mut staged = state.images.lock().expect("images should lock");
    let images = staged.remove(chat).unwrap_or_default();
    std::iter::once(text.to_owned())
        .chain(images)
        .collect::<Vec<_>>()
        .join(" + ")
}
