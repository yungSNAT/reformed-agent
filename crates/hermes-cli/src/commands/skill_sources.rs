// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Which sources the `skills` commands accept. Everything here runs before a request is sent.

use hermes_core::AgentError;
use hermes_skills::{revoked_install, revoked_install_refusal, revoked_repo, revoked_repo_refusal};

use super::SkillHubInstalledEntry;

#[cfg(test)]
#[path = "skill_sources_tests.rs"]
mod tests;

const GITHUB_EXAMPLE: &str = "<owner>/<repo>/<path>";

/// The registry that `source` names, if skills no longer come from it. `source` is a source name,
/// an identifier that starts with one or an address.
pub(super) fn retired_registry(source: &str) -> Option<&'static str> {
    let text = source.trim().to_ascii_lowercase();
    let address = text
        .trim_start_matches("https:")
        .trim_start_matches("http:")
        .trim_start_matches(['/', '\\']);
    let end = address
        .find(['/', '\\', ':', '?', '#'])
        .unwrap_or(address.len());
    let host = address[..end].trim();
    match host.strip_prefix("www.").unwrap_or(host) {
        "skills.sh" | "skills-sh" | "skils.sh" | "skils-sh" => Some("skills.sh"),
        "clawhub" | "clawhub.ai" | "clawhub.com" => Some("ClawHub"),
        _ => None,
    }
}

/// The retired registry behind an index row or an install record.
pub(super) fn recorded_retired_registry(source: &str, identifier: &str) -> Option<&'static str> {
    retired_registry(source).or_else(|| {
        // A GitHub owner may share a registry's name.
        let is_github = ["github", "tap"].contains(&source.trim().to_ascii_lowercase().as_str());
        let has_prefix = !is_github && identifier.contains('/');
        has_prefix.then(|| retired_registry(identifier)).flatten()
    })
}

fn retired_refusal(registry: &str, target: &str) -> String {
    format!(
        "{registry} is no longer used as a skill source because nobody reviews the skills it lists. Install the skill from its GitHub repository instead: `hermes skills install {target}`"
    )
}

/// Refuses a source to add to the taps or subscriptions.
pub(super) fn check_source(source: &str) -> Result<(), AgentError> {
    match retired_registry(source) {
        Some(registry) => Err(AgentError::Config(retired_refusal(
            registry,
            GITHUB_EXAMPLE,
        ))),
        None => check_repo(source),
    }
}

/// Refuses a typed skill or search text that chooses a refused source. A plain word is a skill
/// name, even when a registry shares it.
pub(super) fn check_request(request: &str) -> Result<(), AgentError> {
    if request.contains(['/', '.']) {
        check_source(request)
    } else {
        Ok(())
    }
}

/// Refuses a revoked GitHub repository.
pub(super) fn check_repo(repo: &str) -> Result<(), AgentError> {
    match revoked_repo(repo) {
        Some(repo) => Err(AgentError::Config(revoked_repo_refusal(repo))),
        None => Ok(()),
    }
}

/// Refuses a revoked repository, and any text that is not exactly `owner/repo`: an address drops
/// `.` and `..` parts, so such text could reach a repository other than the one checked.
pub(super) fn check_github_repo(repo: &str) -> Result<(), AgentError> {
    check_repo(repo)?;
    let plain = |part: &str| {
        !matches!(part, "" | "." | "..")
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    match repo.split_once('/') {
        Some((owner, name)) if plain(owner) && plain(name) => Ok(()),
        _ => Err(AgentError::Config(format!(
            "{repo:?} is not a GitHub repository. Use <owner>/<repo>."
        ))),
    }
}

/// Why the installed skill `entry` may not be updated.
pub(super) fn installed_refusal(entry: &SkillHubInstalledEntry) -> Option<String> {
    if let Some(repo) = revoked_install(&entry.source, &entry.identifier, &entry.metadata) {
        return Some(revoked_install_refusal(&entry.name, repo));
    }
    let registry = recorded_retired_registry(&entry.source, &entry.identifier)?;
    let recorded = |key: &str| entry.metadata.get(key)?.as_str();
    let target = match (recorded("repo"), recorded("skill_dir")) {
        (Some(repo), Some(dir)) => format!("{repo}/{dir}"),
        _ => GITHUB_EXAMPLE.to_string(),
    };
    Some(retired_refusal(registry, &target))
}
