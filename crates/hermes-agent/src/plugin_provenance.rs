//! Provenance of plugin bundles: where each came from, the commit installed and
//! a fingerprint of its files. `hermes plugins install` records what it
//! installed and `hermes plugins record` pins what is on disk; `update` records
//! again only a plugin already recorded. `hermes plugins list` and `verify`,
//! and the discovery functions in `plugins.rs`, check each plugin.
//!
//! The record is `<HERMES_HOME>/plugin-provenance.json`, keyed by the plugin
//! folder's path. Nothing is read from a recorded key, source or subfolder: a
//! key is only tested for existence, and only when it lies directly inside a
//! plugin folder being scanned.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Record file name inside the Hermes home.
pub const RECORD_FILE: &str = "plugin-provenance.json";
/// Setting that makes discovery load only recorded plugins whose files match
/// the record, and nothing while the record cannot be read.
pub const STRICT_ENV: &str = "HERMES_REQUIRE_RECORDED_PLUGINS";
const RECORD_VERSION: u32 = 1;
const FINGERPRINT_TAG: &[u8] = b"reformed-agent plugin fingerprint v1\0";
/// Files a file manager or the system leaves in any folder; they hold no code.
const LITTER: &[&str] = &[".DS_Store", "Thumbs.db", "desktop.ini"];

/// What was recorded for one plugin folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvenanceEntry {
    pub name: String,
    /// Repository URL, or the absolute path of a plugin recorded in place.
    pub source: String,
    #[serde(default)]
    pub commit: Option<String>,
    /// Folder inside the source that holds the plugin; none for the root.
    #[serde(default)]
    pub subfolder: Option<String>,
    pub recorded_at: String,
    pub fingerprint: String,
    /// A plugin developed in place: edits keep it loading unless the strict
    /// setting is on.
    #[serde(default)]
    pub local: bool,
}

/// The whole record file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProvenanceRecord {
    pub version: u32,
    pub plugins: BTreeMap<String, ProvenanceEntry>,
}

/// The record as read; `Err` says why it cannot be used.
pub type LoadedRecord = Result<ProvenanceRecord, String>;

/// A plugin's provenance state at discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginState {
    Verified,
    Changed,
    Local,
    LocalEdited,
    Unrecorded,
    /// Recorded, but its folder is gone.
    Missing,
    RecordUnreadable(String),
}

impl PluginState {
    pub fn label(&self) -> &'static str {
        match self {
            PluginState::Verified => "verified",
            PluginState::Changed => "changed",
            PluginState::Local => "local",
            PluginState::LocalEdited => "local-edited",
            PluginState::Unrecorded => "unrecorded",
            PluginState::Missing => "missing",
            PluginState::RecordUnreadable(_) => "record-unreadable",
        }
    }

    /// Whether discovery may load a plugin in this state. With `strict` (the
    /// [`STRICT_ENV`] setting) only a recorded plugin whose files match loads.
    pub fn loads(&self, strict: bool) -> bool {
        match self {
            PluginState::Verified | PluginState::Local => true,
            PluginState::Changed | PluginState::Missing => false,
            _ => !strict,
        }
    }
}

/// A plugin's state with the entry it was checked against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provenance {
    pub state: PluginState,
    pub entry: Option<ProvenanceEntry>,
}

impl Provenance {
    /// One line for listings and warnings about the plugin called `name`.
    pub fn describe(&self, name: &str) -> String {
        let origin = self.entry.as_ref().map_or(String::new(), |entry| {
            let commit = entry
                .commit
                .as_deref()
                .map_or(String::new(), |commit| format!(" @ {}", &commit[..8]));
            format!("; from {}{commit}", entry.source)
        });
        let label = self.state.label();
        let name = command_word(name);
        match &self.state {
            PluginState::Changed => format!(
                "{label}{origin}; files differ from the record, not loaded; review them, then run `hermes plugins record {name}`"
            ),
            PluginState::Missing => format!(
                "{label}{origin}; the recorded folder is gone; reinstall it, or run `hermes plugins remove {name}` to drop its record"
            ),
            PluginState::Unrecorded => {
                format!("{label}; not verified; run `hermes plugins record {name}` to record it")
            }
            PluginState::RecordUnreadable(reason) => format!("{label} ({reason}); not verified"),
            _ => format!("{label}{origin}"),
        }
    }
}

/// `name` as one shell word: a plain name as it is, anything else quoted with
/// control characters escaped.
fn command_word(name: &str) -> String {
    let plain = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));
    if plain {
        name.to_string()
    } else {
        format!("{name:?}")
    }
}

/// Whether the [`STRICT_ENV`] setting is on.
pub fn strict() -> bool {
    hermes_config::env_var_enabled(STRICT_ENV)
}

/// Path of the record file for a Hermes home.
pub fn record_path(hermes_dir: &Path) -> PathBuf {
    hermes_dir.join(RECORD_FILE)
}

/// Read and validate the record. A missing file is an empty record.
pub fn load(hermes_dir: &Path) -> LoadedRecord {
    let path = record_path(hermes_dir);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ProvenanceRecord {
                version: RECORD_VERSION,
                plugins: BTreeMap::new(),
            })
        }
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    let record: ProvenanceRecord = serde_json::from_str(&text)
        .map_err(|error| format!("cannot parse {}: {error}", path.display()))?;
    validate(&record).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(record)
}

/// Check one plugin folder, whose manifest calls it `name`, against the record.
pub fn check(record: &LoadedRecord, plugin_dir: &Path, name: &str) -> Provenance {
    let record = match record {
        Ok(record) => record,
        Err(reason) => {
            return Provenance {
                state: PluginState::RecordUnreadable(reason.clone()),
                entry: None,
            }
        }
    };
    let Some(entry) = record.plugins.get(&key(plugin_dir)) else {
        // A recorded plugin moved to another folder beside it stays refused.
        let root = plugin_dir.parent().unwrap_or(plugin_dir);
        let moved = gone(record, root).find(|(_, entry)| entry.name == name);
        return Provenance {
            state: if moved.is_some() {
                PluginState::Changed
            } else {
                PluginState::Unrecorded
            },
            entry: moved.map(|(_, entry)| entry.clone()),
        };
    };
    // Files that cannot be read count as changed.
    let matches = fingerprint(plugin_dir).is_ok_and(|found| found == entry.fingerprint);
    let state = match (entry.local, matches) {
        (false, true) => PluginState::Verified,
        (false, false) => PluginState::Changed,
        (true, true) => PluginState::Local,
        (true, false) => PluginState::LocalEdited,
    };
    Provenance {
        state,
        entry: Some(entry.clone()),
    }
}

/// Recorded plugins directly inside `root` whose folder is gone.
pub fn missing(record: &LoadedRecord, root: &Path) -> Vec<(PathBuf, ProvenanceEntry)> {
    record.as_ref().map_or_else(
        |_| Vec::new(),
        |record| {
            gone(record, root)
                .map(|(folder, entry)| (PathBuf::from(folder), entry.clone()))
                .collect()
        },
    )
}

fn gone<'a>(
    record: &'a ProvenanceRecord,
    root: &Path,
) -> impl Iterator<Item = (&'a String, &'a ProvenanceEntry)> + 'a {
    let root = PathBuf::from(root_key(root));
    record.plugins.iter().filter(move |(folder, _)| {
        let folder = Path::new(folder.as_str());
        folder.parent() == Some(root.as_path()) && !folder.exists()
    })
}

/// Record a plugin folder's current files. `source` defaults to the folder's
/// absolute path; a user name or password in it is dropped. The record of a
/// plugin of the same name whose folder beside this one is gone is dropped:
/// this one replaces it.
pub fn record(
    hermes_dir: &Path,
    plugin_dir: &Path,
    name: &str,
    source: Option<&str>,
    commit: Option<&str>,
    local: bool,
) -> Result<ProvenanceEntry, String> {
    let entry = ProvenanceEntry {
        name: name.to_string(),
        source: source.map_or_else(
            || lexical(plugin_dir).to_string_lossy().into_owned(),
            without_credentials,
        ),
        commit: commit.map(str::to_string),
        subfolder: None,
        recorded_at: jiff::Timestamp::now().to_string(),
        fingerprint: fingerprint(plugin_dir)
            .map_err(|error| format!("cannot fingerprint {}: {error}", plugin_dir.display()))?,
        local,
    };
    let root = plugin_dir.parent().unwrap_or(plugin_dir);
    change_record(hermes_dir, |record| {
        drop_gone(record, root, name);
        record.plugins.insert(key(plugin_dir), entry.clone());
        true
    })?;
    Ok(entry)
}

/// Drop the record of each plugin called `name`, ignoring ASCII case, whose
/// folder directly inside `root` is gone. Returns how many were dropped.
pub fn forget(hermes_dir: &Path, root: &Path, name: &str) -> Result<usize, String> {
    if !record_path(hermes_dir).exists() {
        return Ok(0);
    }
    let mut dropped = 0;
    change_record(hermes_dir, |record| {
        dropped = drop_gone(record, root, name);
        dropped > 0
    })?;
    Ok(dropped)
}

fn drop_gone(record: &mut ProvenanceRecord, root: &Path, name: &str) -> usize {
    let stale: Vec<String> = gone(record, root)
        .filter(|(_, entry)| entry.name.eq_ignore_ascii_case(name))
        .map(|(folder, _)| folder.clone())
        .collect();
    for folder in &stale {
        record.plugins.remove(folder);
    }
    stale.len()
}

/// Under an exclusive lock: read the record, apply `change`, and when it
/// reports a change validate and write it atomically. A record that cannot be
/// read is never replaced.
fn change_record(
    hermes_dir: &Path,
    change: impl FnOnce(&mut ProvenanceRecord) -> bool,
) -> Result<(), String> {
    let path = record_path(hermes_dir);
    std::fs::create_dir_all(hermes_dir)
        .map_err(|error| format!("cannot create {}: {error}", hermes_dir.display()))?;
    let lock_path = path.with_extension("json.lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|error| format!("cannot open {}: {error}", lock_path.display()))?;
    lock.lock()
        .map_err(|error| format!("cannot lock {}: {error}", lock_path.display()))?;
    let mut record = load(hermes_dir)
        .map_err(|error| format!("{error}; move the file aside to start a new record"))?;
    if !change(&mut record) {
        return Ok(());
    }
    validate(&record)?;
    let bytes = serde_json::to_vec_pretty(&record).expect("the record serialises");
    hermes_config::atomic_write_owner_only(&path, &bytes)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// Whether this process has not yet reported this state for this folder.
pub fn first_report(plugin_dir: &Path, state: &PluginState) -> bool {
    static REPORTED: LazyLock<Mutex<HashSet<(String, &'static str)>>> =
        LazyLock::new(Mutex::default);
    REPORTED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert((key(plugin_dir), state.label()))
}

/// `source` without a user name or password in an `http` or `https` URL, so a
/// token in an install URL or a checkout's remote is never stored or shown.
pub fn without_credentials(source: &str) -> String {
    let Some((scheme, rest)) = ["https://", "http://"]
        .into_iter()
        .find_map(|scheme| Some((scheme, source.strip_prefix(scheme)?)))
    else {
        return source.to_string();
    };
    let host_end = rest.find('/').unwrap_or(rest.len());
    match rest[..host_end].rfind('@') {
        Some(at) => format!("{scheme}{}", &rest[at + 1..]),
        None => source.to_string(),
    }
}

/// Whether the record accepts `source`: an `https`, `http` or `ssh` URL, a
/// `git@host:path` address, or an absolute path with no `.` or `..`.
pub fn accepted_source(source: &str) -> bool {
    ["https://", "http://", "ssh://", "git@"]
        .iter()
        .any(|scheme| source.starts_with(scheme))
        || plain_absolute(source)
}

/// SHA-256 over a plugin folder's entries, independent of creation order,
/// platform path separators and text line endings. See the plugin docs for
/// the exact algorithm.
pub fn fingerprint(plugin_dir: &Path) -> io::Result<String> {
    let mut entries = Vec::new();
    collect(plugin_dir, "", &mut entries)?;
    // Relative paths are unique, so this orders by path bytes.
    entries.sort_unstable();
    let mut hash = Sha256::new();
    hash.update(FINGERPRINT_TAG);
    for (relative, path, tag) in entries {
        hash.update([tag]);
        put(&mut hash, relative.as_bytes());
        match tag {
            b'F' => put(&mut hash, &normalise(std::fs::read(&path)?)),
            b'L' => put(&mut hash, link_target(&path, &relative)?.as_bytes()),
            b'H' => put(&mut hash, head_commit(&path).as_bytes()),
            _ => {}
        }
    }
    Ok(hex::encode(hash.finalize()))
}

type Entry = (String, PathBuf, u8);

fn collect(dir: &Path, prefix: &str, out: &mut Vec<Entry>) -> io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| not_utf8("file name"))?;
        // Directory entries report links as links: they are never followed.
        let kind = item.file_type()?;
        let top = prefix.is_empty();
        if kind.is_file() && (LITTER.contains(&name.as_str()) || (top && name == ".disabled")) {
            continue;
        }
        if top && kind.is_dir() && name == ".git" {
            git_parts(&item.path(), out)?;
            continue;
        }
        let relative = if top {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let tag = if kind.is_symlink() {
            b'L'
        } else if kind.is_dir() {
            b'D'
        } else if kind.is_file() {
            b'F'
        } else {
            b'O'
        };
        if tag == b'D' {
            collect(&item.path(), &relative, out)?;
        }
        out.push((relative, item.path(), tag));
    }
    Ok(())
}

/// The parts of the plugin's own `.git` folder that decide what is checked
/// out and what git runs there: `config` (remotes, filters, hook path), the
/// `hooks` folder and the commit `HEAD` names. Objects, the index, logs and
/// remote refs change on every fetch and are left out; the checked-out files
/// are hashed themselves.
fn git_parts(git_dir: &Path, out: &mut Vec<Entry>) -> io::Result<()> {
    out.push((".git/HEAD".into(), git_dir.to_path_buf(), b'H'));
    let config = git_dir.join("config");
    if config.is_file() {
        out.push((".git/config".into(), config, b'F'));
    }
    let hooks = git_dir.join("hooks");
    if hooks.is_dir() {
        collect(&hooks, ".git/hooks", out)?;
    }
    Ok(())
}

/// The commit `HEAD` names, read without running git: the `HEAD` text itself
/// when it names no readable branch under `refs/`, and empty without `HEAD`.
fn head_commit(git_dir: &Path) -> String {
    let head = std::fs::read_to_string(git_dir.join("HEAD")).unwrap_or_default();
    let head = head.trim();
    let Some(branch) = head.strip_prefix("ref: ").filter(|branch| {
        branch.starts_with("refs/")
            && Path::new(branch)
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
    }) else {
        return head.to_string();
    };
    let packed = || {
        let refs = std::fs::read_to_string(git_dir.join("packed-refs")).ok()?;
        refs.lines()
            .find_map(|line| Some(line.strip_suffix(branch)?.strip_suffix(' ')?.to_string()))
    };
    std::fs::read_to_string(git_dir.join(branch))
        .ok()
        .map(|commit| commit.trim().to_string())
        .or_else(packed)
        .unwrap_or_else(|| head.to_string())
}

fn put(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

/// UTF-8 text without NUL bytes has CRLF turned into LF; other bytes stay raw.
fn normalise(bytes: Vec<u8>) -> Vec<u8> {
    if bytes.contains(&0) {
        return bytes;
    }
    match String::from_utf8(bytes) {
        Ok(text) => text.replace("\r\n", "\n").into_bytes(),
        Err(error) => error.into_bytes(),
    }
}

/// A link's target, refused when it is absolute or leaves the plugin folder:
/// what it points at would not be fingerprinted.
fn link_target(path: &Path, relative: &str) -> io::Result<String> {
    let target = std::fs::read_link(path)?;
    let target = target.to_str().ok_or_else(|| not_utf8("link target"))?;
    let mut depth = relative.matches('/').count();
    for part in Path::new(target).components() {
        depth = match part {
            Component::Normal(_) => depth + 1,
            Component::CurDir => depth,
            Component::ParentDir if depth > 0 => depth - 1,
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("link {relative} points outside the plugin"),
                ))
            }
        };
    }
    Ok(separators(target))
}

#[cfg(windows)]
fn separators(target: &str) -> String {
    target.replace('\\', "/")
}

#[cfg(not(windows))]
fn separators(target: &str) -> String {
    target.to_string()
}

fn not_utf8(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{what} is not UTF-8"))
}

/// `path` made absolute, with `.` and `..` resolved by name.
fn lexical(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_default();
    let mut normal = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

/// Record key of a plugin folder: its parent resolved through links, so any
/// spelling of the Hermes home gives the same key, then the folder's own name
/// (the folder may itself be a link). Case is folded where file systems
/// usually ignore it, so a rename by case keeps the key.
fn key(plugin_dir: &Path) -> String {
    let path = lexical(plugin_dir);
    let resolved = path
        .parent()
        .zip(path.file_name())
        .and_then(|(parent, name)| Some(std::fs::canonicalize(parent).ok()?.join(name)));
    fold(resolved.unwrap_or(path).to_string_lossy().into_owned())
}

/// A plugin folder's parent spelt as in [`key`].
fn root_key(root: &Path) -> String {
    let path = lexical(root);
    fold(
        std::fs::canonicalize(&path)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned(),
    )
}

#[cfg(any(windows, target_os = "macos"))]
fn fold(text: String) -> String {
    text.to_lowercase()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn fold(text: String) -> String {
    text
}

fn plain_absolute(path: &str) -> bool {
    let path = Path::new(path);
    path.is_absolute()
        && path
            .components()
            .all(|part| !matches!(part, Component::CurDir | Component::ParentDir))
}

fn lower_hex(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate(record: &ProvenanceRecord) -> Result<(), String> {
    if record.version != RECORD_VERSION {
        return Err(format!("unsupported record version {}", record.version));
    }
    for (folder, entry) in &record.plugins {
        let subfolder = entry.subfolder.as_deref().is_none_or(|subfolder| {
            !subfolder.is_empty()
                && Path::new(subfolder)
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
        });
        let valid = plain_absolute(folder)
            && accepted_source(&entry.source)
            && subfolder
            && entry
                .commit
                .as_deref()
                .is_none_or(|commit| lower_hex(commit, &[40, 64]))
            && lower_hex(&entry.fingerprint, &[64]);
        if !valid {
            return Err(format!("invalid entry for {folder}"));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "plugin_provenance_tests.rs"]
mod tests;
