// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The turn record in the profile folder: where it is, what it says, and how it is read, written and
//! moved aside.

use std::fs;
use std::fs::File;
use std::fs::OpenOptions;
use std::io;
use std::io::Read;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;

use serde::Deserialize;
use serde::Serialize;

use super::platform;
use crate::state::AppState;

pub(super) const OWNED_RECORD: &str = "desktop-interrupted.json";
pub(super) const SHARED_RECORD: &str = "desktop-detached.json";
pub(super) const MAX_RECORD_BYTES: u64 = 64 * 1024;
pub(super) const MAX_ID_BYTES: usize = 128;
/// How many files that could not be read one profile keeps.
pub(super) const MAX_SET_ASIDE: usize = 99;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TurnRecord {
    pub(super) profile: String,
    pub(super) session_id: String,
    pub(super) submission_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) gateway_epoch: Option<String>,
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

pub(super) fn is_plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Where this window's record lives: a fixed name in the profile home, by gateway ownership.
#[derive(Debug, Clone)]
pub(super) struct Target {
    pub(super) path: PathBuf,
    pub(super) profile: String,
    pub(super) shared: bool,
}

impl Target {
    pub(super) fn new(home: &Path, shared: bool) -> Self {
        let name = if shared { SHARED_RECORD } else { OWNED_RECORD };
        Self {
            path: home.join(name),
            profile: home.to_string_lossy().into_owned(),
            shared,
        }
    }

    pub(super) fn for_state(state: &AppState) -> Option<Self> {
        let home = state.home_dir()?;
        Some(Self::new(&home, !state.is_owned_mode()))
    }
}

/// This window's record, or else one that a window left under the other kind of gateway. Only 1
/// of the 2 kinds can serve a profile at a time, so no other window answers for that turn.
pub(super) fn saved_for(state: &AppState) -> Option<(Target, Saved)> {
    let own = Target::for_state(state)?;
    let saved = read_saved(&own);
    if !matches!(saved, Saved::Absent) {
        return Some((own, saved));
    }
    let other = Target::new(&state.home_dir()?, !own.shared);
    let saved = read_saved(&other);
    Some((other, saved))
}

pub(super) enum Saved {
    Absent,
    Valid { record: TurnRecord, bytes: Vec<u8> },
    Invalid { bytes: Vec<u8> },
    Unreadable,
}

/// Reads only a small regular file; links, folders and oversized files are never followed.
pub(super) fn read_saved(target: &Target) -> Saved {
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

pub(super) fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let file = File::open(path).ok()?;
    file.take(MAX_RECORD_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_RECORD_BYTES).then_some(bytes)
}

/// Creates the record without replacing anything already at `path`; a failed write removes the
/// partial file it created, so it never blocks the next turn.
pub(super) fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    platform::owner_only(&mut options);
    let mut file = options.open(path)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    let _ = written.is_err() && fs::remove_file(path).is_ok();
    written
}

pub(super) fn record_matches(path: &Path, expected: &[u8]) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
        && read_bounded(path).as_deref() == Some(expected)
}

/// Removes the record only whilst it still holds `expected`; a replacement stays untouched.
pub(super) fn remove_if_same(path: &Path, expected: &[u8]) -> bool {
    record_matches(path, expected) && fs::remove_file(path).is_ok()
}

/// Renames the file, folder or link at `path`, without following it or replacing another.
pub(super) fn move_aside(path: &Path) -> Option<PathBuf> {
    let kept = (1..=MAX_SET_ASIDE)
        .map(|n| path.with_extension(format!("unread-{n}.json")))
        .find(|kept| is_absent(kept))?;
    fs::rename(path, &kept).ok().map(|()| kept)
}

pub(super) fn is_absent(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(err) if err.kind() == io::ErrorKind::NotFound)
}
