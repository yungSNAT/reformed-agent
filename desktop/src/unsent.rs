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
/// 8 MiB, room for many messages of the longest length that the app sends.
const MAX_BYTES: u64 = 8_388_608;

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

/// What the page wants to keep. Commands can run in another order than the page asked for them, so
/// a higher `revision` wins.
#[derive(Deserialize)]
pub(crate) struct Kept {
    revision: u64,
    #[serde(flatten)]
    unsent: Unsent,
}

/// Returns what the last window did not send. An error means that the file may still be good, so
/// the page must not replace it.
pub(crate) async fn load<R: Runtime>(app: AppHandle<R>, _: Value) -> Result<Unsent, String> {
    in_home(app, |home, _| read(home)).await
}

/// Replaces what is kept, or removes the file when there is nothing left to send.
pub(crate) async fn save<R: Runtime>(app: AppHandle<R>, kept: Kept) -> Result<(), String> {
    in_home(app, move |home, newest| replace(home, newest, &kept)).await
}

/// Takes the message that goes next out of the file. If that fails, no file is better than one that
/// offers a sent message again, and nothing here stops the message.
pub(crate) async fn before_send<R: Runtime>(app: &AppHandle<R>, kept: Option<Kept>) {
    let Some(kept) = kept else { return };
    let _ = in_home(app.clone(), move |home, newest| {
        replace(home, newest, &kept).or_else(|_| write(home, &Unsent::default()))
    })
    .await;
}

fn replace(home: &Path, newest: &mut u64, kept: &Kept) -> io::Result<()> {
    if kept.revision <= *newest {
        return Ok(());
    }
    *newest = kept.revision;
    write(home, &kept.unsent)
}

async fn in_home<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    work: impl FnOnce(&Path, &mut u64) -> io::Result<T> + Send + 'static,
) -> Result<T, String> {
    let work = move || {
        let state = app.state::<AppState>();
        let mut newest = state.unsent_revision.blocking_lock();
        work(&state.home_dir()?, &mut newest).ok()
    };
    let done = tokio::task::spawn_blocking(work).await;
    done.ok()
        .flatten()
        .ok_or_else(|| "The unsent text in the profile folder is not available.".to_owned())
}

/// A file that this app did not write counts as empty. One that is too long is cut, so it does too.
fn read(home: &Path) -> io::Result<Unsent> {
    let path = home.join(FILE);
    let meta = match fs::symlink_metadata(&path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Unsent::default()),
        found => found?,
    };
    if !meta.is_file() {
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
