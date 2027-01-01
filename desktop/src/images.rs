// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Images that go with a message. The gateway keeps each one with its chat until a message takes it,
//! so one that a failed message leaves behind would go with the next. Nothing here logs an image.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::io::Read;
use std::io::Write;
use std::path::Path;

use serde_json::Value;
use serde_json::json;

use crate::rpc::RpcClient;
use crate::rpc::RpcError;
use crate::state::AppState;

const FILE: &str = "desktop-staged-images";
const MAX_STAGED_BYTES: u64 = 1_048_576;
const SESSION_NOT_FOUND: i64 = 4001;
const LEFT_BEHIND: &str = "an image from an earlier message may still be in this chat, so nothing was sent. Send the message again. If that does not help, start a new chat";

/// The chats that may still hold images from this window, with the gateway's path of each one.
pub(crate) type Staged = HashMap<String, Vec<String>>;

/// Reads the staged-image list left by an earlier launch. Missing, non-regular or damaged files
/// count as empty so startup stays clean.
pub(crate) fn load(home: Option<&Path>) -> Staged {
    home.and_then(|home| read_file(home).ok())
        .unwrap_or_default()
}

fn read_file(home: &Path) -> io::Result<Staged> {
    let path = home.join(FILE);
    if !fs::symlink_metadata(&path)?.is_file() {
        return Ok(Staged::new());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_STAGED_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes).unwrap_or_default())
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

fn write_file(home: &Path, staged: &Staged) -> io::Result<()> {
    let path = home.join(FILE);
    if staged.is_empty() {
        return remove_if_present(&path);
    }
    let bytes = serde_json::to_vec(staged)?;
    let mut tmp = tempfile::NamedTempFile::new_in(home)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

async fn save(state: &AppState, staged: &Staged) {
    let Some(home) = state.home_dir() else {
        return;
    };
    let snapshot = staged.clone();
    let _ = tokio::task::spawn_blocking(move || write_file(&home, &snapshot)).await;
}

/// Sends `prompt` with its images. `RpcError::Rpc` means that nothing was sent. One send runs at a
/// time, so that no other message takes the images.
pub(crate) async fn submit(
    client: &RpcClient,
    state: &AppState,
    chat: &str,
    images: Vec<String>,
    prompt: Value,
) -> Result<Value, RpcError> {
    let mut staged = state.staged.lock().await;
    clear(client, state, &mut staged, chat).await?;
    if let Err(refused) = stage(client, state, &mut staged, chat, images).await {
        let _ = clear(client, state, &mut staged, chat).await;
        return Err(refused);
    }
    let reply = client.request("prompt.submit", prompt).await;
    match reply {
        Ok(_) => {
            if staged.remove(chat).is_some() {
                save(state, &staged).await;
            }
        }
        Err(RpcError::Rpc { .. }) => drop(clear(client, state, &mut staged, chat).await),
        // The gateway may hold the message, so only the next one in this chat asks what is left.
        Err(_) => {}
    }
    reply
}

async fn stage(
    client: &RpcClient,
    state: &AppState,
    staged: &mut Staged,
    chat: &str,
    images: Vec<String>,
) -> Result<(), RpcError> {
    for (index, image) in images.into_iter().enumerate() {
        let number = index + 1;
        // Listed and saved first, because a lost answer or crash names no path.
        if !staged.contains_key(chat) {
            staged.insert(chat.to_owned(), Vec::new());
            save(state, staged).await;
        }
        let mut params = json!({ "session_id": chat });
        params["content_base64"] = Value::String(image);
        let reply = client.request::<Value>("image.attach_bytes", params).await;
        let path = reply.map(|reply| reply["path"].as_str().map(str::to_owned));
        match path {
            Ok(Some(path)) => {
                staged.entry(chat.to_owned()).or_default().push(path);
                save(state, staged).await;
            }
            Ok(None) => return Err(refusal(number, 0)),
            Err(RpcError::Rpc { code, .. }) => return Err(refusal(number, code)),
            Err(_) => return Err(refusal(number, 0)),
        }
    }
    Ok(())
}

/// Takes back what the chat may still hold. The gateway also counts an image whose path never
/// arrived, so only a count of 0 clears the chat.
async fn clear(
    client: &RpcClient,
    state: &AppState,
    staged: &mut Staged,
    chat: &str,
) -> Result<(), RpcError> {
    let Some(paths) = staged.get(chat) else {
        return Ok(());
    };
    let mut left = None;
    // The last one names no image and only asks for the count.
    for path in paths.iter().map(String::as_str).chain(["none"]) {
        let params = json!({ "session_id": chat, "path": path });
        left = match client.request::<Value>("image.detach", params).await {
            Ok(reply) => reply["count"].as_u64(),
            // A chat that the gateway has closed holds nothing.
            Err(RpcError::Rpc { code, .. }) => (code == SESSION_NOT_FOUND).then_some(0),
            Err(_) => return Err(not_sent(0, LEFT_BEHIND.to_owned())),
        };
    }
    if left != Some(0) {
        return Err(not_sent(0, LEFT_BEHIND.to_owned()));
    }
    staged.remove(chat);
    save(state, staged).await;
    Ok(())
}

/// Says why the gateway did not take an image. Its own words can hold a path, so they stay out.
fn refusal(number: usize, code: i64) -> RpcError {
    let why = match code {
        4016 => "is not a PNG, JPEG, GIF, WebP or BMP image",
        4017 => "is damaged",
        4018 => "is too large, or there are too many",
        _ => "could not be added",
    };
    not_sent(code, format!("image {number} {why}, so nothing was sent"))
}

fn not_sent(code: i64, message: String) -> RpcError {
    RpcError::Rpc { code, message }
}

#[cfg(test)]
#[path = "images_tests.rs"]
mod tests;
