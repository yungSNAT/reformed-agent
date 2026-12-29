// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A profile keeps what its window has not sent: the text in the message box and the messages that
//! never left the window. Nothing here sends it, and nothing here logs it.

use std::fs;
use std::io;
use std::io::Read;
use std::io::Write;
use std::path::Path;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use tauri::AppHandle;
use tauri::Manager;
use tauri::Runtime;

use crate::state::AppState;

const FILE: &str = "desktop-unsent";
/// Room for many messages of the longest length that the app sends.
const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Has no `Debug`, so the text cannot reach a log line.
#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Unsent {
    text: String,
    messages: Vec<Message>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    /// The chat it was written for, or `None` for a new one.
    session_id: Option<String>,
    text: String,
}

/// Returns what the last window did not send. An error means that the file may still be good, so
/// the page must not replace it.
pub(crate) async fn load<R: Runtime>(app: AppHandle<R>, _: Value) -> Result<Unsent, String> {
    in_home(app, read).await
}

/// Replaces what is kept, or removes the file when there is nothing left to send.
pub(crate) async fn save<R: Runtime>(app: AppHandle<R>, unsent: Unsent) -> Result<(), String> {
    in_home(app, move |home| write(home, &unsent)).await
}

async fn in_home<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    work: impl FnOnce(&Path) -> io::Result<T> + Send + 'static,
) -> Result<T, String> {
    let home = app.state::<AppState>().home_dir();
    tokio::task::spawn_blocking(move || work(&home?).ok())
        .await
        .ok()
        .flatten()
        .ok_or_else(|| "The unsent text in the profile folder is not available.".to_owned())
}

/// A file that this app did not write counts as empty.
fn read(home: &Path) -> io::Result<Unsent> {
    let path = home.join(FILE);
    let meta = match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Unsent::default()),
        found => found?,
    };
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Ok(Unsent::default());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes).unwrap_or_default())
}

fn write(home: &Path, unsent: &Unsent) -> io::Result<()> {
    let path = home.join(FILE);
    if unsent.text.is_empty() && unsent.messages.is_empty() {
        return match fs::remove_file(path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            removed => removed,
        };
    }
    let bytes = serde_json::to_vec(unsent)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(home)?;
    tmp.write_all(&bytes)?;
    tmp.persist(path)?;
    Ok(())
}

#[cfg(test)]
#[path = "unsent_tests.rs"]
mod tests;
