// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! The profile's mandatory tool guard, `security.tool_guard` in `config.yaml`.
//!
//! When a profile names a guard, every local `terminal` command, `write_file`
//! and `patch` asks it first, where the command runs or the file is written.
//! The guard speaks Claude Code's PreToolUse hook format, as `guard.exe` does.
//! A command goes as a `Bash` event. A file edit goes as a Codex `apply_patch`
//! event (`--codex`) with one header for the path and one for where it lands
//! once links are followed, because that route also refuses secrets.
//!
//! Exit 0 with no output allows, and a deny carries its reason. Anything else
//! refuses the call: a missing or crashing guard, a timeout, an unreadable
//! answer, or a profile config that cannot be read. Cron scripts ask as commands.
//!
//! A guard the administrator names in the managed scope's `config.yaml` comes
//! before the profile's.
//!
//! The first clean read from the profile config is kept until the process
//! exits, including when no guard is configured, so a rewrite mid-run cannot
//! add, remove or replace a guard. An unreadable or invalid profile config
//! refuses the call without pinning, and a guard added to the managed scope
//! still governs.

use std::fmt::Display;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::json;

use crate::config::ToolGuardConfig;
use crate::loader::skip_byte_order_mark;

mod exec_guard;

/// Asks the profile's guard about a shell command that will run in `cwd`.
pub async fn check_command(command: &str, cwd: &Path) -> Result<(), String> {
    ask_command(profile_guard().await?, command, cwd).await
}

/// Asks the profile's guard about a write to `path`. A relative path is
/// judged against this process's folder, where the write would land.
pub async fn check_write(path: &Path) -> Result<(), String> {
    ask_write(profile_guard().await?, path).await
}

/// The profile folder, fixed at first use, so a later change to the home
/// variables in this process cannot move the guard's config.
fn profile_home() -> &'static Path {
    static HOME: OnceLock<PathBuf> = OnceLock::new();
    HOME.get_or_init(crate::paths::hermes_home)
}

/// The guard in force for this process's profile.
async fn profile_guard() -> Result<Option<&'static ToolGuardConfig>, String> {
    static PINS: OnceLock<Pins> = OnceLock::new();
    PINS.get_or_init(Pins::default)
        .guard(crate::managed_scope_dir().as_deref(), profile_home())
        .await
}

/// The first clean read from each scope, kept until the process exits. A
/// profile read that finds no guard is pinned too, so a mid-run rewrite of
/// `config.yaml` cannot inject one; an unreadable or invalid profile config
/// refuses without pinning. The managed config is read on each call until it
/// names a guard, so an administrator's guard governs even after the profile's
/// was pinned.
#[derive(Default)]
struct Pins {
    managed: OnceLock<ToolGuardConfig>,
    profile: OnceLock<Option<ToolGuardConfig>>,
}

fn managed_guard(dir: &Path) -> Result<Option<ToolGuardConfig>, String> {
    let config = crate::managed_config::managed_config_yaml(dir)
        .map_err(|e| undecided(format!("the managed config could not be used ({e})")))?;
    config
        .as_ref()
        .map(guard_named_in)
        .transpose()
        .map(Option::flatten)
}

impl Pins {
    async fn guard(
        &self,
        managed: Option<&Path>,
        home: &Path,
    ) -> Result<Option<&ToolGuardConfig>, String> {
        if let Some(guard) = self.managed.get() {
            return Ok(Some(guard));
        }
        if let Some(read) = managed.map(managed_guard).transpose()?.flatten() {
            return Ok(Some(self.managed.get_or_init(|| read)));
        }
        if self.profile.get().is_some() {
            return Ok(self.pinned());
        }
        let read = guard_in(&home.join("config.yaml")).await?;
        let _ = self.profile.set(read);
        // A managed guard another call pinned during this read governs.
        Ok(self.pinned())
    }

    fn pinned(&self) -> Option<&ToolGuardConfig> {
        self.managed
            .get()
            .or_else(|| self.profile.get().and_then(Option::as_ref))
    }
}

async fn ask_command(
    guard: Option<&ToolGuardConfig>,
    command: &str,
    cwd: &Path,
) -> Result<(), String> {
    let Some(guard) = guard else {
        return Ok(());
    };
    check_form(cwd)?;
    let cwd = folder(&absolute(cwd)?)?;
    exec_guard::ask(guard, false, &event("Bash", command, &cwd)).await
}

fn append_landing_header(headers: &mut String, target: &str, landed: Option<&Path>) {
    if let Some(real) = landed.map(plain).filter(|real| real != target) {
        headers.push_str("*** Update File: ");
        headers.push_str(&real);
        headers.push('\n');
    }
}

async fn ask_write(guard: Option<&ToolGuardConfig>, path: &Path) -> Result<(), String> {
    let Some(guard) = guard else {
        return Ok(());
    };
    // shortcut: the path is judged, then written separately, so a link swapped
    // in between can redirect the write. Closing that needs the writers to open
    // the file first and judge the handle's final path.
    check_form(path)?;
    let target = plain(&absolute(path)?);
    let mut headers = format!("*** Update File: {target}\n");
    let lookup = Duration::from_secs(guard.timeout_secs);
    let landed = tokio::time::timeout(lookup, landing(Path::new(&target)))
        .await
        .map_err(|_| undecided("the path could not be followed in time"))??;
    append_landing_header(&mut headers, &target, landed.as_deref());
    let cwd = folder(&absolute(Path::new("."))?)?;
    exec_guard::ask(guard, true, &event("apply_patch", &headers, &cwd)).await
}

fn undecided(why: impl Display) -> String {
    format!("The tool guard refused the call: {why}.")
}

/// The guard the profile's `config.yaml` names. A config that exists but cannot
/// be read refuses, as it may name a guard.
async fn guard_in(path: &Path) -> Result<Option<ToolGuardConfig>, String> {
    let name = "the profile config";
    let text = match tokio::fs::read_to_string(path).await {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(undecided(format!("{name} could not be read ({e})"))),
    };
    let mut config: serde_yaml::Value = serde_yaml::from_str(skip_byte_order_mark(&text))
        .map_err(|e| undecided(format!("{name} could not be parsed ({e})")))?;
    apply_merges_bounded(&mut config).map_err(undecided)?;
    crate::loader::expand_env_vars_in_yaml(&mut config);
    guard_named_in(&config)
}

const MAX_MERGE_DEPTH: usize = 16;

/// Expands YAML merge keys (`<<:`) bottom-up to a bounded depth so nested
/// merge operands resolve before outer sequence entries combine.
pub(crate) fn apply_merges_bounded(value: &mut serde_yaml::Value) -> Result<(), String> {
    apply_merges_within(value, MAX_MERGE_DEPTH)
}

fn apply_merges_within(value: &mut serde_yaml::Value, remaining: usize) -> Result<(), String> {
    match value {
        serde_yaml::Value::Mapping(map) => {
            let has_merge = map.contains_key("<<");
            let child_budget = if has_merge {
                remaining
                    .checked_sub(1)
                    .ok_or_else(|| "config merge depth exceeded limit".to_string())?
            } else {
                remaining
            };
            for child in map.values_mut() {
                apply_merges_within(child, child_budget)?;
            }
            if has_merge {
                value
                    .apply_merge()
                    .map_err(|e| format!("config merge failed ({e})"))?;
            }
            Ok(())
        }
        serde_yaml::Value::Sequence(seq) => {
            for item in seq.iter_mut() {
                apply_merges_within(item, remaining)?;
            }
            Ok(())
        }
        serde_yaml::Value::Tagged(tagged) => apply_merges_within(&mut tagged.value, remaining),
        _ => Ok(()),
    }
}

fn extract_raw_tool_guard(
    config: &serde_yaml::Value,
) -> Result<Option<&serde_yaml::Value>, String> {
    match config {
        serde_yaml::Value::Null => Ok(None),
        serde_yaml::Value::Mapping(map) => match map.get("security") {
            None | Some(serde_yaml::Value::Null) => Ok(None),
            Some(serde_yaml::Value::Mapping(security)) => match security.get("tool_guard") {
                None | Some(serde_yaml::Value::Null) => Ok(None),
                Some(value) => Ok(Some(value)),
            },
            Some(_) => Err("security must be a YAML mapping".into()),
        },
        _ => Err("config must be a YAML mapping".into()),
    }
}

/// The raw `security.tool_guard` YAML value from `text`, without expanding
/// `${VAR}` references, so file-write guards can detect any change to it.
pub fn raw_tool_guard(text: &str) -> Result<Option<serde_yaml::Value>, String> {
    let mut config: serde_yaml::Value = serde_yaml::from_str(skip_byte_order_mark(text))
        .map_err(|e| format!("config could not be parsed ({e})"))?;
    apply_merges_bounded(&mut config)?;
    Ok(extract_raw_tool_guard(&config)?.cloned())
}

/// The guard a config names, read without the rest of the config so an
/// unrelated setting cannot switch it off. `${VAR}` references are expanded
/// first, as `load_config` does. The administrator's guard (the managed
/// scope's) is used whole; the profile's applies only when it names none.
fn guard_named_in(config: &serde_yaml::Value) -> Result<Option<ToolGuardConfig>, String> {
    match extract_raw_tool_guard(config).map_err(undecided)? {
        None => Ok(None),
        Some(guard) => serde_yaml::from_value(guard.clone())
            .map(Some)
            .map_err(|e| undecided(format!("security.tool_guard is invalid ({e})"))),
    }
}

fn absolute(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path)
        .map_err(|e| undecided(format!("the path could not be resolved ({e})")))
}

#[cfg(any(windows, test))]
fn is_drive_path(text: &str) -> bool {
    matches!(text.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
}

/// `\\?\C:\x` names `C:\x`. `canonicalize` gives this form, and the cron
/// runner passes it on as `TERMINAL_CWD`.
#[cfg(any(windows, test))]
fn without_verbatim_drive(text: &str) -> &str {
    text.strip_prefix("\\\\?\\")
        .filter(|rest| matches!(rest.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic()))
        .unwrap_or(text)
}

/// A path as the guard is told it: on Windows, `\\?\C:\x` becomes `C:\x`.
fn plain(path: &Path) -> String {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    let text = without_verbatim_drive(&text);
    text.to_string()
}

/// The event's working folder. On Windows `guard.exe` judges relative paths
/// only against a drive folder, and allows without one.
fn folder(cwd: &Path) -> Result<String, String> {
    let text = cwd
        .to_str()
        .ok_or_else(|| undecided("the working folder is not valid Unicode"))?;
    #[cfg(windows)]
    let text = without_verbatim_drive(text);
    #[cfg(windows)]
    if !is_drive_path(text) {
        return Err(undecided("the working folder has no drive letter"));
    }
    Ok(text.to_string())
}

#[cfg(any(windows, test))]
fn check_windows_form(path: &str) -> Result<(), String> {
    let text = without_verbatim_drive(path);
    let slashes = text.replace('\\', "/");
    if ["//?/", "//./", "/??/"]
        .iter()
        .any(|prefix| slashes.starts_with(prefix))
    {
        return Err(undecided("the path is a device path"));
    }
    if matches!(text.as_bytes(), [drive, b':', rest @ ..]
        if drive.is_ascii_alphabetic() && !matches!(rest.first(), Some(b'\\' | b'/')))
    {
        return Err(undecided(
            "the path is relative to a drive's current folder",
        ));
    }
    // `.env::$DATA` writes `.env`, and no file name can hold a colon.
    let after_drive = if is_drive_path(text) {
        &text[2..]
    } else {
        text
    };
    if after_drive.contains(':') {
        return Err(undecided("the path names a file stream"));
    }
    Ok(())
}

/// Forms the guard would pass but cannot place, or that it is unsafe to look
/// up. Checked before `absolute`, which turns `\??\C:\x` into `C:\??\C:\x`.
fn check_form(path: &Path) -> Result<(), String> {
    let text = path
        .to_str()
        .ok_or_else(|| undecided("the path is not valid Unicode"))?;
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(undecided("the path has a control character"));
    }
    #[cfg(windows)]
    check_windows_form(text)?;
    Ok(())
}

fn join_landing_tail(real: PathBuf, path: &Path, ancestor: &Path) -> Result<PathBuf, String> {
    let rest = path.strip_prefix(ancestor).map_err(undecided)?;
    if rest.as_os_str().is_empty() {
        Ok(real)
    } else {
        Ok(real.join(rest))
    }
}

/// Where a write to `path` lands: its deepest existing part with links and
/// 8.3 names followed, plus the rest. A path written as UNC is not looked up,
/// as that would send this account's credentials to the server; a mapped
/// drive or a link to a share still is. A link to nothing is refused, as the
/// write would go through it to wherever it points.
async fn landing(path: &Path) -> Result<Option<PathBuf>, String> {
    #[cfg(windows)]
    if plain(path).replace('\\', "/").starts_with("//") {
        return Ok(None);
    }
    for part in path.ancestors() {
        match tokio::fs::canonicalize(part).await {
            Ok(real) => return Ok(Some(join_landing_tail(real, path, part)?)),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if tokio::fs::symlink_metadata(part).await.is_ok() {
                    return Err(undecided("the path has a link that leads nowhere"));
                }
            }
            Err(e) => return Err(undecided(format!("the path could not be followed ({e})"))),
        }
    }
    Err(undecided("no part of the path exists"))
}

fn event(tool: &str, command: &str, cwd: &str) -> String {
    json!({
        "hook_event_name": "PreToolUse",
        "tool_name": tool,
        "tool_input": { "command": command },
        "cwd": cwd,
    })
    .to_string()
}

#[cfg(test)]
mod tests;
