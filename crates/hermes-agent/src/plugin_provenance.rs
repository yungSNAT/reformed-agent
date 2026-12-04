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
    RecordUnreadable(String),
}

impl PluginState {
    pub fn label(&self) -> &'static str {
        todo!()
    }

    /// Only a recorded plugin whose files changed is refused.
    pub fn loads(&self) -> bool {
        todo!()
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
        todo!()
    }
}

/// Path of the record file for a Hermes home.
pub fn record_path(hermes_dir: &Path) -> PathBuf {
    todo!()
}

/// Read and validate the record. A missing file is an empty record.
pub fn load(hermes_dir: &Path) -> LoadedRecord {
    todo!()
}

/// Check one plugin folder against the record.
pub fn check(record: &LoadedRecord, plugin_dir: &Path) -> Provenance {
    todo!()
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
    todo!()
}

/// Whether this process has not yet reported this state for this folder.
pub fn first_report(plugin_dir: &Path, state: &PluginState) -> bool {
    todo!()
}

/// SHA-256 over a plugin folder's entries, independent of creation order,
/// platform path separators and text line endings. See the plugin docs for
/// the exact algorithm.
pub fn fingerprint(plugin_dir: &Path) -> io::Result<String> {
    todo!()
}

fn collect(dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf, u8)>) -> io::Result<()> {
    todo!()
}

fn put(hash: &mut Sha256, bytes: &[u8]) {
    todo!()
}

/// UTF-8 text without NUL bytes has CRLF turned into LF; other bytes stay raw.
fn normalise(bytes: Vec<u8>) -> Vec<u8> {
    todo!()
}

fn link_target(path: &Path) -> io::Result<String> {
    todo!()
}

fn not_utf8(what: &str) -> io::Error {
    todo!()
}

/// Absolute, lexically normalised folder path used as the record key.
fn key(plugin_dir: &Path) -> String {
    todo!()
}

fn plain_absolute(path: &str) -> bool {
    todo!()
}

fn lower_hex(value: &str, lengths: &[usize]) -> bool {
    todo!()
}

fn validate(record: &ProvenanceRecord) -> Result<(), String> {
    todo!()
}

#[cfg(test)]
#[path = "plugin_provenance_tests.rs"]
mod tests;
