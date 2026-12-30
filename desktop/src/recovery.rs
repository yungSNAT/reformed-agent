// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Interrupted-turn recovery, ported from the legacy desktop's `bridge/recovery.rs`.
//!
//! Before `prompt.submit` the window records `{profile, session_id, submission_id,
//! gateway_epoch}` in this profile's home. On the next connect it asks `session.resume` about
//! that submission and never sends the prompt again: the gateway is authoritative for the
//! outcome. A turn whose outcome is unknown stays recorded until the user dismisses its notice,
//! and no new turn is recorded or sent over it. A record that cannot be read blocks sending until
//! the user moves its file aside.
//! Private and shared gateways each have their own record. If both exist, the second is reported
//! on the next connect.

mod assess;
mod platform;
mod selection;

use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::MutexGuard;

use serde::Deserialize;
use serde::Serialize;
use serde_json::Value;
use serde_json::json;

use crate::rpc::GatewayNotification;
use crate::rpc::RpcClient;
use crate::rpc::RpcError;
use crate::sessions;
use crate::sessions::SessionHistory;
use crate::state::AppState;

use assess::Outcome;

const OWNED_RECORD: &str = "desktop-interrupted.json";
const SHARED_RECORD: &str = "desktop-detached.json";
const MAX_RECORD_BYTES: u64 = 64 * 1024;
const MAX_ID_BYTES: usize = 128;
/// How many completions in the session are remembered before the acknowledgement arrives.
const EARLY_COMPLETIONS: usize = 8;

const READ_ERROR: &str = "Could not check the previous reply. A tool may already have run. \
                          Open the chat and check what happened before you connect again.";
pub(crate) const RESUME_ERROR: &str = "Could not check the previous chat. A tool may already have \
                            run. Reconnect to check again.";
const UNKNOWN: &str = "The app could not tell whether your last message arrived. A tool may already have run. \
                       Check the chat before you send the message again.";
const INTERRUPTED: &str = "The previous reply was interrupted. A tool may already have run.";
const FAILED: &str = "The previous reply failed. A tool may already have run.";
const UNSAVED: &str = "The previous reply finished but was not saved.";
const SAVE_ERROR: &str = "The message was not sent because the app could not write to the profile folder. Check the folder, then try again.";
const HELD_ERROR: &str =
    "Follow the notice about the previous reply before you send another message.";
const WAITING: &str = "A message that you send now waits until the previous reply finishes.";
const PAUSED: &str = "The app will check the previous reply when it connects again.";
const DISMISS: &str = "Choose Dismiss before you send another message.";
const KEPT: &str = "You cannot send a message whilst this file exists: ";
const MOVED: &str = "You can send messages again. Check the chat before you send your last message again, as a tool may already have run. The old file is now: ";
const GONE: &str = "You can send messages again, as the file is gone. Check the chat before you send your last message again, as a tool may already have run.";
const MOVE_ERROR: &str =
    "The app could not move the file. Close any program that uses it, then try again.";
/// How many files that could not be read one profile keeps.
const MAX_SET_ASIDE: usize = 99;

/// The recovery notice as the window shows it, whether Dismiss can clear it, and whether the file
/// that blocks sending can be moved aside.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryView {
    pub lines: Vec<String>,
    pub dismissible: bool,
    pub movable: bool,
}

/// What the gateway reported about a recorded turn, kept until the user dismisses it.
#[derive(Debug)]
struct RecoveryNotice {
    message: String,
    /// The interrupted prompt as the gateway holds it, for display only.
    prompt: Option<String>,
    /// The reply streamed so far, or a finished reply the gateway could not save.
    reply: Option<String>,
}

impl RecoveryNotice {
    fn lines(&self) -> Vec<String> {
        let labelled = |label: &str, text: Option<&str>| {
            text.filter(|text| !text.is_empty())
                .map(|text| format!("{label}{text}"))
        };
        let prompt = labelled("Your message: ", self.prompt.as_deref());
        let reply = labelled("Reply: ", self.reply.as_deref());
        [Some(self.message.clone()), prompt, reply]
            .into_iter()
            .flatten()
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnRecord {
    profile: String,
    session_id: String,
    submission_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gateway_epoch: Option<String>,
}

impl TurnRecord {
    /// Only this profile's record with plain identifiers is ever sent to the gateway.
    fn is_valid_for(&self, profile: &str) -> bool {
        let mut ids = [&self.session_id, &self.submission_id]
            .into_iter()
            .chain(self.gateway_epoch.as_ref());
        self.profile == profile && ids.all(|id| is_plain_id(id))
    }
}

fn is_plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Where this window's record lives: a fixed name in the profile home, by gateway ownership.
#[derive(Debug, Clone)]
struct Target {
    path: PathBuf,
    profile: String,
    shared: bool,
}

impl Target {
    fn new(home: &Path, shared: bool) -> Self {
        let name = if shared { SHARED_RECORD } else { OWNED_RECORD };
        Self {
            path: home.join(name),
            profile: home.to_string_lossy().into_owned(),
            shared,
        }
    }

    fn for_state(state: &AppState) -> Option<Self> {
        let home = state.home_dir()?;
        Some(Self::new(&home, !state.is_owned_mode()))
    }
}

/// This window's record, or else one that a window left under the other kind of gateway. Only 1
/// of the 2 kinds can serve a profile at a time, so no other window answers for that turn.
fn saved_for(state: &AppState) -> Option<(Target, Saved)> {
    let own = Target::for_state(state)?;
    let saved = read_saved(&own);
    if !matches!(saved, Saved::Absent) {
        return Some((own, saved));
    }
    let other = Target::new(&state.home_dir()?, !own.shared);
    let saved = read_saved(&other);
    Some((other, saved))
}

enum Saved {
    Absent,
    Valid { record: TurnRecord, bytes: Vec<u8> },
    Invalid { bytes: Vec<u8> },
    Unreadable,
}

/// Reads only a small regular file; links, folders and oversized files are never followed.
fn read_saved(target: &Target) -> Saved {
    let bytes = match fs::symlink_metadata(&target.path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Saved::Absent,
        Ok(meta) if meta.is_file() => read_bounded(&target.path),
        _ => None,
    };
    let Some(bytes) = bytes else {
        return Saved::Unreadable;
    };
    match serde_json::from_slice::<TurnRecord>(&bytes) {
        Ok(record) if record.is_valid_for(&target.profile) => Saved::Valid { record, bytes },
        _ => Saved::Invalid { bytes },
    }
}

fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = File::open(path).ok()?;
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_RECORD_BYTES).then_some(bytes)
}

/// Creates the record without replacing anything already at `path`; a failed write removes the
/// partial file it created, so it never blocks the next turn.
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    platform::owner_only(&mut options);
    let mut file = options.open(path)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    let _ = written.is_err() && fs::remove_file(path).is_ok();
    written
}

fn record_matches(path: &Path, expected: &[u8]) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
        && read_bounded(path).as_deref() == Some(expected)
}

/// Removes the record only whilst it still holds `expected`; a replacement stays untouched.
fn remove_if_same(path: &Path, expected: &[u8]) -> bool {
    record_matches(path, expected) && fs::remove_file(path).is_ok()
}

/// Renames the file, folder or link at `path`, without following it or replacing another.
fn move_aside(path: &Path) -> Option<PathBuf> {
    let kept = (1..=MAX_SET_ASIDE)
        .map(|n| path.with_extension(format!("unread-{n}.json")))
        .find(|kept| is_absent(kept))?;
    fs::rename(path, &kept).ok().map(|()| kept)
}

fn is_absent(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(err) if err.kind() == io::ErrorKind::NotFound)
}

/// The turn this window answers for.
#[derive(Debug)]
struct Held {
    target: Target,
    /// The record's exact bytes, or `None` when this window must not remove it.
    bytes: Option<Vec<u8>>,
    /// No later connect can settle the record, as it cannot be read.
    unreadable: bool,
    session_id: Option<String>,
    /// Only the submission that created this record can settle it from a reply.
    submission_id: Option<String>,
    /// What the record says, whatever happens to its file.
    record: Option<TurnRecord>,
    /// The turn may still finish on a connection; its completion retires the record.
    live: bool,
    /// The turn waited behind another client's when the gateway accepted it.
    queued: bool,
    admission_id: Option<String>,
    /// The last admission that started in this session, perhaps before `admission_id` was known.
    started: Option<String>,
    /// The first admissions that completed in this session before `admission_id` was known.
    completed: Vec<String>,
}

impl Held {
    fn is_live(&self, submission_id: &str) -> bool {
        self.live && self.submission_id.as_deref() == Some(submission_id)
    }
}

/// Clears the held record. A record that changed on disk stays held, so nothing is sent over it.
/// When its turn has just ended, what is on disk now is no longer about that turn.
fn retire(held: &mut Option<Held>) {
    let cleared = held.as_ref().is_none_or(|turn| {
        let path = &turn.target.path;
        let removed = turn
            .bytes
            .as_deref()
            .is_some_and(|bytes| remove_if_same(path, bytes));
        removed || is_absent(path)
    });
    if cleared {
        *held = None;
    } else if let Some(turn) = held {
        if turn.live {
            turn.bytes = None;
            turn.unreadable = true;
        }
        turn.live = false;
    }
}

/// The one recorded turn of this window, managed as Tauri state.
#[derive(Debug, Default)]
pub struct TurnLedger {
    held: Mutex<Option<Held>>,
    selection: Mutex<u64>,
    /// Kept until dismissed, so a page that loads after the connect still shows it. Always
    /// locked after `held`.
    notice: Mutex<Option<RecoveryNotice>>,
}

impl TurnLedger {
    fn lock(&self) -> MutexGuard<'_, Option<Held>> {
        self.held
            .lock()
            .expect("turn ledger lock should not be poisoned")
    }

    fn shown(&self) -> MutexGuard<'_, Option<RecoveryNotice>> {
        self.notice
            .lock()
            .expect("recovery notice lock should not be poisoned")
    }

    /// The notice's lines, and why sending waits whilst a record is held.
    pub(crate) fn view(&self, connected: bool) -> RecoveryView {
        let held = self.lock();
        let mut lines = self
            .shown()
            .as_ref()
            .map_or_else(Vec::new, RecoveryNotice::lines);
        let dismissible = match held.as_ref() {
            Some(turn) if turn.live => {
                lines.push(if connected { WAITING } else { PAUSED }.to_owned());
                false
            }
            Some(turn) if turn.bytes.is_some() => {
                lines.push(DISMISS.to_owned());
                true
            }
            Some(turn) => {
                lines.push(format!("{KEPT}{}", turn.target.path.display()));
                false
            }
            None => !lines.is_empty(),
        };
        RecoveryView {
            lines,
            dismissible,
            movable: held.as_ref().is_some_and(|turn| turn.unreadable),
        }
    }

    /// The chat where this window's recorded turn runs. Its completion, or the end of the
    /// connection, always follows.
    pub(crate) fn replying_chat(&self) -> Option<String> {
        let held = self.lock();
        held.as_ref()
            .filter(|turn| turn.live)
            .and_then(|turn| turn.session_id.clone())
    }

    /// Every connection waits for a held turn. Only a gateway with session authority
    /// accepts a submission ID and can recover a new record.
    pub(crate) fn begin(
        &self,
        state: &AppState,
        session_id: &str,
        submission_id: &str,
        epoch: Option<&str>,
    ) -> Result<(), String> {
        let mut held = self.lock();
        if held.is_some() {
            return Err(HELD_ERROR.to_owned());
        }
        let (Some(epoch), Some(target)) = (epoch, Target::for_state(state)) else {
            return Ok(());
        };
        let record = TurnRecord {
            profile: target.profile.clone(),
            session_id: session_id.to_owned(),
            submission_id: submission_id.to_owned(),
            gateway_epoch: target.shared.then(|| epoch.to_owned()),
        };
        let bytes = serde_json::to_vec(&record)
            .map_err(io::Error::other)
            .and_then(|bytes| write_new(&target.path, &bytes).map(|()| bytes))
            .map_err(|_| SAVE_ERROR.to_owned())?;
        *held = Some(Held {
            target,
            bytes: Some(bytes),
            unreadable: false,
            session_id: Some(record.session_id.clone()),
            submission_id: Some(record.submission_id.clone()),
            record: Some(record),
            live: true,
            queued: false,
            admission_id: None,
            started: None,
            completed: Vec::new(),
        });
        Ok(())
    }

    /// The message whose reply a Stop in `session_id` is for, so that a late Stop cannot end the
    /// turn after it. There is none until the gateway says that this window's message is the one
    /// being answered, as another client's turn may be running: Stop then ends whatever runs.
    pub(crate) fn stop_target(&self, session_id: &str) -> Option<String> {
        let held = self.lock();
        let turn = held.as_ref()?;
        let ours = turn.live
            && !turn.queued
            && turn.admission_id.is_some()
            && turn.session_id.as_deref() == Some(session_id);
        let record = turn.record.as_ref().filter(|_| ours)?;
        Some(record.submission_id.clone())
    }

    /// Notes from `message.start` that a message which waited is now being answered.
    pub(crate) fn started(&self, note: &GatewayNotification) {
        if let Some(turn) = self.lock().as_mut()
            && turn.session_id == note.session_id
            && let Some(id) = sessions::explicit_message_id(note)
        {
            turn.queued &= turn.admission_id.as_ref() != Some(&id);
            turn.started = Some(id);
        }
    }

    /// Applies the `prompt.submit` reply. A refusal or a finished turn retires the record, as does
    /// an acknowledgement naming an admission that already completed; any other failure leaves
    /// the outcome unknown, so the record stays.
    pub(crate) fn settle_submit(&self, submission_id: &str, reply: &Result<Value, RpcError>) {
        let mut held = self.lock();
        let Some(turn) = held.as_mut().filter(|turn| turn.is_live(submission_id)) else {
            return;
        };
        let settled = match reply {
            Ok(ack) if ack["status"] != "terminal" => {
                turn.admission_id = ack["admission_id"].as_str().map(str::to_owned);
                let started = turn.started.is_some() && turn.started == turn.admission_id;
                turn.queued = ack["status"] == "queued" && !started;
                let ours = turn.admission_id.as_ref();
                ours.is_some_and(|id| turn.completed.contains(id))
            }
            Ok(_) | Err(RpcError::Rpc { .. }) => true,
            Err(_) => false,
        };
        if settled {
            retire(&mut held);
        }
    }

    /// Asks about a message that the gateway did not accept in time, on the connection that sent
    /// it, and returns the acknowledgement when the gateway holds the message. Without an
    /// admission, nothing that arrives could finish its turn.
    pub(crate) async fn check_unanswered(
        &self,
        client: &RpcClient,
        session_id: String,
        submission_id: String,
    ) -> Option<Value> {
        let params = json!({ "session_id": session_id, "submission_id": submission_id });
        let reply = client.request::<Value>("session.resume", params).await;
        if matches!(reply, Err(RpcError::Closed)) {
            // The next connection asks again.
            return None;
        }
        let epoch = client.replay_epoch();
        let sent = TurnRecord {
            profile: String::new(),
            session_id,
            submission_id,
            gateway_epoch: Some(epoch.to_owned()),
        };
        self.settle_unanswered(&sent, assess::classify(&sent, reply, epoch).0)
    }

    /// A turn that the gateway knows goes on as if it had been accepted in time, and the notice
    /// says when its reply failed or was not saved. For any other turn, the notice says that the
    /// outcome is unknown, and Dismiss clears it.
    fn settle_unanswered(&self, sent: &TurnRecord, outcome: Outcome) -> Option<Value> {
        let ack = match outcome.running() {
            Some(run) => {
                let status = if run.queued { "queued" } else { "started" };
                json!({ "status": status, "admission_id": run.admission_id })
            }
            None if outcome.is_settled() => {
                if let Some(notice) = notice_for(outcome) {
                    *self.shown() = Some(notice);
                }
                json!({ "status": "terminal" })
            }
            None => {
                let mut held = self.lock();
                if let Some(turn) = held
                    .as_mut()
                    .filter(|turn| turn.is_live(&sent.submission_id))
                {
                    turn.live = false;
                    *self.shown() = notice_for(Outcome::Unknown);
                }
                return None;
            }
        };
        let ack = Ok(ack);
        self.settle_submit(&sent.submission_id, &ack);
        ack.ok()
    }

    /// Retires the record when its turn's `message.complete` arrives. Before the acknowledgement
    /// names the turn's admission, a completion is only remembered: on a shared gateway it may
    /// be another client's turn in the same session.
    pub(crate) fn complete(&self, note: &GatewayNotification) {
        let mut held = self.lock();
        let session = note.session_id.as_deref();
        let Some(turn) = held
            .as_mut()
            .filter(|turn| turn.live && turn.session_id.as_deref() == session)
        else {
            return;
        };
        let finished = match (&turn.admission_id, sessions::explicit_message_id(note)) {
            (Some(ours), Some(theirs)) => *ours == theirs,
            (None, Some(theirs)) => {
                turn.completed.push(theirs);
                turn.completed.truncate(EARLY_COMPLETIONS);
                false
            }
            // Only gateways with session authority create records. Their completions
            // name the admission, even before the acknowledgement arrives.
            (_, None) => false,
        };
        if finished {
            retire(&mut held);
        }
    }

    /// Dismisses the notice. A turn that may still finish stays recorded until it does; a record
    /// this window cannot verify stays until the profile is checked.
    pub(crate) fn dismiss(&self) -> Result<(), String> {
        let mut held = self.lock();
        if held.as_ref().is_some_and(|turn| turn.live) {
            return Ok(());
        }
        retire(&mut held);
        if held.is_some() {
            return Err(READ_ERROR.to_owned());
        }
        *self.shown() = None;
        Ok(())
    }

    /// Moves a record that cannot be read out of the way, so that messages can be sent again.
    /// Returns whether it can be read by now: it then stays, and only [`Self::recover`] settles it.
    pub(crate) fn set_aside(&self) -> Result<bool, String> {
        let mut held = self.lock();
        let Some(target) = held
            .as_ref()
            .filter(|turn| turn.unreadable)
            .map(|turn| turn.target.clone())
        else {
            return Ok(false);
        };
        let message = match read_saved(&target) {
            Saved::Absent => GONE.to_owned(),
            Saved::Unreadable => {
                let kept = move_aside(&target.path).ok_or(MOVE_ERROR)?;
                format!("{MOVED}{}", kept.display())
            }
            Saved::Valid { .. } | Saved::Invalid { .. } => return Ok(true),
        };
        *held = None;
        *self.shown() = Some(RecoveryNotice {
            message,
            prompt: None,
            reply: None,
        });
        Ok(false)
    }

    /// Asks the gateway about a recorded turn after connecting, without sending it again, and
    /// returns the verified transcript of a running or interrupted turn.
    pub(crate) async fn recover(
        &self,
        state: &AppState,
        client: &RpcClient,
    ) -> Option<SessionHistory> {
        let (target, saved, waited_for) = {
            let mut held = self.lock();
            let (target, saved) = saved_for(state)?;
            if matches!(saved, Saved::Absent) {
                *held = None;
            }
            let live = held.as_ref().filter(|turn| turn.live);
            (target, saved, live.and_then(|turn| turn.record.clone()))
        };
        let (bytes, lost) = match saved {
            Saved::Absent => return None,
            Saved::Valid { record, bytes } => {
                return self.check(client, target, record, bytes).await;
            }
            Saved::Invalid { bytes } => (Some(bytes), Outcome::Unknown),
            Saved::Unreadable => (None, Outcome::Unreadable),
        };
        let Some(known) = waited_for else {
            return self.settle(&mut self.lock(), target, bytes, None, (lost, None));
        };
        let (outcome, history) = resume(client, &known).await;
        let mut held = self.lock();
        let turn = held
            .as_mut()
            .filter(|turn| turn.live && turn.record.as_ref() == Some(&known))?;
        if let Some(run) = outcome.running() {
            turn.admission_id = Some(run.admission_id.clone());
            turn.queued = run.queued;
        } else if !matches!(outcome, Outcome::Unconfirmed) {
            return self.settle(&mut held, target, bytes, None, (lost, None));
        }
        // The reply may still run, so what is in the file waits until it ends.
        *self.shown() = notice_for(outcome);
        history
    }

    /// Asks about the turn that a readable record names.
    async fn check(
        &self,
        client: &RpcClient,
        target: Target,
        record: TurnRecord,
        bytes: Vec<u8>,
    ) -> Option<SessionHistory> {
        let assessed = resume(client, &record).await;
        let mut held = self.lock();
        let session_id = Some(record.session_id.clone());
        let history = self.settle(&mut held, target, Some(bytes), session_id, assessed);
        if let Some(turn) = held.as_mut().filter(|turn| turn.live) {
            turn.record.get_or_insert(record);
        }
        history
    }

    fn settle(
        &self,
        held: &mut Option<Held>,
        target: Target,
        bytes: Option<Vec<u8>>,
        session_id: Option<String>,
        (outcome, history): (Outcome, Option<SessionHistory>),
    ) -> Option<SessionHistory> {
        // The previous connection may have finished this turn and started
        // another whilst session.resume was in flight. A record that cannot be
        // used names no session, and nothing else ran since it was read.
        if session_id.is_some()
            && held
                .as_ref()
                .is_some_and(|current| current.live && current.bytes != bytes)
        {
            return None;
        }
        let (outcome, history, session_id) = if session_id.is_some()
            && !bytes
                .as_deref()
                .is_some_and(|saved| record_matches(&target.path, saved))
        {
            if held.is_some() || is_absent(&target.path) {
                return None;
            }
            // Another writer replaced the record. Never act on the old reply
            // or let an unverified turn be bypassed by a shared connection.
            (Outcome::Unreadable, None, None)
        } else {
            (outcome, history, session_id)
        };
        let admission_id = outcome.running().map(|run| run.admission_id.clone());
        let turn = Held {
            target,
            bytes: bytes.filter(|_| !outcome.is_unverified()),
            unreadable: matches!(outcome, Outcome::Unreadable),
            session_id,
            submission_id: None,
            record: None,
            live: admission_id.is_some(),
            queued: outcome.running().is_some_and(|run| run.queued),
            admission_id,
            started: None,
            completed: Vec::new(),
        };
        *held = Some(turn);
        if outcome.is_settled() {
            retire(held);
        }
        if let Some(notice) = notice_for(outcome) {
            *self.shown() = Some(notice);
        }
        history
    }
}

/// What the gateway says of a recorded turn, with its transcript while it runs or if it was cut
/// short.
async fn resume(client: &RpcClient, record: &TurnRecord) -> (Outcome, Option<SessionHistory>) {
    let params = json!({
        "session_id": record.session_id,
        "submission_id": record.submission_id,
    });
    let reply = client.request::<Value>("session.resume", params).await;
    assess::classify(record, reply, client.replay_epoch())
}

/// The fixed message for an outcome; `None` shows nothing.
fn wording(outcome: &Outcome) -> Option<&'static str> {
    match outcome {
        Outcome::Settled => None,
        Outcome::Unsaved(_) => Some(UNSAVED),
        Outcome::Failed => Some(FAILED),
        Outcome::Interrupted { .. } => Some(INTERRUPTED),
        Outcome::Unknown => Some(UNKNOWN),
        Outcome::Unconfirmed => Some(RESUME_ERROR),
        Outcome::Unreadable => Some(READ_ERROR),
    }
}

fn notice_for(outcome: Outcome) -> Option<RecoveryNotice> {
    let message = wording(&outcome)?;
    let (prompt, reply) = match outcome {
        Outcome::Unsaved(reply) => (None, reply),
        Outcome::Interrupted { prompt, running } => {
            (Some(prompt), running.and_then(|run| run.streamed))
        }
        _ => (None, None),
    };
    Some(RecoveryNotice {
        message: message.to_owned(),
        prompt,
        reply,
    })
}

#[cfg(test)]
#[path = "recovery_tests.rs"]
mod tests;
