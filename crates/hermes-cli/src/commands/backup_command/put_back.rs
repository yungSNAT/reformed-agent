// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! `/backup snapshot restore`: the checks, then staging and moving the files in.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::OpenFlags;

/// Held, in `state-snapshots`, for the length of a restore.
const RESTORE_LOCK: &str = ".restore.lock";
/// Written in the staging folder once every file is staged, before the first move.
const MOVING: &str = "moving";

use super::{
    confined, copy_db_file, db_into, gateway_owns, gateway_refusal, integrity, new_dirs, printable,
    private_dir, private_file, read_manifest, snapshot_ids, state_entries, Manifest, READ, RESTART,
    RESTORE_STAGING, SNAPSHOTS,
};

/// Exclusive restore lock held for the duration of a restore and explicitly unlocked on drop.
struct RestoreLock(File);

impl RestoreLock {
    fn acquire(root: &Path) -> Result<Self, String> {
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(confined(root, RESTORE_LOCK)?)
            .map_err(|e| format!("the restore lock could not be opened ({e})"))?;
        file.try_lock().map_err(|_| {
            "another restore of this home is running; nothing was changed".to_string()
        })?;
        Ok(Self(file))
    }
}

impl Drop for RestoreLock {
    fn drop(&mut self) {
        // Released here rather than on close, as a process started meanwhile can share the file.
        let _ = self.0.unlock();
    }
}

/// Restores every file a snapshot lists, or changes nothing. `id` must be one `list` shows, or
/// its number there. Every check runs first; then every file is staged (see [`stage`]), and only
/// when all are staged are they moved into the home, putting back what was moved if one fails.
pub(super) fn restore(home: &Path, id: &str) -> Result<String, String> {
    let root = confined(home, SNAPSHOTS)?;
    let ids = snapshot_ids(&root);
    let id = match id.parse::<usize>() {
        Ok(n) => ids.get(n.wrapping_sub(1)),
        Err(_) => ids.iter().find(|known| *known == id),
    }
    .ok_or_else(|| match id.parse::<usize>() {
        Ok(n) => format!("there is no snapshot number {n}"),
        Err(_) => format!("there is no snapshot '{id}'"),
    })?;
    // One restore per home at a time; the system drops the lock when the process ends.
    let _lock = RestoreLock::acquire(&root)?;
    restore_locked(home, &root, id)
}

/// [`restore`] once the id is known and the lock is held.
fn restore_locked(home: &Path, root: &Path, id: &str) -> Result<String, String> {
    if gateway_owns(home) {
        return Err(gateway_refusal(cfg!(unix)));
    }
    let snapshot = confined(root, id)?;
    let manifest = read_manifest(&snapshot)?;
    if manifest.files.is_empty() {
        return Err(format!("snapshot {} lists no files", printable(id)));
    }
    let entries = state_entries();
    let ctx = PlanContext {
        home,
        snapshot: &snapshot,
        manifest: &manifest,
        entries: &entries,
    };
    let mut plan = Vec::with_capacity(manifest.files.len());
    let mut seen = HashMap::new();
    for (key, &expected_size) in &manifest.files {
        plan.push(plan_entry(&ctx, &mut seen, key, expected_size)?);
    }
    for item in &plan {
        verify_planned_entry(item)?;
    }
    // Databases go last: putting one back is the move most likely to fail.
    plan.sort_by_key(|item| item.is_db);
    let staging = confined(root, RESTORE_STAGING)?;
    let cleanup_err = put_back_all(&plan, &staging)?;
    let mut out = format!(
        "Restored {} files from snapshot {}.",
        plan.len(),
        printable(id)
    );
    if let Some(err) = cleanup_err {
        out.push_str(&format!(
            "\nWarning: staging folder {} could not be removed ({err}); delete it before \
             restoring again.",
            staging.display()
        ));
    }
    out.push_str(&format!("\n{RESTART}"));
    Ok(out)
}

struct PlanContext<'a> {
    home: &'a Path,
    snapshot: &'a Path,
    manifest: &'a Manifest,
    entries: &'a [String],
}

/// Validates a single manifest entry against the snapshot and live home before staging.
fn plan_entry<'a>(
    ctx: &PlanContext<'_>,
    seen: &mut HashMap<String, &'a str>,
    key: &'a str,
    expected_size: u64,
) -> Result<RestoreItem, String> {
    let (src, dst) = (confined(ctx.snapshot, key)?, confined(ctx.home, key)?);
    let shown = printable(key);
    let rel = normalized_rel(key);
    let folded = folded_key(&dst);
    if let Some(first) = seen.insert(folded, key) {
        return Err(format!(
            "'{}' and '{shown}' name the same file",
            printable(first)
        ));
    }
    let under = |entry: &String| {
        rel.strip_prefix(entry.as_str())
            .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
    };
    if !ctx.entries.iter().any(under) {
        return Err(format!("'{shown}' is not a state file a snapshot holds"));
    }
    if !src.is_file() || fs::symlink_metadata(&dst).is_ok_and(|m| !m.is_file()) {
        return Err(format!(
            "'{shown}' is missing from the snapshot or is not a file in the home"
        ));
    }
    // `join_confined` refused links, so `is_file` sees the home's own entries.
    let mut parents = dst.ancestors().skip(1).take_while(|dir| *dir != ctx.home);
    if parents.any(Path::is_file) {
        return Err(format!(
            "'{shown}' needs a folder where the home has a file"
        ));
    }
    let expected_hash = integrity::expected_hash_for(&ctx.manifest.hashes, key)
        .map_err(|e| format!("'{shown}' failed integrity check ({e})"))?;
    let is_db = rel.ends_with(".db");
    Ok(RestoreItem {
        rel,
        shown,
        src,
        dst,
        is_db,
        expected_size,
        expected_hash: expected_hash.map(str::to_owned),
    })
}

/// Verifies database soundness and recorded size/SHA-256 integrity for a planned entry.
fn verify_planned_entry(item: &RestoreItem) -> Result<(), String> {
    if item.is_db {
        sound_db(&item.src).map_err(|e| {
            format!(
                "'{}' in the snapshot is not a sound database ({e})",
                item.shown
            )
        })?;
    }
    integrity::verify_file_integrity(&item.src, item.expected_size, item.expected_hash.as_deref())
        .map_err(|e| format!("'{}' failed integrity check ({e})", item.shown))
}

fn normalized_rel(key: &str) -> String {
    Path::new(key)
        .iter()
        .map(|c| c.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn folded_key(dst: &Path) -> String {
    let folded = dst.to_string_lossy().into_owned();
    #[cfg(any(windows, target_os = "macos"))]
    let folded = folded.to_lowercase();
    folded
}

/// `Ok` when a valid 100-byte SQLite header is present and SQLite's quick check passes on `path`.
fn sound_db(path: &Path) -> Result<(), String> {
    integrity::verify_sqlite_file_header(path)?;
    super::db_guard::verify_untrusted_sqlite_db(path)
}

/// One file a restore puts back: its manifest path, snapshot copy, home destination, type and
/// recorded integrity metadata.
pub(super) struct RestoreItem {
    pub(super) rel: String,
    pub(super) shown: String,
    pub(super) src: PathBuf,
    pub(super) dst: PathBuf,
    pub(super) is_db: bool,
    pub(super) expected_size: u64,
    pub(super) expected_hash: Option<String>,
}

/// Stages `plan` in `staging`, then moves it into the home. A failure whilst staging changes
/// nothing in the home; a failure whilst moving puts back what was already moved from the copies
/// kept in `staging/old/`. Only when that too fails does the staging folder stay, and the error
/// names the files left restored; later restores then refuse until the user removes it.
/// Returns any cleanup error if removing `staging` failed after all files were restored.
fn put_back_all(plan: &[RestoreItem], staging: &Path) -> Result<Option<io::Error>, String> {
    // A restore that was killed or could not undo itself leaves this folder. Without the marker
    // it stopped whilst staging, so `old/` holds only copies of live databases and the folder
    // goes; with it, `old/` may hold the only copy of a replaced file.
    let moving = fs::symlink_metadata(staging.join(MOVING));
    let began = !matches!(moving, Err(e) if e.kind() == io::ErrorKind::NotFound);
    if began && holds_files(&staging.join("old")) {
        return Err(format!(
            "an earlier restore did not finish, and {} may hold the only copies of files it \
             replaced. Put back any you need, delete {}, then restore again; nothing in the home \
             was changed",
            staging.join("old").display(),
            staging.display()
        ));
    }
    remove_staging(staging).map_err(|e| {
        format!(
            "an earlier staging folder {} could not be removed ({e}); delete it before restoring \
             again; nothing in the home was changed",
            staging.display()
        )
    })?;
    if let Err(e) = stage(plan, staging) {
        let msg = format!("{e}; nothing in the home was changed");
        return Err(finish_unchanged_error(staging, msg));
    }
    let mut made = Vec::new();
    for (n, item) in plan.iter().enumerate() {
        match move_one(item, staging) {
            Ok(dir) => made.push(dir),
            Err((e, undo)) => {
                return Err(rollback_moved_entries(plan, &made, n, staging, (e, undo)));
            }
        }
    }
    Ok(remove_staging(staging).err())
}

/// Rolls back entries already moved into the home after `plan[n]` failed, formatting the
/// operator error message and removing `staging` only when every rollback succeeded.
fn rollback_moved_entries(
    plan: &[RestoreItem],
    made: &[Option<PathBuf>],
    n: usize,
    staging: &Path,
    (e, undo): (io::Error, Option<io::Error>),
) -> String {
    let item = &plan[n];
    let stuck: Vec<_> = plan[..n]
        .iter()
        .zip(made)
        .rev()
        .filter(|(moved, dir)| undo_one(moved, staging, dir.as_deref()).is_err())
        .map(|(moved, _)| printable(&moved.rel))
        .collect();
    let rel = printable(&item.rel);
    let held = staging.join("old");
    let head = match undo {
        None if stuck.is_empty() => {
            let msg = format!(
                "'{rel}' could not be restored ({e}); the {n} files moved before it \
                 were put back, so nothing in the home was changed"
            );
            return finish_unchanged_error(staging, msg);
        }
        None => format!("'{rel}' could not be restored ({e})"),
        Some(u) if held.join(&item.rel).exists() => {
            format!("'{rel}' could not be restored ({e}) or put back ({u}), so the home has none")
        }
        Some(u) => format!(
            "'{rel}' could not be restored ({e}) or removed again ({u}), so the home \
             has one it did not have"
        ),
    };
    let tail = if stuck.is_empty() {
        String::new()
    } else {
        format!(
            ", and these restored files could not be put back: {}",
            stuck.join(", ")
        )
    };
    format!(
        "{head}{tail}. The home's earlier copies are kept in {}; delete {} once \
         nothing in it is needed, as restores refuse until then.",
        held.display(),
        staging.display()
    )
}

/// Removes `staging` and appends any cleanup failure to `msg`, keeping the report truthful.
fn finish_unchanged_error(staging: &Path, msg: String) -> String {
    match remove_staging(staging) {
        Ok(()) => msg,
        Err(cleanup) => format!(
            "{msg}, but staging folder {} could not be removed ({cleanup})",
            staging.display()
        ),
    }
}

/// Removes `staging` and its contents, deleting the [`MOVING`] marker last so an interrupted
/// cleanup never leaves staged files without the marker that guards recovery.
fn remove_staging(staging: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(staging) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() {
        return fs::remove_file(staging);
    }
    let mut moving = None;
    for entry in fs::read_dir(staging)? {
        let entry = entry?;
        let name = entry.file_name();
        let kind = entry.file_type()?;
        if name == MOVING {
            moving = Some((entry.path(), kind.is_dir()));
            continue;
        }
        remove_staging_entry(&entry.path(), &name.to_string_lossy(), kind.is_dir())?;
    }
    if let Some((path, is_dir)) = moving {
        remove_staging_entry(&path, MOVING, is_dir)?;
    }
    fs::remove_dir(staging)
}

fn remove_staging_entry(path: &Path, name: &str, is_dir: bool) -> io::Result<()> {
    fault("cleanup", name)?;
    if is_dir {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Whether `dir` holds anything but folders; a folder that cannot be read counts as holding files.
fn holds_files(dir: &Path) -> bool {
    match fs::read_dir(dir) {
        Err(e) => e.kind() != io::ErrorKind::NotFound,
        Ok(entries) => entries
            .flatten()
            .any(|e| !e.file_type().is_ok_and(|t| t.is_dir()) || holds_files(&e.path())),
    }
}

/// Copies each snapshot file to `staging/new/<rel>`, owner-only whilst verifying its recorded
/// size and SHA-256 digest, and copies each live database it replaces to `staging/old/<rel>`,
/// so every copy that can fail runs before the home changes; then writes the [`MOVING`] marker,
/// which tells a later restore that the home may have changed.
pub(super) fn stage(plan: &[RestoreItem], staging: &Path) -> Result<(), String> {
    for item in plan {
        let new = staging.join("new").join(&item.rel);
        let old = staging.join("old").join(&item.rel);
        fault("stage", &item.rel)
            .and_then(|()| private_dir(old.parent().unwrap_or(&old)))
            .and_then(|()| {
                integrity::copy_and_verify_staged(
                    &item.src,
                    &new,
                    item.expected_size,
                    item.expected_hash.as_deref(),
                )
            })
            .and_then(|()| {
                if item.is_db {
                    sound_db(&new).map_err(io::Error::other)?;
                }
                Ok(())
            })
            .and_then(|()| {
                if item.is_db && item.dst.exists() {
                    copy_db_file(&item.dst, &old)
                } else {
                    Ok(())
                }
            })
            .map_err(|e| format!("'{}' could not be staged ({e})", printable(&item.rel)))?;
    }
    fault("stage", MOVING)
        .and_then(|()| File::create(staging.join(MOVING))?.sync_all())
        .map_err(|e| format!("the restore could not begin ({e})"))
}

/// Moves one staged file into the home: a plain file by rename, after moving the home's copy to
/// `staging/old/`; a database through SQLite's backup API into the live file, which on Unix is
/// opened without following a link and, when new, is created owner-only. Returns the highest
/// folder it had to create. On failure it undoes its own change and returns both errors, the
/// second only when that undo failed too.
fn move_one(
    item: &RestoreItem,
    staging: &Path,
) -> Result<Option<PathBuf>, (io::Error, Option<io::Error>)> {
    let rel = &item.rel;
    let dst = &item.dst;
    let db = item.is_db;
    let (new, old) = (staging.join("new").join(rel), staging.join("old").join(rel));
    // Only another key the disk treats as this name (case or Unicode forms) has put a file here;
    // moving this one aside would overwrite that key's kept original.
    if !db && fs::symlink_metadata(&old).is_ok() {
        let e = "another manifest path names the same file";
        return Err((io::Error::new(io::ErrorKind::AlreadyExists, e), None));
    }
    let made = dst
        .ancestors()
        .skip(1)
        .take_while(|dir| !dir.exists())
        .last();
    let made = made.map(Path::to_path_buf);
    let existed = dst.exists();
    let moved = new_dirs(dst.parent().unwrap_or(dst))
        .and_then(|()| match (db, existed) {
            (true, false) => private_file(dst).map(drop),
            (false, true) => fs::rename(dst, &old),
            _ => Ok(()),
        })
        .and_then(|()| fault("move", rel))
        .and_then(|()| {
            if db {
                db_into(&new, READ, dst, live_flags())
            } else {
                fs::rename(&new, dst)
            }
        });
    if let Err(e) = moved {
        // A failed backup step leaves the live database as it was; anything else goes back.
        let undone = fault("undo", rel).and_then(|()| match (db, existed) {
            (false, true) if old.exists() => fs::rename(&old, dst),
            (_, false) if dst.exists() => fs::remove_file(dst),
            _ => Ok(()),
        });
        remove_made(dst, made.as_deref());
        return Err((e, undone.err()));
    }
    Ok(made)
}

/// Puts back what [`move_one`] replaced: the home's earlier copy, or no file where there was none.
fn undo_one(item: &RestoreItem, staging: &Path, made: Option<&Path>) -> io::Result<()> {
    let rel = &item.rel;
    let dst = &item.dst;
    fault("undo", rel)?;
    let old = staging.join("old").join(rel);
    let undone = match (old.exists(), item.is_db) {
        (false, _) => fs::remove_file(dst),
        (true, false) => fs::rename(&old, dst),
        (true, true) => db_into(&old, READ, dst, live_flags()),
    };
    remove_made(dst, made);
    undone
}

/// How a live database is opened to be written: read-write and, on Unix, never through a link.
fn live_flags() -> OpenFlags {
    OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW
}

/// Removes the empty folders from `dst`'s parent up to `top`, the highest one a move created.
fn remove_made(dst: &Path, top: Option<&Path>) {
    let Some(top) = top else { return };
    for dir in dst.ancestors().skip(1) {
        let _ = fs::remove_dir(dir);
        if dir == top {
            break;
        }
    }
}

#[cfg(test)]
thread_local! {
    /// `(step, file)` pairs a test makes fail: `stage`, `move`, `undo` or `cleanup`.
    pub(super) static FAULTS: std::cell::RefCell<Vec<(&'static str, String)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Fails `step` for `rel` when a test asked for it; always `Ok` outside tests.
fn fault(step: &str, rel: &str) -> io::Result<()> {
    #[cfg(test)]
    if FAULTS.with_borrow(|faults| faults.iter().any(|(s, r)| *s == step && r == rel)) {
        return Err(io::Error::other("injected fault"));
    }
    let _ = (step, rel);
    Ok(())
}

#[cfg(test)]
mod tests;
