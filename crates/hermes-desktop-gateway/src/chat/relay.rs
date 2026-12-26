// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! `bot_relay.roster.sync`: the Desktop pushes the agents it reaches on its other connections, and
//! the gateway keeps them as upstream does (tui_gateway/methods_bot_relay.py, tools/bot_relay.py):
//! each row checked and trimmed, one per (connection, profile), in `bot_relay/roster.json` under
//! the gateway's own home, a named profile's folder for a gateway on that profile, with owner-only
//! access.
//!
//! Nothing in this runtime reads the roster yet: no tool that desktop turns are offered is
//! `message_agent`, so no call resolves a name through it. It is kept in upstream's place and
//! shape for that reader.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::profiles::off_thread;
use super::{Chat, Handler, RpcError};

/// Upstream's code for a roster that could not be written.
const ROSTER_WRITE_FAILED: i64 = 5090;

/// Most agents (distinct connection and profile) a roster may hold; a larger one is refused.
const MAX_ROSTER_AGENTS: usize = 1_000;

/// This area's methods.
pub(super) const METHODS: &[(&str, Handler)] = &[("bot_relay.roster.sync", |r| {
    let agents = r.params.get("agents").cloned();
    Box::pin(off_thread(r.chat, ROSTER_WRITE_FAILED, move |chat| {
        chat.roster_sync(agents.as_ref())
    }))
})];

/// Upstream's `_HANDLE_RE`, `^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$`, for handles, profiles and
/// connection ids.
fn valid_handle(text: &str) -> bool {
    text.len() <= 64
        && text.starts_with(|c: char| c.is_ascii_alphanumeric())
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The first `max` characters of `text`.
fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// A field as upstream's `str(value or "")` reads it: a string as it is, a number as its digits,
/// `true` as `True`; zero, `false`, null, lists and objects as empty (upstream would print a
/// non-empty list or object, which no checked field accepts).
fn py_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(true)) => "True".into(),
        Some(Value::Number(n)) if n.as_f64() != Some(0.0) => match (n.as_i64(), n.as_u64()) {
            (Some(i), _) => i.to_string(),
            (None, Some(u)) => u.to_string(),
            _ => n.to_string(),
        },
        _ => String::new(),
    }
}

/// A checked roster row (upstream `_normalize_roster_row`), or `None` to drop it.
fn normalize(row: &Value) -> Option<Map<String, Value>> {
    let row = row.as_object()?;
    let fields: Map<String, Value> = [
        "profile",
        "handle",
        "connection_id",
        "connection_label",
        "title",
        "description",
    ]
    .into_iter()
    .map(|key| (key.to_string(), Value::String(py_text(row.get(key)))))
    .collect();
    let text = |key: &str| fields[key].as_str().unwrap_or("").trim();
    let profile = text("profile");
    let connection_id = text("connection_id");
    let handle = match text("handle").trim_start_matches('@') {
        "" if profile == "default" => "hermes",
        "" => profile,
        handle => handle,
    };
    if profile.is_empty()
        || connection_id.is_empty()
        || ![handle, profile, connection_id]
            .into_iter()
            .all(valid_handle)
    {
        return None;
    }
    let description = text("description")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = Map::new();
    out.insert("profile".into(), profile.into());
    out.insert("handle".into(), handle.into());
    out.insert("connection_id".into(), connection_id.into());
    out.insert(
        "connection_label".into(),
        clip(text("connection_label"), 80).into(),
    );
    out.insert("title".into(), clip(text("title"), 120).into());
    out.insert("description".into(), clip(&description, 160).into());
    if let Some(online) = row.get("online").and_then(Value::as_bool) {
        out.insert("online".into(), online.into());
    }
    Some(out)
}

fn collect_roster_rows(agents: Option<&Value>) -> Result<Vec<Map<String, Value>>, String> {
    let mut by_key: BTreeMap<(String, String), Map<String, Value>> = BTreeMap::new();
    for row in agents
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(normalize)
    {
        let key = (
            row["connection_id"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            row["profile"].as_str().unwrap_or_default().to_string(),
        );
        if by_key.len() == MAX_ROSTER_AGENTS && !by_key.contains_key(&key) {
            return Err(format!("roster holds more than {MAX_ROSTER_AGENTS} agents"));
        }
        by_key.entry(key).or_insert(row);
    }
    Ok(by_key.into_values().collect())
}

#[cfg(any(windows, test))]
fn is_windows_reparse_point(attributes: u32) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn ensure_roster_dir(root: &Path) -> Result<PathBuf, String> {
    let dir = root.join("bot_relay");
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) => {
            #[cfg(windows)]
            let reparse =
                is_windows_reparse_point(std::os::windows::fs::MetadataExt::file_attributes(&meta));
            #[cfg(not(windows))]
            let reparse = false;
            if meta.file_type().is_symlink() || !meta.is_dir() || reparse {
                return Err("bot_relay must be a real directory, not a symlink".into());
            }
            Ok(dir)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            Ok(dir)
        }
        Err(err) => Err(format!("cannot inspect bot_relay: {err}")),
    }
}

/// Writes `agents` as the roster under `root` and returns how many rows were kept.
fn write_roster(root: &Path, agents: Option<&Value>) -> Result<usize, String> {
    let rows = collect_roster_rows(agents)?;
    let count = rows.len();
    let updated_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let roster = json!({"agents": rows, "updated_at": updated_at});
    let dir = ensure_roster_dir(root)?;
    let path = dir.join("roster.json");
    // A link, pipe or other non-file in the roster's place is replaced, never followed or
    // opened.
    if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file() && !m.is_dir()) {
        std::fs::remove_file(&path).map_err(|e| e.to_string())?;
    }
    // Owner-only on every write, as upstream writes it, before the content goes in: the atomic
    // write keeps the mode it finds.
    create_private(&path).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec(&roster).map_err(|e| e.to_string())?;
    // A link or non-file swapped in since is refused, never followed.
    hermes_config::atomic_write_bytes_no_follow(&path, &bytes, None).map_err(|e| e.to_string())?;
    Ok(count)
}

/// Makes `path` owner-only, creating it empty if absent. An existing one is opened without
/// following a link (nor waiting on a pipe) and its mode set on that descriptor, so a link made
/// in its place since the check above is refused, never followed.
fn create_private(path: &Path) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    match options.open(path) {
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
                std::fs::OpenOptions::new()
                    .read(true)
                    .custom_flags(crate::bounded_read::PRIVATE_OPEN_FLAGS)
                    .open(path)?
                    .set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            Ok(())
        }
        other => other.map(drop),
    }
}

impl Chat {
    /// `bot_relay.roster.sync {agents}`: replaces the roster, answering `{count}`.
    fn roster_sync(&self, agents: Option<&Value>) -> Result<Value, RpcError> {
        write_roster(&self.home, agents)
            .map(|count| json!({ "count": count }))
            .map_err(|err| (ROSTER_WRITE_FAILED, err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_directory_attributes_distinguish_junctions_from_ordinary_directories() {
        assert!(is_windows_reparse_point(0x0410));
        assert!(!is_windows_reparse_point(0x0010));
    }

    #[test]
    fn write_roster_keeps_max_agents_and_refuses_more() {
        let dir = tempfile::tempdir().expect("tempdir");
        let agent = |i: usize| json!({"profile": format!("p{i}"), "connection_id": "conn1"});
        let mut full: Vec<Value> = (0..MAX_ROSTER_AGENTS).map(agent).collect();
        full.push(agent(0));
        let count = write_roster(dir.path(), Some(&Value::Array(full))).expect("write roster");
        assert_eq!(count, MAX_ROSTER_AGENTS);
        let over: Vec<Value> = (0..=MAX_ROSTER_AGENTS).map(agent).collect();
        let err = write_roster(dir.path(), Some(&Value::Array(over))).expect_err("over the cap");
        assert!(err.contains("more than"), "{err}");
        // Second write exercises the existing real bot_relay directory branch.
        let count_empty = write_roster(dir.path(), None).expect("overwrite roster");
        assert_eq!(count_empty, 0);
        let stored: Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("bot_relay").join("roster.json"))
                .expect("read roster"),
        )
        .expect("parse roster");
        assert_eq!(stored["agents"].as_array().map(Vec::len), Some(0));
    }

    #[test]
    fn write_roster_rejects_non_dir_and_symlinked_bot_relay_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("bot_relay"), "not-a-dir").expect("write file");
        let err = ensure_roster_dir(dir.path()).expect_err("a file is not the roster folder");
        assert!(err.contains("real directory"), "{err}");
        assert!(write_roster(dir.path(), None).is_err());

        let file_root = dir.path().join("file_root");
        std::fs::write(&file_root, "x").expect("write file_root");
        assert!(write_roster(&file_root, None).is_err());

        let bad_root = Path::new("invalid\0root");
        let err = ensure_roster_dir(bad_root).expect_err("invalid root");
        assert!(err.contains("cannot inspect bot_relay"), "{err}");

        #[cfg(windows)]
        {
            let link_root = tempfile::tempdir().expect("tempdir");
            let target = tempfile::tempdir().expect("target dir");
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link_root.path().join("bot_relay"))
                .arg(target.path())
                .status()
                .expect("spawn mklink /J");
            assert!(status.success(), "mklink /J failed");
            let err =
                write_roster(link_root.path(), None).expect_err("junction bot_relay must fail");
            assert!(err.contains("symlink"), "{err}");
            assert!(!target.path().join("roster.json").exists());
        }

        #[cfg(unix)]
        {
            let link_root = tempfile::tempdir().expect("tempdir");
            let target = tempfile::tempdir().expect("target dir");
            std::os::unix::fs::symlink(target.path(), link_root.path().join("bot_relay"))
                .expect("symlink bot_relay");
            let err =
                write_roster(link_root.path(), None).expect_err("symlinked bot_relay must fail");
            assert!(err.contains("symlink"), "{err}");
            assert!(!target.path().join("roster.json").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn create_private_refuses_a_symlink_to_an_existing_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("target.json");
        std::fs::write(&target, "{}").expect("write target");
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644))
            .expect("chmod target");
        let link = dir.path().join("roster.json");
        std::os::unix::fs::symlink(&target, &link).expect("symlink roster");
        assert!(create_private(&link).is_err(), "a symlink must be refused");
        let mode = std::fs::metadata(&target)
            .expect("target meta")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o644, "the link target's mode must not change");
    }
}
