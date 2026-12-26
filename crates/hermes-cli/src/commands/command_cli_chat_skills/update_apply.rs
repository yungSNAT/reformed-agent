// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Installs the updates `hermes skills update` found, and keeps the skills the user has edited.

use std::collections::BTreeSet;
use std::path::Path;

use bytes::Bytes;
use hermes_core::AgentError;

use super::{
    collect_skill_files_recursive, install_skill_update, is_generated_skill_file,
    maybe_run_skill_bootstrap, recorded_skill_dir, sanitize_display_text, skill_has_local_edits,
    skills_extra_has_flag, SkillHubInstalledEntry,
};

/// File names listed for a kept skill. The count beside them covers the rest.
const LISTED_FILES: usize = 20;

/// A hub skill whose upstream copy differs from the installed one.
pub(super) struct PendingUpdate {
    pub(super) entry: SkillHubInstalledEntry,
    pub(super) files: Vec<(String, Bytes)>,
    pub(super) upstream_hash: String,
}

/// The tracked skills to check: all of them, or those in the folder `name`, or else those called
/// `name`.
///
/// # Errors
///
/// Returns an error when no skill matches, or when `replace_edits` is set and several do, because
/// the user may mean only 1 of them.
pub(super) fn tracked_skills(
    installed: Vec<SkillHubInstalledEntry>,
    name: Option<&str>,
    replace_edits: bool,
) -> Result<Vec<SkillHubInstalledEntry>, AgentError> {
    let Some(name) = name else {
        return Ok(installed);
    };
    let (in_folder, others): (Vec<_>, Vec<_>) = installed
        .into_iter()
        .partition(|entry| entry.install_path == name);
    let found = if in_folder.is_empty() {
        others.into_iter().filter(|e| e.name == name).collect()
    } else {
        in_folder
    };
    let folders: Vec<&str> = found.iter().map(|e| e.install_path.as_str()).collect();
    match folders.len() {
        0 => Err(AgentError::Config(format!(
            "'{name}' is not a hub-installed skill."
        ))),
        2.. if replace_edits => Err(AgentError::Config(format!(
            "More than 1 skill is called '{name}'. Name the folder to replace: {}.",
            folders.join(", ")
        ))),
        _ => Ok(found),
    }
}

/// The files that differ between the skill folder `dir` and the new version, without the files
/// that tools generated. Those the installed bundle `listed` come first, then the other files of
/// the new version.
fn differing_files(dir: &Path, new: &[(String, Bytes)], listed: &[String]) -> Vec<String> {
    if dir.is_symlink() {
        return vec!["<symlink>".to_string()];
    }
    let mut local = Vec::new();
    let mut others = Vec::new();
    // After a read error the unread files count as different, which is what the list is for.
    let _ = collect_skill_files_recursive(dir, dir, &mut local, &mut others);
    let local: BTreeSet<(&str, &[u8])> = local
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    let upstream: BTreeSet<(&str, &[u8])> = new
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_ref()))
        .collect();
    let names: BTreeSet<String> = local
        .symmetric_difference(&upstream)
        .map(|(name, _)| (*name).to_string())
        .filter(|name| !is_generated_skill_file(name, listed))
        .chain(others)
        .collect();
    let mut names: Vec<String> = names.into_iter().collect();
    names.sort_by_cached_key(|name| {
        let in_new = new.iter().any(|(path, _)| path == name);
        (!listed.contains(name), !in_new)
    });
    names
}

/// Installs `pending` when `extra` holds `--apply` or `--force`. Only `--force` replaces a skill
/// the user has edited; without it the skill is kept and its files are named.
///
/// # Errors
///
/// Returns an error that names the skills that could not be updated, after trying the others.
pub(super) async fn finish_updates(
    skills_dir: &Path,
    pending: Vec<PendingUpdate>,
    extra: Option<&str>,
    mut show: impl FnMut(&str),
) -> Result<(), AgentError> {
    if pending.is_empty() {
        show("All tracked hub skills are up to date.");
        return Ok(());
    }
    show(&format!("{} update(s) available.", pending.len()));
    let replace_edits = skills_extra_has_flag(extra, "--force");
    if !replace_edits && !skills_extra_has_flag(extra, "--apply") {
        show("Run `hermes skills update --apply` to install updates.");
        return Ok(());
    }

    show("\nApplying updates...");
    let mut failed = Vec::new();
    for PendingUpdate {
        entry,
        files,
        upstream_hash,
    } in pending
    {
        let name = &entry.name;
        let dir = match recorded_skill_dir(skills_dir, &entry) {
            Ok(dir) => dir,
            Err(e) => {
                show(&format!("  ✗ {name} not updated: {e}"));
                failed.push(name.clone());
                continue;
            }
        };
        if !replace_edits && skill_has_local_edits(&dir, &entry.content_hash, &entry.files) {
            let differing = differing_files(&dir, &files, &entry.files);
            let (listed, left_out) = differing.split_at(differing.len().min(LISTED_FILES));
            // The new version is not scanned yet, so its file names may hold terminal controls.
            let mut names = listed
                .iter()
                .map(|name| sanitize_display_text(name).replace(['\n', '\t'], " "))
                .collect::<Vec<_>>()
                .join(", ");
            if !left_out.is_empty() {
                use std::fmt::Write;
                let _ = write!(names, " and {} more", left_out.len());
            }
            let safe_name = sanitize_display_text(name).replace(['\n', '\t'], " ");
            let safe_install_path =
                sanitize_display_text(&entry.install_path).replace(['\n', '\t'], " ");
            show(&format!(
                "  - {safe_name} kept, because {} holds files that you wrote or edited. {} file(s) differ from the new version: {names}\n    To install the update over everything in that folder, run `hermes skills update {safe_install_path} --force`.",
                sanitize_display_text(&dir.display().to_string()).replace(['\n', '\t'], " "),
                differing.len(),
            ));
            continue;
        }
        let target = match install_skill_update(skills_dir, &entry, &files) {
            Ok(target) => target,
            Err(e) => {
                show(&format!("  ✗ {name} not updated: {e}"));
                failed.push(name.clone());
                continue;
            }
        };
        show(&format!(
            "  ✓ {name} updated (new hash: {})",
            upstream_hash.chars().take(16).collect::<String>()
        ));
        if let Err(e) = maybe_run_skill_bootstrap(name, &target, &files).await {
            show(&format!("  ✗ {name} bootstrap failed: {e}"));
            failed.push(name.clone());
        }
    }
    if failed.is_empty() {
        return Ok(());
    }
    Err(AgentError::Config(format!(
        "Not updated: {}",
        failed.join(", ")
    )))
}

#[cfg(test)]
#[path = "update_apply_tests.rs"]
mod tests;
