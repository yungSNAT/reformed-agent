//! Record direct Git installs and catalogue pins with their update source.

use std::path::Path;

use super::{
    canonical_source, change_record, drop_gone, fingerprint, key, lexical, put, ProvenanceEntry,
};

/// Record a plugin folder's current files. `source` defaults to the folder's
/// absolute path and is stored in its [`canonical_source`] spelling. The record of a
/// plugin of the same name whose folder beside this one is gone is dropped:
/// this one replaces it.
pub fn record(
    hermes_dir: &Path,
    plugin_dir: &Path,
    name: &str,
    source: Option<&str>,
    commit: Option<&str>,
    git_ref: Option<&str>,
    local: bool,
) -> Result<ProvenanceEntry, String> {
    let mut entry = entry_for(plugin_dir, name, source, commit, git_ref, None, local)?;
    entry.direct_git = entry.has_remote_root_commit();
    store(hermes_dir, plugin_dir, entry)
}

/// [`record`] a plugin installed at `commit`, with no ref, from the folder
/// `subfolder` of `source`, or from its root when that is none.
pub fn record_subfolder(
    hermes_dir: &Path,
    plugin_dir: &Path,
    name: &str,
    source: &str,
    commit: &str,
    subfolder: Option<&str>,
) -> Result<ProvenanceEntry, String> {
    let entry = entry_for(
        plugin_dir,
        name,
        Some(source),
        Some(commit),
        None,
        subfolder,
        false,
    )?;
    store(hermes_dir, plugin_dir, entry)
}

/// What [`record`] records for the files in `plugin_dir` now.
fn entry_for(
    plugin_dir: &Path,
    name: &str,
    source: Option<&str>,
    commit: Option<&str>,
    git_ref: Option<&str>,
    subfolder: Option<&str>,
    local: bool,
) -> Result<ProvenanceEntry, String> {
    let source = source.map(canonical_source).transpose()?;
    Ok(ProvenanceEntry {
        name: name.to_string(),
        source: source.unwrap_or_else(|| lexical(plugin_dir).to_string_lossy().into_owned()),
        commit: commit.map(str::to_string),
        git_ref: git_ref.map(str::to_string),
        direct_git: false,
        subfolder: subfolder.map(str::to_string),
        recorded_at: jiff::Timestamp::now().to_string(),
        fingerprint: fingerprint(plugin_dir)
            .map_err(|error| format!("cannot fingerprint {}: {error}", plugin_dir.display()))?,
        local,
    })
}

/// Put `entry` in the record for `plugin_dir`, dropping the record of a
/// plugin of the same name whose folder beside it is gone.
fn store(
    hermes_dir: &Path,
    plugin_dir: &Path,
    entry: ProvenanceEntry,
) -> Result<ProvenanceEntry, String> {
    let root = plugin_dir.parent().unwrap_or(plugin_dir);
    change_record(hermes_dir, |record| {
        drop_gone(record, root, |_, gone| {
            gone.name.eq_ignore_ascii_case(&entry.name)
        });
        put(record, key(plugin_dir), entry.clone());
        true
    })?;
    Ok(entry)
}
