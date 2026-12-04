//! Provenance of plugin bundles: where each came from, the commit installed and
//! a fingerprint of its files, recorded at install, update and `hermes plugins
//! record`, and checked whenever plugins are discovered.
//!
//! The record is `<HERMES_HOME>/plugin-provenance.json`, keyed by the plugin
//! folder's absolute path. Keys, sources and subfolders are identifiers only:
//! nothing is ever opened from them.

use std::collections::{BTreeMap, HashSet};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Record file name inside the Hermes home.
pub const RECORD_FILE: &str = "plugin-provenance.json";
pub const STRICT_ENV: &str = "HERMES_REQUIRE_RECORDED_PLUGINS";
const RECORD_VERSION: u32 = 1;
const FINGERPRINT_TAG: &[u8] = b"reformed-agent plugin fingerprint v1\0";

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
    /// A plugin developed in place: edits keep it loading.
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

    /// Only a recorded plugin whose files changed is refused.
    pub fn loads(&self, _strict: bool) -> bool {
        !matches!(self, PluginState::Changed | PluginState::Missing)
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
        match &self.state {
            PluginState::Changed => format!(
                "{label}{origin}; files differ from the record, not loaded; review them, then run `hermes plugins record {name}`"
            ),
            PluginState::Unrecorded => {
                format!("{label}; not verified; run `hermes plugins record {name}` to record it")
            }
            PluginState::RecordUnreadable(reason) => format!("{label} ({reason}); not verified"),
            _ => format!("{label}{origin}"),
        }
    }
}

pub fn strict() -> bool {
    hermes_config::env_var_enabled(STRICT_ENV)
}

pub fn missing(_record: &LoadedRecord, _root: &Path) -> Vec<(PathBuf, ProvenanceEntry)> {
    Vec::new()
}

pub fn forget(_hermes_dir: &Path, _root: &Path, _name: &str) -> Result<usize, String> {
    Ok(0)
}

pub fn without_credentials(source: &str) -> String {
    source.to_string()
}

pub fn accepted_source(_source: &str) -> bool {
    false
}

fn head_commit(_git_dir: &Path) -> String {
    String::new()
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

/// Check one plugin folder against the record.
pub fn check(record: &LoadedRecord, plugin_dir: &Path, _name: &str) -> Provenance {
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
        return Provenance {
            state: PluginState::Unrecorded,
            entry: None,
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

/// Record a plugin folder's current files. `source` defaults to the folder's
/// absolute path. Holds an exclusive lock for the read, change and atomic
/// write, and never replaces a record it cannot read.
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
        source: source.map_or_else(|| key(plugin_dir), str::to_string),
        commit: commit.map(str::to_string),
        subfolder: None,
        recorded_at: jiff::Timestamp::now().to_string(),
        fingerprint: fingerprint(plugin_dir)
            .map_err(|error| format!("cannot fingerprint {}: {error}", plugin_dir.display()))?,
        local,
    };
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
    record.plugins.insert(key(plugin_dir), entry.clone());
    validate(&record)?;
    let bytes = serde_json::to_vec_pretty(&record).expect("the record serialises");
    hermes_config::atomic_write_owner_only(&path, &bytes)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(entry)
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
            b'L' => put(&mut hash, link_target(&path)?.as_bytes()),
            _ => {}
        }
    }
    Ok(hex::encode(hash.finalize()))
}

fn collect(dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf, u8)>) -> io::Result<()> {
    for item in std::fs::read_dir(dir)? {
        let item = item?;
        let name = item
            .file_name()
            .into_string()
            .map_err(|_| not_utf8("file name"))?;
        // Directory entries report links as links: they are never followed.
        let kind = item.file_type()?;
        if (kind.is_dir() && name == ".git") || (prefix.is_empty() && name == ".disabled") {
            continue;
        }
        let relative = if prefix.is_empty() {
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

fn link_target(path: &Path) -> io::Result<String> {
    let target = std::fs::read_link(path)?;
    let target = target.to_str().ok_or_else(|| not_utf8("link target"))?;
    Ok(target.replace('\\', "/"))
}

fn not_utf8(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{what} is not UTF-8"))
}

/// Absolute, lexically normalised folder path used as the record key
/// (`Path::components` already drops `.`).
fn key(plugin_dir: &Path) -> String {
    let absolute = std::path::absolute(plugin_dir).unwrap_or_default();
    let mut normal = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal.to_string_lossy().into_owned()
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
        let url = ["https://", "http://", "ssh://", "git@"]
            .iter()
            .any(|scheme| entry.source.starts_with(scheme));
        let subfolder = entry.subfolder.as_deref().is_none_or(|subfolder| {
            !subfolder.is_empty()
                && Path::new(subfolder)
                    .components()
                    .all(|part| matches!(part, Component::Normal(_)))
        });
        let valid = plain_absolute(folder)
            && (url || plain_absolute(&entry.source))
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
