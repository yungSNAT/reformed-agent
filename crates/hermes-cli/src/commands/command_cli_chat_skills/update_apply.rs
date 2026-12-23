//! Installs the updates `hermes skills update` found, and keeps the skills the user has edited.

use std::collections::BTreeSet;
use std::path::Path;

use bytes::Bytes;
use hermes_core::AgentError;

use super::{
    collect_skill_files_recursive, maybe_run_skill_bootstrap, record_skill_install_in_hub_lock,
    replace_skill_files, sanitize_skill_install_name, skill_has_local_edits, skills_extra_has_flag,
    SkillHubInstalledEntry, SkillInstallProvenance,
};

/// File names listed for a kept skill. The count beside them covers the rest.
const LISTED_FILES: usize = 20;

/// A hub skill whose upstream copy differs from the installed one.
pub(super) struct PendingUpdate {
    pub(super) entry: SkillHubInstalledEntry,
    pub(super) files: Vec<(String, Bytes)>,
    pub(super) upstream_hash: String,
}

/// The tracked skills to check: all of them, or only the one called `name`.
pub(super) fn tracked_skills(
    installed: Vec<SkillHubInstalledEntry>,
    name: Option<&str>,
) -> Result<Vec<SkillHubInstalledEntry>, AgentError> {
    let Some(name) = name else {
        return Ok(installed);
    };
    match installed.into_iter().find(|entry| entry.name == name) {
        Some(entry) => Ok(vec![entry]),
        None => Err(AgentError::Config(format!(
            "'{name}' is not a hub-installed skill."
        ))),
    }
}

/// The files that differ between the skill folder `dir` and the new version.
fn differing_files(dir: &Path, new: &[(String, Bytes)]) -> BTreeSet<String> {
    let mut local = Vec::new();
    // After a read error the unread files count as different, which is what the list is for.
    let _ = collect_skill_files_recursive(dir, dir, &mut local);
    let local: BTreeSet<(&str, &[u8])> = local
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_slice()))
        .collect();
    let new: BTreeSet<(&str, &[u8])> = new
        .iter()
        .map(|(name, bytes)| (name.as_str(), bytes.as_ref()))
        .collect();
    local
        .symmetric_difference(&new)
        .map(|(name, _)| (*name).to_string())
        .collect()
}

/// Installs `pending` when `extra` holds `--apply` or `--force`. Only `--force` replaces a skill
/// the user has edited; without it the skill is kept and its files are named.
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
    for PendingUpdate {
        entry,
        files,
        upstream_hash,
    } in pending
    {
        let install_name = sanitize_skill_install_name(&entry.name);
        // The update goes to a folder named after the skill, which may not be where it is now.
        let edited = [&entry.install_path, &install_name]
            .into_iter()
            .map(|folder| skills_dir.join(folder))
            .find(|dir| !replace_edits && skill_has_local_edits(dir, &entry.content_hash));
        if let Some(dir) = edited {
            let differing = differing_files(&dir, &files);
            let count = differing.len();
            let names: Vec<_> = differing.into_iter().take(LISTED_FILES).collect();
            show(&format!(
                "  - {} kept, because you have edited it. {count} file(s) differ from the new version, including: {}\n    To replace them, run `hermes skills update {} --force`.",
                entry.name,
                names.join(", "),
                entry.name
            ));
            continue;
        }
        let target = replace_skill_files(skills_dir, &install_name, &files)?;
        let provenance = SkillInstallProvenance {
            source: entry.source,
            identifier: entry.identifier,
            trust_level: entry.trust_level,
            metadata: entry.metadata,
        };
        record_skill_install_in_hub_lock(skills_dir, &install_name, &target, &files, &provenance)?;
        show(&format!(
            "  ✓ {install_name} updated (new hash: {})",
            upstream_hash.chars().take(16).collect::<String>()
        ));
        maybe_run_skill_bootstrap(&install_name, &target, &files).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "update_apply_tests.rs"]
mod tests;
