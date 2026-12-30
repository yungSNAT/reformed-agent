// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! One preview per window process. Only the bundled engine reads the migration
//! format and writes the profile. No caller supplies a destination or an apply command.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager, Runtime};

use super::{Config, launch};
use crate::state::{AppState, profile, user_home_dir};

#[cfg(test)]
#[path = "migration_tests.rs"]
mod tests;

const MISSING: &str = "No Hermes home was found in that folder.";
const CHANGED: &str =
    "The files changed after the list was made. Choose ‘See what would be copied’ again.";
const FAILED: &str = "The migration could not finish. Check the folders and try again.";

#[derive(Default)]
pub(crate) struct Migration(Mutex<Option<Plan>>);

struct Plan {
    id: String,
    from: PathBuf,
    config: Config,
    snapshot: [u8; 32],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Preview {
    from: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Apply {
    plan_id: String,
}

fn source(from: Option<&str>) -> Result<PathBuf, String> {
    let home = user_home_dir();
    let path = if let Some(raw) = from {
        profile::expand_home_spelling_with(raw, &|_| None, &home)
    } else {
        let mut name = std::ffi::OsString::from(if cfg!(windows) { "hermes" } else { ".hermes" });
        name.push(std::env::var_os("HERMES_DATA_DIR_SUFFIX").unwrap_or_default());
        #[cfg(windows)]
        let home = std::env::var_os("LOCALAPPDATA")
            .map_or_else(|| home.join("AppData/Local"), PathBuf::from);
        home.join(name)
    };
    if !path.is_absolute() || !path.is_dir() || path.to_string_lossy().contains(['\n', '\r']) {
        return Err(MISSING.into());
    }
    Ok(path)
}

fn snapshot(from: &Path, to: &Path) -> Result<[u8; 32], String> {
    if !from.is_dir() {
        return Err(MISSING.into());
    }
    let mut digest = Sha256::new();
    let from = from.canonicalize().map_err(|_| MISSING)?;
    let to = to.canonicalize().map_err(|_| CHANGED)?;
    stamp_inputs(&from, &to, &mut digest).map_err(|_| FAILED)?;
    Ok(digest.finalize().into())
}

// Hash only the files the engine considers. Skip links and special files as
// migrate does. A profile's live gateway logs are not migration inputs.
fn stamp_inputs(from: &Path, to: &Path, digest: &mut Sha256) -> io::Result<()> {
    let mut record =
        |root: &Path, name: &str, contents| stamp(&root.join(name), digest, 0, contents);
    // Existing targets are never replaced. Check metadata without reading either
    // copy. Scripts can also affect conversion of scheduled jobs.
    for name in [
        "config.yaml",
        ".env",
        "SOUL.md",
        "memories",
        "skills",
        "plugins",
        "scripts",
    ] {
        let exists = record(to, name, false)?;
        record(from, name, !exists || name == "scripts")?;
    }
    for (root, name) in [
        (from, "auth.json"),
        (from, "mcp_servers.json"),
        (to, "mcp_servers.json"),
    ] {
        record(root, name, false)?;
    }
    let db = record(to, "sessions.db", false)?;
    let sessions = record(to, "sessions", false)?;
    record(to, "sessions.db-wal", false)?;
    for name in ["state.db", "state.db-wal"] {
        record(from, name, !db && !sessions)?;
    }
    for root in [from, to] {
        record(root, "cron", true)?;
    }
    Ok(())
}

fn sorted_entries(folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut entries = fs::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort();
    Ok(entries)
}

fn stamp(path: &Path, digest: &mut Sha256, depth: usize, contents: bool) -> io::Result<bool> {
    if depth > 128 {
        return Err(io::Error::other("Folder nesting is too deep."));
    }
    let name = path.as_os_str().as_encoded_bytes();
    digest.update(name.len().to_le_bytes());
    digest.update(name);
    let meta = match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            digest.update([0]);
            return Ok(false);
        }
        result => result?,
    };
    if !contents || meta.is_file() {
        digest.update([2, u8::from(meta.is_dir()), u8::from(meta.is_file())]);
        digest.update(meta.len().to_le_bytes());
        digest.update(format!("{:?}{:?}", meta.modified()?, meta.permissions()));
        if contents {
            io::copy(&mut fs::File::open(path)?, digest)?;
        }
    } else if meta.is_dir() {
        digest.update([1]);
        for entry in sorted_entries(path)? {
            stamp(&entry, digest, depth + 1, true)?;
        }
    } else {
        digest.update([3]);
    }
    Ok(true)
}

fn report(config: &Config, from: &Path, apply: bool) -> Result<(Vec<String>, bool), String> {
    let mut command = launch::command(config, &["migrate", "--into-existing", "--from"]);
    command.arg(from).arg("--to").arg(&config.home);
    if apply {
        command.arg("--apply");
    }
    let output = command.output().map_err(|_| FAILED)?;
    // Never return diagnostics, environment values or an unexpected engine response.
    let text = String::from_utf8(output.stdout).map_err(|_| FAILED)?;
    let mut lines = text.lines();
    if lines.next() != Some(format!("Hermes home: {}", from.display()).as_str())
        || lines.next()
            != Some(format!("Reformed home: {} (existing)", config.home.display()).as_str())
    {
        return Err(FAILED.into());
    }
    let mut lines: Vec<_> = lines.map(str::to_owned).collect();
    if !apply
        && lines.last().is_some_and(|line| {
            line == "Dry run: nothing was written. Run again with --apply to migrate."
        })
    {
        lines.pop();
    }
    Ok((lines, !output.status.success()))
}

fn has_work(line: &str) -> bool {
    if let Some(jobs) = line.strip_prefix("cron/jobs.json: ") {
        return jobs
            .split_once(" jobs to write paused")
            .is_some_and(|(n, _)| n.parse::<usize>().is_ok_and(|n| n > 0));
    }
    !line.starts_with(' ')
        && line
            .split_once(": ")
            .is_some_and(|(_, action)| action.starts_with("to copy"))
}

impl Migration {
    fn preview(&self, config: Config, from: PathBuf, id: String) -> Result<Value, String> {
        let mut slot = self
            .0
            .try_lock()
            .map_err(|_| "Another migration is in progress.")?;
        *slot = None;
        let target = config.home.canonicalize().map_err(|_| FAILED)?;
        let origin = from.canonicalize().map_err(|_| MISSING)?;
        if origin.starts_with(&target) || target.starts_with(&origin) {
            return Err("Choose separate folders for Hermes and Reformed.".to_owned());
        }
        let before = snapshot(&from, &config.home)?;
        let (lines, failed) = report(&config, &from, false)?;
        let actionable = !failed && lines.iter().any(|line| has_work(line));
        let result = json!({"from":from, "to":config.home, "lines":lines, "failed":failed,
            "plan_id":actionable.then_some(&id)});
        if actionable {
            if snapshot(&from, &config.home)? != before {
                return Err("The files changed. Choose ‘See what would be copied’ again.".into());
            }
            *slot = Some(Plan {
                id,
                from,
                config,
                snapshot: before,
            });
        }
        Ok(result)
    }

    fn apply(&self, id: &str) -> Result<Value, String> {
        let mut slot = self
            .0
            .try_lock()
            .map_err(|_| "Another migration is in progress.")?;
        let plan = slot
            .take_if(|p| p.id == id)
            .ok_or("Choose ‘See what would be copied’ again before copying.")?;
        if snapshot(&plan.from, &plan.config.home)? != plan.snapshot {
            return Err(CHANGED.into());
        }
        // The gateway opens the store per operation. The engine skips any existing
        // store and publishes a new one with a no-clobber link, never a replacement.
        let (lines, failed) = report(&plan.config, &plan.from, true)?;
        Ok(json!({"lines":lines, "failed":failed}))
    }
}

pub(crate) async fn plan<R: Runtime>(app: AppHandle<R>, args: Preview) -> Result<Value, String> {
    plan_with_discovery(app, args, Config::discover).await
}

async fn plan_with_discovery<R: Runtime>(
    app: AppHandle<R>,
    args: Preview,
    discover: impl FnOnce(&Path) -> Result<Config, String> + Send + 'static,
) -> Result<Value, String> {
    tokio::task::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let from = source(args.from.as_deref())?;
        let home = state.home_dir().ok_or("Choose a Reformed profile first.")?;
        let config = discover(&home)?;
        app.state::<Migration>()
            .preview(config, from, state.next_op_id("migration"))
    })
    .await
    .map_err(|_| FAILED)?
}

pub(crate) async fn apply<R: Runtime>(app: AppHandle<R>, args: Apply) -> Result<Value, String> {
    tokio::task::spawn_blocking(move || app.state::<Migration>().apply(&args.plan_id))
        .await
        .map_err(|_| FAILED)?
}
