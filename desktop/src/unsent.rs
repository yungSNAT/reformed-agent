// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! A profile keeps what its window has not sent: the text in the message box and the messages that
//! never left the window. Nothing here sends it, and nothing here logs it.

use std::collections::HashSet;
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
use tauri::ipc::Invoke;

use crate::ipc::dispatch_async;
use crate::state::AppState;

const FILE: &str = "desktop-unsent";
/// 8 MiB, room for many messages of the longest length that the app sends.
const MAX_BYTES: u64 = 8_388_608;

/// The page looks for this text.
const ALREADY_SENT: &str = "This message was already sent.";
const FILE_STUCK: &str = "Not sent. The app could not update its file of unsent text, desktop-unsent, in the profile folder. Close any program that uses that file, then send the message again.";

/// Has no `Debug`, so the text cannot reach a log line.
#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Unsent {
    text: String,
    /// Whether the person typed `text` in a new chat, so that it does not come back in another one.
    new_chat: bool,
    messages: Vec<Message>,
    /// How many images were in the message box. The file holds no image, only that there were some.
    #[serde(default, skip_serializing_if = "is_zero")]
    images: u32,
}

// Serde hands over a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero(count: &u32) -> bool {
    *count == 0
}

impl Unsent {
    fn lists(&self, id: &str) -> bool {
        self.messages.iter().any(|msg| msg.id == id)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    /// Stays the same when the page loads again, so that no message goes twice.
    id: String,
    /// The chat it was written for, or `None` for a new one.
    session_id: Option<String>,
    text: String,
    /// How many images it had, which are not in the file.
    #[serde(default, skip_serializing_if = "is_zero")]
    images: u32,
}

/// What the page wants to keep. Commands can run in another order than the page asked for them, so
/// a higher `revision` wins.
#[derive(Deserialize, Serialize)]
struct Kept {
    revision: u64,
    #[serde(flatten)]
    unsent: Unsent,
}

/// What this process did with the unsent text. It outlives a page that loads again.
#[derive(Default)]
pub(crate) struct Progress {
    /// The newest state in the file, or one that a send has overtaken.
    newest: u64,
    /// The messages that went to the gateway.
    gone: HashSet<String>,
}

impl Progress {
    /// A page can still list a message that has gone, because it hears of that later.
    fn write(&self, home: &Path, mut unsent: Unsent) -> io::Result<()> {
        unsent.messages.retain(|msg| !self.gone.contains(&msg.id));
        write(home, &unsent)
    }

    /// Takes the message out of the file, or gives the reason why it must not go. If the file cannot
    /// change, no file is better than one that offers a sent message again.
    fn take_out(&mut self, home: &Path, id: String, text: &str) -> Option<&'static str> {
        if !self.gone.insert(id.clone()) {
            return Some(ALREADY_SENT);
        }
        // Without its ID, the file is from before the message left the message box.
        let typed = |unsent: &Unsent| !unsent.lists(&id) && unsent.text.trim() == text;
        let taken = read(home)
            .and_then(|mut unsent| {
                if typed(&unsent) {
                    unsent.text.clear();
                    unsent.images = 0;
                }
                self.write(home, unsent)
            })
            .or_else(|_| write(home, &Unsent::default()));
        let harmless = |unsent: Unsent| !unsent.lists(&id) && !typed(&unsent);
        if taken.is_ok() || read(home).is_ok_and(harmless) {
            return None;
        }
        self.gone.remove(&id);
        Some(FILE_STUCK)
    }
}

/// Runs `load_unsent` or `save_unsent`.
pub(crate) fn dispatch<R: Runtime>(invoke: Invoke<R>) {
    if invoke.message.command() == "load_unsent" {
        dispatch_async(invoke, load);
    } else {
        dispatch_async(invoke, save);
    }
}

/// Returns what the last window did not send, and the revision that the page goes on from. An error
/// means that the file may still be good, so the page must not replace it.
async fn load<R: Runtime>(app: AppHandle<R>, _: Value) -> Result<Kept, String> {
    in_home(app, |home, progress| {
        read(home).map(|unsent| Kept {
            revision: progress.newest,
            unsent,
        })
    })
    .await
}

/// Replaces what is kept, or removes the file when there is nothing left to send.
async fn save<R: Runtime>(app: AppHandle<R>, kept: Kept) -> Result<(), String> {
    in_home(app, move |home, progress| {
        if kept.revision > progress.newest {
            progress.write(home, kept.unsent)?;
            progress.newest = kept.revision;
        }
        Ok(())
    })
    .await
}

/// Takes the message that goes next out of the file. An error means that it must not go. The page
/// lists it by its ID from `revision` on, so an older save that runs later must not bring it back.
pub(crate) async fn before_send<R: Runtime>(
    app: &AppHandle<R>,
    id: Option<String>,
    text: &str,
    revision: u64,
) -> Result<(), String> {
    let Some(id) = id else { return Ok(()) };
    let text = text.to_owned();
    let refused = in_home(app.clone(), move |home, progress| {
        progress.newest = progress.newest.max(revision.saturating_sub(1));
        Ok(progress.take_out(home, id, &text))
    });
    match refused.await {
        Ok(Some(why)) => Err(why.to_owned()),
        // Without a profile folder, no file can offer the message again.
        _ => Ok(()),
    }
}

/// Lets the person send a message again that did not go after all.
pub(crate) async fn give_back(state: &AppState, id: Option<&str>) {
    if let Some(id) = id {
        state.unsent.lock().await.gone.remove(id);
    }
}

async fn in_home<R: Runtime, T: Send + 'static>(
    app: AppHandle<R>,
    work: impl FnOnce(&Path, &mut Progress) -> io::Result<T> + Send + 'static,
) -> Result<T, String> {
    let work = move || {
        let state = app.state::<AppState>();
        let mut progress = state.unsent.blocking_lock();
        work(&state.home_dir()?, &mut progress).ok()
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
    if unsent.text.is_empty() && unsent.messages.is_empty() && unsent.images == 0 {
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
    // Without this, a power cut can leave an empty file in place of the earlier text.
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    Ok(())
}

#[cfg(test)]
#[path = "unsent_tests.rs"]
mod tests;
