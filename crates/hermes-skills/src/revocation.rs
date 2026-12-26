// SPDX-License-Identifier: MIT
// Copyright (c) 2026 Reformed Agent contributors and upstream authors (see LICENSE and NOTICE)

//! Skill repositories revoked as malicious: the list shipped with each release, and the check that
//! keeps a skill already installed from one of them from loading.
//!
//! A skill is matched by the repository its install record names, never by its own name, because
//! names are reused. A skill without a record, such as one copied in by hand, cannot be matched.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::skill::SkillError;
use crate::store::read_regular_file_bounded_no_follow;

#[cfg(test)]
mod tests;

/// One lower-case `owner/repo` a line, after a comment header.
const REVOKED_REPOS: &str = include_str!("revoked_repos.txt");
/// 16 MiB cap on the install record read from or written to disk.
pub const MAX_INSTALL_RECORD_BYTES: usize = 16_777_216;

/// What can come before `owner/repo` in an address or a recorded source.
const REPO_PREFIXES: &[&str] = &[
    "github.com",
    "www.github.com",
    "raw.githubusercontent.com",
    "codeload.github.com",
    "api.github.com",
    "repos",
    "cdn.jsdelivr.net",
    "gh",
    "github",
    "tap",
    "skills.sh",
    "www.skills.sh",
    "skills-sh",
    "skils.sh",
    "skils-sh",
];

/// Sources whose identifiers are categories or slugs rather than `owner/repo/...`.
const SLUG_SOURCES: &[&str] = &["official", "lobehub", "clawhub", "browse-sh"];

fn decode_percent(input: &str) -> String {
    let mut rest = input.as_bytes();
    let mut out = Vec::with_capacity(rest.len());
    while let Some((&first, tail)) = rest.split_first() {
        if first == b'%' {
            if let Some(hex_bytes) = tail.get(..2) {
                if let Some(byte) = std::str::from_utf8(hex_bytes)
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                {
                    out.push(byte);
                    rest = &tail[2..];
                    continue;
                }
            }
        }
        out.push(first);
        rest = tail;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The revoked repository that `source` names, as `owner/repo`.
///
/// `source` may be a typed or recorded `owner/repo` with a path or `@skill`, a GitHub address
/// (including raw, codeload, API and `git@` forms) or one of those after a source prefix such as
/// `github/`. Letter case, percent encoding and a `.git` ending do not matter.
pub fn revoked_repo(source: &str) -> Option<&'static str> {
    let mut text = decode_percent(source).to_ascii_lowercase();
    // Address parsers drop these, so `own\ter/repo` reaches `owner/repo`.
    text.retain(|c| !c.is_ascii_control());
    let address = text
        .split_once("://")
        .map_or(text.as_str(), |(_, rest)| rest);
    let address = match address.split_once('@') {
        Some((user, host)) if !user.contains('/') => host,
        _ => address,
    };
    let mut resolved = Vec::new();
    for part in address
        .split(['/', '\\', '@', '?', '#', '&'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty())
    {
        let items: Vec<&str> = match part.split_once(':') {
            Some((left, right))
                if REPO_PREFIXES.contains(&left.trim().trim_end_matches('.'))
                    && !right.is_empty()
                    && right.bytes().all(|b| b.is_ascii_digit()) =>
            {
                vec![left]
            }
            _ => part.split(':').collect(),
        };
        for raw in items.into_iter().map(str::trim).filter(|s| !s.is_empty()) {
            if raw == ".." {
                resolved.pop();
                continue;
            }
            if raw == "." {
                continue;
            }
            let segment = raw.trim_end_matches('.');
            if segment.is_empty() {
                continue;
            }
            resolved.push(segment);
        }
    }
    let mut segments = resolved.as_slice();
    while let [owner, repo, ..] = segments {
        let name = format!("{owner}/{}", repo.strip_suffix(".git").unwrap_or(repo));
        let listed = REVOKED_REPOS.lines().find(|line| *line == name);
        if listed.is_some() || !REPO_PREFIXES.contains(owner) {
            return listed;
        }
        segments = &segments[1..];
    }
    None
}

/// The revoked repository an install record names, from its metadata or its identifier.
pub fn revoked_install(source: &str, identifier: &str, metadata: &Value) -> Option<&'static str> {
    let is_slug = SLUG_SOURCES.contains(&source.trim().to_ascii_lowercase().as_str());
    ["repo", "source_url", "repo_url", "upstream_repo"]
        .iter()
        .filter_map(|key| metadata.get(key)?.as_str())
        .chain((!is_slug).then_some(identifier))
        .find_map(revoked_repo)
}

/// Why nothing may be installed from the revoked repository `repo`.
pub fn revoked_repo_refusal(repo: &str) -> String {
    format!(
        "Skills from {repo} are blocked: public researchers named this repository in the December 2026 malicious skills campaign."
    )
}

/// Why the installed skill `name`, from the revoked repository `repo`, is refused, and what to do.
pub fn revoked_install_refusal(name: &str, repo: &str) -> String {
    let safe_name: String = name
        .chars()
        .filter(|c| !c.is_control() && *c != '`')
        .collect();
    let safe_name = if safe_name.is_empty() {
        "<unnamed>"
    } else {
        &safe_name
    };
    format!(
        "Skill '{safe_name}' is revoked. {} If this skill ever ran, this computer may be compromised, and removing the skill does not fix that. From a clean device, change your passwords and replace your API keys. Remove the skill with `hermes skills uninstall '{safe_name}'`.",
        revoked_repo_refusal(repo)
    )
}

/// Reads `<skills_dir>/.hub/lock.json`, the record of installed skills. `None` when there is none
/// or it is blank.
///
/// # Errors
///
/// Returns an error when the record exists but cannot be read or parsed, so that a caller about to
/// rewrite it does not lose where the installed skills came from.
pub fn read_install_record<T: DeserializeOwned>(
    skills_dir: &Path,
) -> Result<Option<T>, SkillError> {
    let path = skills_dir.join(".hub").join("lock.json");
    let advice = |e: String| {
        format!(
            "Failed to read the record of installed skills {}: {e}. Repair the file or move it aside. If you move it aside, the skills recorded in it lose their recorded source and are no longer checked against the revoked list.",
            path.display()
        )
    };
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(SkillError::Io(advice(e.to_string()))),
        Ok(_) => {}
    }
    let raw = read_regular_file_bounded_no_follow(&path, MAX_INSTALL_RECORD_BYTES)
        .map_err(|e| SkillError::Io(advice(e.to_string())))?;
    if raw.trim().is_empty() {
        return Ok(None);
    }
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|e| SkillError::Parse(advice(e.to_string())))
}

/// Deserialises the entries of an install record, kept as a list here and as a map by name in a
/// home migrated from Hermes Agent.
///
/// # Errors
///
/// Returns an error when the entries are neither, or one of them is not a `T`.
pub fn installed_entries<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    let entries = match Value::deserialize(deserializer)? {
        Value::Array(entries) => entries,
        Value::Object(by_name) => by_name
            .into_iter()
            .map(|(name, mut entry)| {
                if let Some(fields) = entry.as_object_mut() {
                    fields.entry("name").or_insert(Value::String(name));
                }
                entry
            })
            .collect(),
        _ => return Err(D::Error::custom("installed must be a list or a map")),
    };
    entries
        .into_iter()
        .map(|entry| serde_json::from_value(entry).map_err(D::Error::custom))
        .collect()
}

#[derive(Deserialize)]
struct InstallRecord {
    #[serde(default, deserialize_with = "installed_entries")]
    installed: Vec<Value>,
}

struct RevokedInstall {
    dir: PathBuf,
    refusal: String,
}

/// The installed skills that were recorded as coming from a revoked repository.
pub struct RevokedInstalls(Vec<RevokedInstall>);

impl RevokedInstalls {
    /// Reads the install record of each skills folder in `roots`. A record that cannot be read is
    /// logged and matches nothing, so it does not stop other skills from loading.
    pub fn read<P: AsRef<Path>>(roots: &[P]) -> Self {
        Self(
            roots
                .iter()
                .flat_map(|root| revoked_in(root.as_ref()))
                .collect(),
        )
    }

    /// Why the skill in `skill_dir` must not load. A refusal is also logged as a warning.
    pub fn refusal(&self, skill_dir: &Path) -> Option<&str> {
        if self.0.is_empty() {
            return None;
        }
        let real = fs::canonicalize(skill_dir).ok()?;
        let revoked = self.0.iter().find(|entry| real.starts_with(&entry.dir))?;
        tracing::warn!("{}", revoked.refusal);
        Some(&revoked.refusal)
    }

    /// The refusal of each revoked skill still on disk.
    pub fn refusals(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|entry| entry.refusal.as_str())
    }
}

fn revoked_in(skills_dir: &Path) -> Vec<RevokedInstall> {
    let record = read_install_record(skills_dir).unwrap_or_else(|e| {
        tracing::warn!("Installed skills were not checked against the revoked list: {e}");
        None
    });
    let (Some(InstallRecord { installed }), Ok(root)) = (record, fs::canonicalize(skills_dir))
    else {
        return Vec::new();
    };
    installed
        .iter()
        .filter_map(|entry| revoked_entry(&root, entry))
        .collect()
}

fn revoked_entry(root: &Path, entry: &Value) -> Option<RevokedInstall> {
    let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or_default();
    let metadata = entry.get("metadata").unwrap_or(&Value::Null);
    let repo = revoked_install(text("source"), text("identifier"), metadata)?;
    // An older record may lack the path; the skill is then in the folder with its name.
    let folder = match text("install_path") {
        "" => text("name"),
        path => path,
    };
    // A record written on Windows may hold `\` between the parts of the path.
    let dir = fs::canonicalize(root.join(folder))
        .or_else(|_| fs::canonicalize(root.join(folder.replace('\\', "/"))))
        .ok()?;
    // A record that names the skills folder itself, or one above it, would block every skill.
    (!root.starts_with(&dir)).then(|| RevokedInstall {
        dir,
        refusal: revoked_install_refusal(text("name"), repo),
    })
}
