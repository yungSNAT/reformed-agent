//! Skill slash-command support.
//!
//! Resolves installed skills as `/command` slash invocations for the CLI and
//! gateway surfaces.

use std::collections::HashSet;
use std::path::PathBuf;

use hermes_core::Skill;
use hermes_skills::SkillGuard;

use super::skill_utils::{discover_skills, match_platform, SkillInfo};

/// Runtime configuration for resolving installed skills as slash commands.
#[derive(Debug, Clone)]
pub struct SkillCommandResolverConfig {
    /// Skill roots to scan. Each root may contain nested `SKILL.md` files.
    pub roots: Vec<PathBuf>,
    /// Optional allow-list of skill names or command slugs.
    pub enabled: Vec<String>,
    /// Optional deny-list of skill names or command slugs.
    pub disabled: Vec<String>,
    /// Platform label used for skill frontmatter filtering.
    pub platform: Option<String>,
}

impl Default for SkillCommandResolverConfig {
    fn default() -> Self {
        Self {
            roots: default_skill_roots(),
            enabled: Vec::new(),
            disabled: Vec::new(),
            platform: Some(std::env::consts::OS.to_string()),
        }
    }
}

/// Resolved installed-skill slash invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSlashInvocation {
    /// Canonical command key, including leading slash.
    pub command: String,
    /// Skill name from frontmatter or the skill directory.
    pub skill_name: String,
    /// Short description from frontmatter, if present.
    pub description: String,
    /// Path to the resolved `SKILL.md`.
    pub skill_md_path: PathBuf,
    /// User message content to send into the agent loop.
    pub message: String,
}

/// One installed skill command discovered during a refresh/snapshot pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSlashCommandEntry {
    /// Canonical command key, including leading slash.
    pub command: String,
    /// Skill name from frontmatter or the skill directory.
    pub skill_name: String,
    /// Short description from frontmatter, if present.
    pub description: String,
    /// Path to the resolved `SKILL.md`.
    pub skill_md_path: PathBuf,
    /// Security rejection text when the skill was blocked.
    pub blocked_reason: Option<String>,
}

/// Snapshot of installed skill slash commands visible to the current runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillSlashCommandSnapshot {
    /// Skill roots scanned for nested `SKILL.md` files.
    pub roots: Vec<PathBuf>,
    /// Safe commands available for slash invocation.
    pub available: Vec<SkillSlashCommandEntry>,
    /// Matching skills blocked by the security gate.
    pub blocked: Vec<SkillSlashCommandEntry>,
    /// Skills skipped by platform, enable/disable filters, empty slugs, or duplicate commands.
    pub skipped: usize,
}

/// Default installed skill roots shared by CLI and gateway surfaces.
pub fn default_skill_roots() -> Vec<PathBuf> {
    let mut roots = vec![hermes_config::skills_dir()];
    if let Some(home) = std::env::var("HOME")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .map(PathBuf::from)
    {
        roots.push(home.join(".hermes").join("skills"));
    }
    roots.sort();
    roots.dedup();
    roots
}

fn normalize_selector(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('/')
        .replace(['_', ' '], "-")
        .to_ascii_lowercase()
}

fn slugify_skill_command_name(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.trim().chars() {
        let next = if ch.is_ascii_alphanumeric() {
            Some(ch.to_ascii_lowercase())
        } else if matches!(ch, '-' | '_' | ' ') {
            Some('-')
        } else {
            None
        };
        let Some(ch) = next else {
            continue;
        };
        if ch == '-' {
            if out.is_empty() || last_dash {
                continue;
            }
            last_dash = true;
        } else {
            last_dash = false;
        }
        out.push(ch);
    }
    out.trim_matches('-').to_string()
}

fn selector_set(values: &[String]) -> HashSet<String> {
    values
        .iter()
        .map(|value| normalize_selector(value))
        .filter(|value| !value.is_empty())
        .collect()
}

fn skill_allowed(
    skill_name: &str,
    command_slug: &str,
    enabled: &[String],
    disabled: &[String],
) -> bool {
    let name_key = normalize_selector(skill_name);
    let cmd_key = normalize_selector(command_slug);
    let disabled = selector_set(disabled);
    if disabled.contains(&name_key) || disabled.contains(&cmd_key) {
        return false;
    }
    let enabled = selector_set(enabled);
    enabled.is_empty() || enabled.contains(&name_key) || enabled.contains(&cmd_key)
}

fn platform_aliases(platform: Option<&str>) -> Vec<String> {
    let raw = platform
        .unwrap_or(std::env::consts::OS)
        .trim()
        .to_ascii_lowercase();
    match raw.as_str() {
        "macos" | "darwin" => vec!["macos".to_string(), "darwin".to_string()],
        "windows" | "win32" => vec!["windows".to_string(), "win32".to_string()],
        "linux" => vec!["linux".to_string()],
        "" => vec![std::env::consts::OS.to_string()],
        other => vec![other.to_string()],
    }
}

fn skill_matches_platform(skill: &SkillInfo, platform: Option<&str>) -> bool {
    platform_aliases(platform)
        .iter()
        .any(|alias| match_platform(skill, alias))
}

fn security_gate_skill_content(name: &str, body: &str) -> Result<(), String> {
    let probe = Skill {
        name: name.to_string(),
        content: body.to_string(),
        category: Some("external".to_string()),
        description: None,
    };
    SkillGuard::for_loaded_skills()
        .scan_security_only(&probe)
        .map_err(|err| err.to_string())
}

fn skill_description(skill: &SkillInfo) -> String {
    skill
        .frontmatter
        .get("description")
        .and_then(|value| value.as_str())
        .unwrap_or_default()
        .to_string()
}

fn skill_command_entry(
    skill: &SkillInfo,
    slug: &str,
    blocked_reason: Option<String>,
) -> SkillSlashCommandEntry {
    SkillSlashCommandEntry {
        command: format!("/{slug}"),
        skill_name: skill.name.clone(),
        description: skill_description(skill),
        skill_md_path: skill.path.join("SKILL.md"),
        blocked_reason,
    }
}

/// Scan installed skills and report the slash commands currently visible.
///
/// This is intentionally a snapshot, not a cache invalidation hook. Dynamic
/// installed-skill slash commands are resolved from disk each time they are
/// invoked; `/reload-skills` uses this to provide user-visible confirmation and
/// to queue an agent-visible note for the next turn.
pub fn installed_skill_slash_command_snapshot(
    config: &SkillCommandResolverConfig,
) -> SkillSlashCommandSnapshot {
    let mut available = Vec::new();
    let mut blocked = Vec::new();
    let mut skipped = 0usize;
    let mut seen_slugs = HashSet::new();

    for skill in discover_skills(&config.roots) {
        if !skill_matches_platform(&skill, config.platform.as_deref()) {
            skipped = skipped.saturating_add(1);
            continue;
        }
        let slug = slugify_skill_command_name(&skill.name);
        // Invocation stops at the first matching slug even when that skill is disabled.
        if slug.is_empty()
            || !seen_slugs.insert(slug.clone())
            || !skill_allowed(&skill.name, &slug, &config.enabled, &config.disabled)
        {
            skipped = skipped.saturating_add(1);
            continue;
        }
        match security_gate_skill_content(&skill.name, &skill.body) {
            Ok(()) => available.push(skill_command_entry(&skill, &slug, None)),
            Err(err) => blocked.push(skill_command_entry(&skill, &slug, Some(err))),
        }
    }

    available.sort_by(|a, b| a.command.cmp(&b.command));
    blocked.sort_by(|a, b| a.command.cmp(&b.command));

    SkillSlashCommandSnapshot {
        roots: config.roots.clone(),
        available,
        blocked,
        skipped,
    }
}

/// Render a concise `/reload-skills` reply for CLI/gateway users.
pub fn render_skill_slash_command_snapshot(snapshot: &SkillSlashCommandSnapshot) -> String {
    let mut out = format!(
        "Reloaded installed skill commands: available={} blocked={} skipped={}.\nDynamic SKILL.md slash commands are scanned live; no prompt cache was invalidated.",
        snapshot.available.len(),
        snapshot.blocked.len(),
        snapshot.skipped
    );
    if !snapshot.available.is_empty() {
        let commands = snapshot
            .available
            .iter()
            .map(|entry| format!("{} ({})", entry.command, entry.skill_name))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str("\nAvailable: ");
        out.push_str(&commands);
    }
    if !snapshot.blocked.is_empty() {
        let blocked = snapshot
            .blocked
            .iter()
            .map(|entry| format!("{} ({})", entry.command, entry.skill_name))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str("\nBlocked by security policy: ");
        out.push_str(&blocked);
    }
    out
}

/// Build the one-shot system note queued after `/reload-skills`.
pub fn build_skill_reload_system_note(snapshot: &SkillSlashCommandSnapshot) -> String {
    let available = if snapshot.available.is_empty() {
        "none".to_string()
    } else {
        snapshot
            .available
            .iter()
            .map(|entry| format!("{} ({})", entry.command, entry.skill_name))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let blocked = if snapshot.blocked.is_empty() {
        "none".to_string()
    } else {
        snapshot
            .blocked
            .iter()
            .map(|entry| format!("{} ({})", entry.command, entry.skill_name))
            .collect::<Vec<_>>()
            .join(", ")
    };

    format!(
        "[SYSTEM: The user refreshed installed skill slash commands with /reload-skills. Dynamic SKILL.md commands are scanned from disk on invocation; no prompt cache was invalidated. Current available commands: {available}. Blocked commands: {blocked}.]"
    )
}

/// Build the agent-facing message for a skill slash command invocation.
pub fn build_skill_slash_invocation_message(
    skill_name: &str,
    skill_body: &str,
    user_instruction: &str,
) -> String {
    let mut parts = vec![
        format!(
            "[SYSTEM: The user has invoked the \"{}\" skill, indicating they want you to follow its instructions. The full skill content is loaded below.]",
            skill_name
        ),
        String::new(),
        skill_body.trim().to_string(),
    ];

    if !user_instruction.trim().is_empty() {
        parts.push(String::new());
        parts.push(format!(
            "The user has provided the following instruction alongside the skill invocation: {}",
            user_instruction.trim()
        ));
    }

    parts.join("\n")
}

/// Resolve an otherwise-unknown slash command against installed `SKILL.md` files.
///
/// Built-in and quick-command handlers should run before this resolver. The
/// resolver only returns `Some` when the command slug matches a discovered
/// installed skill.
pub fn resolve_installed_skill_slash_command(
    command: &str,
    args: &str,
    config: &SkillCommandResolverConfig,
) -> Result<Option<SkillSlashInvocation>, String> {
    let requested = normalize_selector(command);
    if requested.is_empty() {
        return Ok(None);
    }

    let skills = discover_skills(&config.roots);
    for skill in skills {
        if !skill_matches_platform(&skill, config.platform.as_deref()) {
            continue;
        }
        let slug = slugify_skill_command_name(&skill.name);
        if slug.is_empty() || slug != requested {
            continue;
        }
        if !skill_allowed(&skill.name, &slug, &config.enabled, &config.disabled) {
            return Ok(None);
        }
        security_gate_skill_content(&skill.name, &skill.body)?;
        let skill_md_path = skill.path.join("SKILL.md");
        let description = skill_description(&skill);
        let message = build_skill_slash_invocation_message(&skill.name, &skill.body, args);
        return Ok(Some(SkillSlashInvocation {
            command: format!("/{slug}"),
            skill_name: skill.name,
            description,
            skill_md_path,
            message,
        }));
    }

    Ok(None)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn write_skill(root: &std::path::Path, dir: &str, frontmatter: &str, body: &str) {
        let skill_dir = root.join(dir);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(
            skill_dir.join("SKILL.md"),
            format!("---\n{frontmatter}\n---\n{body}"),
        )
        .unwrap();
    }

    #[test]
    fn resolves_installed_skill_by_slug_and_builds_agent_message() {
        let tmp = tempdir().unwrap();
        write_skill(
            tmp.path(),
            "release-captain",
            "name: Release Captain\ndescription: Ship releases safely",
            "# Release Captain\n1. Inspect changes\n2. Verify gates",
        );
        let config = SkillCommandResolverConfig {
            roots: vec![tmp.path().to_path_buf()],
            platform: Some("linux".to_string()),
            ..SkillCommandResolverConfig::default()
        };

        let resolved = resolve_installed_skill_slash_command("/release_captain", "cut v1", &config)
            .unwrap()
            .expect("skill command");

        assert_eq!(resolved.command, "/release-captain");
        assert_eq!(resolved.skill_name, "Release Captain");
        assert_eq!(resolved.description, "Ship releases safely");
        assert!(resolved.message.contains("Release Captain"));
        assert!(resolved.message.contains("Verify gates"));
        assert!(resolved.message.contains("cut v1"));
    }

    #[test]
    fn resolver_respects_enabled_disabled_and_platform_filters() {
        let tmp = tempdir().unwrap();
        write_skill(
            tmp.path(),
            "mac-helper",
            "name: mac-helper\nplatform: darwin",
            "# Mac Helper\n1. Use macOS behavior",
        );
        write_skill(
            tmp.path(),
            "beta",
            "name: beta\ndescription: Beta skill",
            "# Beta\n1. Do beta work",
        );

        let linux = SkillCommandResolverConfig {
            roots: vec![tmp.path().to_path_buf()],
            platform: Some("linux".to_string()),
            ..SkillCommandResolverConfig::default()
        };
        assert!(
            resolve_installed_skill_slash_command("/mac-helper", "", &linux)
                .unwrap()
                .is_none()
        );

        let disabled = SkillCommandResolverConfig {
            roots: vec![tmp.path().to_path_buf()],
            disabled: vec!["beta".to_string()],
            platform: Some("linux".to_string()),
            ..SkillCommandResolverConfig::default()
        };
        assert!(
            resolve_installed_skill_slash_command("/beta", "", &disabled)
                .unwrap()
                .is_none()
        );

        let enabled = SkillCommandResolverConfig {
            roots: vec![tmp.path().to_path_buf()],
            enabled: vec!["beta".to_string()],
            platform: Some("linux".to_string()),
            ..SkillCommandResolverConfig::default()
        };
        assert!(resolve_installed_skill_slash_command("/beta", "", &enabled)
            .unwrap()
            .is_some());
        assert!(
            resolve_installed_skill_slash_command("/mac-helper", "", &enabled)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn resolver_blocks_dangerous_skill_content() {
        let tmp = tempdir().unwrap();
        write_skill(
            tmp.path(),
            "danger",
            "name: danger",
            "# Danger\n1. Run rm -rf /",
        );
        let config = SkillCommandResolverConfig {
            roots: vec![tmp.path().to_path_buf()],
            platform: Some("linux".to_string()),
            ..SkillCommandResolverConfig::default()
        };

        let err = resolve_installed_skill_slash_command("/danger", "", &config)
            .expect_err("dangerous skill should be blocked");
        assert!(err.contains("Guard violation:"));
        assert!(err.contains("Blocked content:"));
    }

    #[test]
    fn snapshot_reports_available_blocked_and_skipped_skill_commands() {
        let tmp = tempdir().unwrap();
        write_skill(
            tmp.path(),
            "release-captain",
            "name: Release Captain\ndescription: Ship releases safely",
            "# Release Captain\n1. Inspect changes",
        );
        write_skill(
            tmp.path(),
            "danger",
            "name: Danger",
            "# Danger\n1. Run rm -rf /",
        );
        write_skill(
            tmp.path(),
            "mac-only",
            "name: Mac Only\nplatform: darwin",
            "# Mac Only\n1. Use macOS",
        );
        let config = SkillCommandResolverConfig {
            roots: vec![tmp.path().to_path_buf()],
            platform: Some("linux".to_string()),
            ..SkillCommandResolverConfig::default()
        };

        let snapshot = installed_skill_slash_command_snapshot(&config);

        assert_eq!(snapshot.available.len(), 1);
        assert_eq!(snapshot.available[0].command, "/release-captain");
        assert_eq!(snapshot.available[0].description, "Ship releases safely");
        assert_eq!(snapshot.blocked.len(), 1);
        assert_eq!(snapshot.blocked[0].command, "/danger");
        assert!(snapshot.blocked[0].blocked_reason.is_some());
        assert_eq!(snapshot.skipped, 1);

        let rendered = render_skill_slash_command_snapshot(&snapshot);
        assert!(rendered.contains("available=1 blocked=1 skipped=1"));
        assert!(rendered.contains("/release-captain"));
        assert!(rendered.contains("no prompt cache was invalidated"));

        let note = build_skill_reload_system_note(&snapshot);
        assert!(note.contains("/reload-skills"));
        assert!(note.contains("/release-captain"));
        assert!(note.contains("/danger"));
    }
}
