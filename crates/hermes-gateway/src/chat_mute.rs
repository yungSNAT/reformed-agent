// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Per-chat mute store behind the gateway's `/mute` toggle.
//!
//! While a chat is muted the gateway drops ordinary messages there before any
//! session or agent work: no turn, no tokens, no reply. Slash commands always
//! get through, so a second `/mute` lifts it. State lives in
//! `<HERMES_HOME>/.chat_mutes.json` (written owner-only: `0o600` on Unix,
//! owner-only DACL on Windows), so a mute survives a restart. Each chat key
//! (`<platform>:<chat_id>`) holds its recent `[start, end]` intervals in Unix
//! seconds, where a null end is indefinite; registered platform names contain
//! no `:`, so splitting on the first `:` keeps keys unambiguous even when
//! `chat_id` includes `:`. The mute check never fails: a missing,
//! unreadable or corrupt store reads as nothing muted, so a broken file can
//! never silence every chat. `/mute` refuses to change a store it cannot read
//! and leaves the file as it is, so the mutes in it can still be recovered.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

const STORE_FILE: &str = ".chat_mutes.json";
/// How long a closed interval is kept after it ends.
const CLOSED_RETENTION_SECS: f64 = 600.0;

const UNMUTED: &str = "🔊 Unmuted: I'm listening to this chat again.";
const USAGE: &str = "Usage: `/mute [duration]`, for example `/mute`, `/mute 30m` or `/mute 2h`.";
const MUTED: &str =
    "🔇 Muted. I'll ignore messages in this chat until you send `/mute` again; slash commands still work.";

/// `[start, end]`; `None` ends never.
type Interval = (f64, Option<f64>);
type Store = Map<String, Value>;

/// The store key for a chat.
pub fn chat_key(platform: &str, chat_id: &str) -> String {
    format!("{platform}:{chat_id}")
}

pub(crate) fn store_path(home: &Path) -> PathBuf {
    home.join(STORE_FILE)
}

/// The store at `path`, empty when there is none. An error when one exists but
/// cannot be read as a JSON object.
fn read(path: &Path) -> std::io::Result<Store> {
    let store = match std::fs::read_to_string(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        result => result.and_then(|text| Ok(serde_json::from_str(&text)?)),
    };
    store.map_err(|error| std::io::Error::other(format!("cannot read {STORE_FILE}: {error}")))
}

fn load(home: &Path) -> Store {
    read(&store_path(home)).unwrap_or_default()
}

/// The entry's intervals. A row other than a numeric start and a numeric or
/// null end is skipped, so a malformed row mutes nothing.
fn intervals(entry: Option<&Value>) -> Vec<Interval> {
    entry
        .and_then(|entry| entry.get("intervals"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| match row.as_array().map(Vec::as_slice) {
            Some([start, end]) => {
                let end = if end.is_null() {
                    None
                } else {
                    Some(end.as_f64()?)
                };
                Some((start.as_f64()?, end))
            }
            _ => None,
        })
        .collect()
}

fn end(interval: &Interval) -> f64 {
    interval.1.unwrap_or(f64::INFINITY)
}

fn is_live(interval: &Interval, at: f64) -> bool {
    interval.0 <= at && at < end(interval)
}

/// Ends at `at` every interval still open then, so at most one is ever live,
/// even after the clock steps back. True when one was live at `at`.
fn close_open(rows: &mut [Interval], at: f64) -> bool {
    let mut was_live = false;
    for interval in rows.iter_mut().filter(|interval| end(interval) > at) {
        was_live |= is_live(interval, at);
        interval.1 = Some(at);
    }
    was_live
}

/// True when the chat under `key` was muted at `at`.
pub fn is_muted(home: &Path, key: &str, at: f64) -> bool {
    intervals(load(home).get(key))
        .iter()
        .any(|interval| is_live(interval, at))
}

/// Saves `rows` for `key` into `old`, the store read from `path`, dropping every
/// interval that closed more than the retention period before `now` and every
/// chat left without one. The caller holds the store lock.
fn write(path: &Path, old: Store, key: &str, rows: Vec<Interval>, now: f64) -> std::io::Result<()> {
    let mut store = Map::new();
    let others = old
        .into_iter()
        .filter(|(name, _)| name != key)
        .map(|(name, entry)| (name, intervals(Some(&entry))));
    for (name, rows) in others.chain([(key.to_owned(), rows)]) {
        let kept: Vec<Value> = rows
            .iter()
            .filter(|interval| end(interval) > now - CLOSED_RETENTION_SECS)
            .map(|(start, end)| json!([start, end]))
            .collect();
        if !kept.is_empty() {
            store.insert(name, json!({ "intervals": kept }));
        }
    }
    let bytes = serde_json::to_vec_pretty(&Value::Object(store)).map_err(std::io::Error::other)?;
    hermes_config::atomic_write_owner_only(path, &bytes).map_err(std::io::Error::other)
}

/// Mutes `key` from `at`, indefinitely or for `seconds`, ending any mute still
/// open, so a new duration replaces the current end. Returns the new end.
/// The caller holds the lock for the store at `path`.
pub(crate) fn set_mute(
    path: &Path,
    key: &str,
    seconds: Option<f64>,
    at: f64,
) -> std::io::Result<Option<f64>> {
    let until = seconds.map(|seconds| at + seconds);
    let old = read(path)?;
    let mut rows = intervals(old.get(key));
    close_open(&mut rows, at);
    rows.push((at, until));
    write(path, old, key, rows, at)?;
    Ok(until)
}

/// Ends every mute open on `key` at `at`. False when the chat was not muted.
/// The caller holds the lock for the store at `path`.
fn clear_mute(path: &Path, key: &str, at: f64) -> std::io::Result<bool> {
    let old = read(path)?;
    let mut rows = intervals(old.get(key));
    if !close_open(&mut rows, at) {
        return Ok(false);
    }
    write(path, old, key, rows, at)?;
    Ok(true)
}

/// Parses a `/mute` argument into seconds. `Some(None)` is indefinite (empty or
/// `on`); a bare number is minutes; `m`, `h` and `d` and their longer spellings
/// are accepted. `None` for anything else, zero included.
pub fn parse_mute_duration(arg: &str) -> Option<Option<f64>> {
    let arg = arg.trim().to_ascii_lowercase();
    if arg.is_empty() || arg == "on" {
        return Some(None);
    }
    let digits = arg.len() - arg.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let (number, unit) = arg.split_at(digits);
    let unit_seconds: u64 = match unit.trim_start() {
        "" | "m" | "min" | "mins" | "minute" | "minutes" => 60,
        "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
        "d" | "day" | "days" => 86400,
        _ => return None,
    };
    let seconds = number.parse::<u64>().ok()?.checked_mul(unit_seconds)?;
    (seconds > 0).then_some(Some(seconds as f64))
}

/// Time left until `until` in whole minutes, rounded up: `2d 3h`, `1d 0h 59m`,
/// `2h 0m` or `5m` (at least `1m`).
pub fn format_remaining(until: f64, now: f64) -> String {
    let left = ((until - now) / 60.0).ceil().max(1.0) as u64;
    let (days, hours, minutes) = (left / 1440, left % 1440 / 60, left % 60);
    match (days, hours, minutes) {
        (0, 0, _) => format!("{minutes}m"),
        (0, _, _) => format!("{hours}h {minutes}m"),
        (_, _, 0) => format!("{days}d {hours}h"),
        _ => format!("{days}d {hours}h {minutes}m"),
    }
}

fn not_saved(error: impl std::fmt::Display) -> String {
    format!("❌ Could not save the mute: {error}")
}

/// Runs `/mute [duration]` for `key` and returns the reply. A bare `/mute`
/// lifts a live mute; otherwise it mutes, replacing any current end.
///
/// One lock, shared with other processes on the same store, covers the whole
/// change. A linked store is resolved first, so homes that link to one file
/// share its lock. `clock` is read under the lock, so a second `/mute` that
/// waited is never timed before the first.
fn handle_mute(home: &Path, key: &str, args: &str, clock: impl FnOnce() -> f64) -> String {
    let Some(seconds) = parse_mute_duration(args) else {
        return USAGE.to_owned();
    };
    let path = match hermes_config::resolve_credential_link_target(&store_path(home)) {
        Ok(path) => path,
        Err(error) => return not_saved(error),
    };
    let _lock = match hermes_config::loader::lock_for_update(&path) {
        Ok(lock) => lock,
        Err(error) => return not_saved(error),
    };
    let at = clock();
    if args.trim().is_empty() {
        match clear_mute(&path, key, at) {
            Ok(true) => return UNMUTED.to_owned(),
            Ok(false) => {}
            Err(error) => return not_saved(error),
        }
    }
    match set_mute(&path, key, seconds, at) {
        Ok(Some(until)) => format!(
            "🔇 Muted for {}. I'll ignore messages in this chat until then; slash commands still work, and `/mute` again lifts it early.",
            format_remaining(until, at)
        ),
        Ok(None) => MUTED.to_owned(),
        Err(error) => not_saved(error),
    }
}

/// Runs `/mute [duration]` for `key` now and returns the reply. The wait for
/// the store lock sleeps, so it happens on a blocking thread.
pub async fn run_mute(home: PathBuf, key: String, args: String) -> String {
    tokio::task::spawn_blocking(move || handle_mute(&home, &key, &args, now))
        .await
        .unwrap_or_else(not_saved)
}

/// Now in Unix seconds.
pub fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

#[cfg(test)]
#[path = "chat_mute_tests.rs"]
mod tests;
