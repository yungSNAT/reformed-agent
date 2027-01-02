// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Skill slash-command support.
//!
//! Skills can declare `/command` handlers in their frontmatter. This module
//! provides a registry that maps slash commands to skills, enabling users to
//! invoke skill-provided functionality directly from the REPL.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use hermes_core::Skill;
use hermes_skills::{RevokedInstalls, SkillGuard};

use super::skill_utils::{discover_skills, match_platform, SkillInfo};

// ---------------------------------------------------------------------------
// SkillCommand
// ---------------------------------------------------------------------------

/// A slash command defined by a skill.
#[derive(Debug, Clone)]
pub struct SkillCommand {
    /// The command name without the `/` prefix (e.g. "plan", "review").
    pub name: String,
    /// Description shown in help output.
    pub description: String,
    /// The skill that owns this command.
    pub skill_name: String,
    /// Template content to inject when the command is invoked.
    /// May contain `{args}` placeholder for user-provided arguments.
    pub template: String,
}

// ---------------------------------------------------------------------------
// SkillCommandRegistry
// ---------------------------------------------------------------------------

/// Registry of slash commands contributed by skills.
pub struct SkillCommandRegistry {
    commands: HashMap<String, SkillCommand>,
}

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

fn deserialize_non_null_vec<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<String>>, D::Error> {
    // yaml_serde::Value::deserialize_seq turns Null into an empty Vec, so route through Value.
    let val = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    if !val.is_array() {
        return Err(serde::de::Error::custom("expected a sequence"));
    }
    serde_json::from_value::<Vec<String>>(val)
        .map(Some)
        .map_err(serde::de::Error::custom)
}

#[derive(serde::Deserialize)]
struct SkillsSection {
    #[serde(default, deserialize_with = "deserialize_non_null_vec")]
    enabled: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_vec")]
    disabled: Option<Vec<String>>,
}

#[derive(serde::Deserialize)]
struct SkillsLayerDoc {
    #[serde(default)]
    skills: Option<SkillsSection>,
}

const CONFIG_LOAD_FAILED_SENTINEL: &str = "\0config-load-failed";

fn parse_skills_layer(path: &Path, is_json: bool) -> Result<Option<SkillsLayerDoc>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!(
                "failed to read {} ({:?})",
                path.display(),
                err.kind()
            ))
        }
    };
    if raw.trim().is_empty() {
        return Ok(None);
    }
    if is_json {
        return serde_json::from_str::<Option<SkillsLayerDoc>>(&raw)
            .map_err(|_| format!("invalid JSON in {}", path.display()));
    }
    let mut yaml: serde_yaml::Value =
        serde_yaml::from_str(&raw).map_err(|_| format!("invalid YAML in {}", path.display()))?;
    hermes_config::loader::expand_env_vars_in_yaml(&mut yaml);
    serde_yaml::from_value::<Option<SkillsLayerDoc>>(yaml)
        .map_err(|_| format!("invalid YAML in {}", path.display()))
}

fn apply_skills_layer(merged: &mut hermes_config::SkillsSettings, layer: Option<SkillsLayerDoc>) {
    if let Some(skills) = layer.and_then(|doc| doc.skills) {
        if let Some(enabled) = skills.enabled {
            merged.enabled = enabled;
        }
        if let Some(disabled) = skills.disabled {
            merged.disabled = disabled;
        }
    }
}

fn check_managed_folder() -> Result<(), String> {
    let Some(dir) = std::env::var_os("HERMES_MANAGED_DIR").filter(|d| !d.is_empty()) else {
        return Ok(());
    };
    let dir = PathBuf::from(dir);
    match std::fs::metadata(&dir) {
        Ok(found) if !found.is_dir() => Err(format!(
            "HERMES_MANAGED_DIR must name a folder, and {} is not one",
            dir.display()
        )),
        Err(err) if !matches!(err.raw_os_error(), Some(2 | 3)) => Err(format!(
            "failed to read managed settings folder {} ({:?})",
            dir.display(),
            err.kind()
        )),
        _ => Ok(()),
    }
}

fn load_configured_skill_settings() -> Result<hermes_config::SkillsSettings, String> {
    check_managed_folder()?;
    let mut merged = hermes_config::SkillsSettings::default();
    if !hermes_config::user_config_ignored() {
        let layers = [
            (hermes_config::gateway_json_path(), true),
            (hermes_config::config_path(), false),
            (hermes_config::cli_config_path(), false),
        ];
        for (path, is_json) in layers {
            apply_skills_layer(&mut merged, parse_skills_layer(&path, is_json)?);
        }
    }
    if let Some(dir) = hermes_config::managed_scope_dir() {
        let managed = hermes_config::managed_config::managed_config_yaml(&dir)
            .map_err(|_| format!("invalid managed config in {}", dir.display()))?;
        if let Some(yaml) = managed {
            let layer = serde_yaml::from_value::<Option<SkillsLayerDoc>>(yaml)
                .map_err(|_| format!("invalid managed config in {}", dir.display()))?;
            apply_skills_layer(&mut merged, layer);
        }
    }
    Ok(merged)
}

impl Default for SkillCommandResolverConfig {
    fn default() -> Self {
        let (enabled, disabled) = match load_configured_skill_settings() {
            Ok(settings) => (settings.enabled, settings.disabled),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    "failed to load skills filters from configuration; failing closed"
                );
                (vec![CONFIG_LOAD_FAILED_SENTINEL.to_string()], Vec::new())
            }
        };
        Self {
            roots: default_skill_roots(),
            enabled,
            disabled,
            platform: Some(std::env::consts::OS.to_string()),
        }
    }
}

pub(crate) fn load_configured_skill_filters() -> Result<SkillFilters, String> {
    let settings = load_configured_skill_settings()?;
    Ok(SkillFilters::from_lists(
        &settings.enabled,
        &settings.disabled,
    ))
}

#[must_use]
pub(crate) fn canonical_skill_selector(raw: &str) -> String {
    raw.trim()
        .replace('\\', "/")
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
        .replace(['_', ' '], "-")
        .to_ascii_lowercase()
}

fn push_norm_keys(raw: &str, norm: String, out: &mut HashSet<String>) {
    if norm.is_empty() {
        return;
    }
    if !norm.contains('/') {
        let slug = slugify_skill_command_name(raw);
        if !slug.is_empty() {
            out.insert(slug);
        }
    }
    out.insert(norm);
}

fn push_selector_keys(raw: &str, out: &mut HashSet<String>) {
    push_norm_keys(raw, canonical_skill_selector(raw), out);
}

fn push_candidate_keys(raw: &str, out: &mut HashSet<String>) {
    let norm = canonical_skill_selector(raw);
    if norm.is_empty() {
        return;
    }
    if let Some((_, leaf)) = norm.rsplit_once('/') {
        push_selector_keys(leaf, out);
    }
    push_norm_keys(raw, norm, out);
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SkillFilters {
    blocked_all: bool,
    enabled: HashSet<String>,
    disabled: HashSet<String>,
}

impl SkillFilters {
    #[must_use]
    pub(crate) fn from_lists(enabled: &[String], disabled: &[String]) -> Self {
        if enabled
            .iter()
            .any(|item| item == CONFIG_LOAD_FAILED_SENTINEL)
        {
            return Self {
                blocked_all: true,
                ..Self::default()
            };
        }
        let mut enabled_set = HashSet::new();
        for item in enabled {
            push_selector_keys(item, &mut enabled_set);
        }
        let mut disabled_set = HashSet::new();
        for item in disabled {
            push_selector_keys(item, &mut disabled_set);
        }
        Self {
            blocked_all: false,
            enabled: enabled_set,
            disabled: disabled_set,
        }
    }

    #[must_use]
    pub(crate) fn allows<'a>(&self, candidates: impl IntoIterator<Item = &'a str>) -> bool {
        if self.blocked_all {
            return false;
        }
        let mut keys = HashSet::new();
        for candidate in candidates {
            push_candidate_keys(candidate, &mut keys);
        }
        if keys.iter().any(|k| self.disabled.contains(k)) {
            return false;
        }
        self.enabled.is_empty() || keys.iter().any(|k| self.enabled.contains(k))
    }
}

#[must_use]
fn strip_normal_rel(path: &Path, root: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for c in rel.components() {
        let Component::Normal(seg) = c else {
            return None;
        };
        parts.push(seg.to_str()?);
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[must_use]
pub(crate) fn relative_skill_ids(skill_dir: &Path, roots: &[PathBuf]) -> Vec<String> {
    let mut ids = Vec::new();
    let canon_dir = std::fs::canonicalize(skill_dir).ok();
    for root in roots {
        if let Some(rel) = strip_normal_rel(skill_dir, root) {
            ids.push(rel);
        }
        if let (Some(dir), Ok(canon_root)) = (&canon_dir, std::fs::canonicalize(root)) {
            if let Some(rel) = strip_normal_rel(dir, &canon_root) {
                ids.push(rel);
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

#[must_use]
pub(crate) fn skill_dir_candidates(
    skill_dir: &Path,
    roots: &[PathBuf],
    extra_names: &[&str],
    frontmatter_category: Option<&str>,
) -> Vec<String> {
    let rels = relative_skill_ids(skill_dir, roots);
    let mut ids = rels.clone();
    if let Some(dir_name) = skill_dir.file_name().and_then(|n| n.to_str()) {
        ids.push(dir_name.to_string());
    }
    let parents: Vec<&str> = rels
        .iter()
        .filter_map(|r| r.rsplit_once('/').map(|(p, _)| p))
        .chain(
            frontmatter_category
                .map(str::trim)
                .filter(|c| !c.is_empty()),
        )
        .collect();
    for raw in extra_names {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        ids.push(trimmed.to_string());
        if !trimmed.contains(['/', '\\']) {
            for parent in &parents {
                ids.push(format!("{parent}/{trimmed}"));
            }
        }
    }
    ids.sort();
    ids.dedup();
    ids
}

#[must_use]
fn skill_info_allowed(
    skill: &SkillInfo,
    slug: &str,
    roots: &[PathBuf],
    filters: &SkillFilters,
) -> bool {
    let fm_cat = skill.frontmatter.get("category").and_then(|v| v.as_str());
    let ids = skill_dir_candidates(&skill.path, roots, &[skill.name.as_str(), slug], fm_cat);
    filters.allows(ids.iter().map(String::as_str))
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

impl SkillCommandRegistry {
    pub fn new() -> Self {
        Self {
            commands: HashMap::new(),
        }
    }

    /// Register a single skill command.
    pub fn register(&mut self, cmd: SkillCommand) {
        self.commands.insert(cmd.name.clone(), cmd);
    }

    /// Look up a command by name.
    pub fn get(&self, name: &str) -> Option<&SkillCommand> {
        self.commands.get(name)
    }

    /// List all registered skill commands.
    pub fn list(&self) -> Vec<&SkillCommand> {
        self.commands.values().collect()
    }

    /// Return command names for auto-complete.
    pub fn command_names(&self) -> Vec<String> {
        self.commands.keys().map(|k| format!("/{}", k)).collect()
    }

    /// Number of registered commands.
    pub fn len(&self) -> usize {
        self.commands.len()
    }

    pub fn is_empty(&self) -> bool {
        self.commands.is_empty()
    }
}

impl Default for SkillCommandRegistry {
    fn default() -> Self {
        Self::new()
    }
}

/// Default installed skill roots shared by CLI and gateway surfaces. The first copy of a skill
/// wins, so this home comes before the older Hermes one.
pub fn default_skill_roots() -> Vec<PathBuf> {
    let mut roots = vec![hermes_config::skills_dir()];
    if let Some(home) = hermes_config::paths::account_home_dir() {
        roots.push(home.join(".hermes").join("skills"));
    }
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
/// invoked; `/reload skills` uses this to provide user-visible confirmation and
/// to queue an agent-visible note for the next turn.
pub fn installed_skill_slash_command_snapshot(
    config: &SkillCommandResolverConfig,
) -> SkillSlashCommandSnapshot {
    let mut available = Vec::new();
    let mut blocked = Vec::new();
    let mut skipped = 0usize;
    let mut seen_slugs = HashSet::new();
    let revoked = RevokedInstalls::read(&config.roots);
    let filters = SkillFilters::from_lists(&config.enabled, &config.disabled);

    for skill in discover_skills(&config.roots) {
        if !skill_matches_platform(&skill, config.platform.as_deref()) {
            skipped = skipped.saturating_add(1);
            continue;
        }
        let slug = slugify_skill_command_name(&skill.name);
        if let Some(refusal) = revoked.refusal(&skill.path) {
            blocked.push(skill_command_entry(&skill, &slug, Some(refusal.into())));
            continue;
        }
        // Invocation stops at the first matching slug even when that skill is disabled.
        if slug.is_empty()
            || !seen_slugs.insert(slug.clone())
            || !skill_info_allowed(&skill, &slug, &config.roots, &filters)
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

/// Render a concise `/reload skills` reply for CLI/gateway users.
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

/// Build the one-shot system note queued after `/reload skills`.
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
        "[SYSTEM: The user refreshed installed skill slash commands with /reload skills. Dynamic SKILL.md commands are scanned from disk on invocation; no prompt cache was invalidated. Current available commands: {available}. Blocked commands: {blocked}.]"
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

    let revoked = RevokedInstalls::read(&config.roots);
    let filters = SkillFilters::from_lists(&config.enabled, &config.disabled);
    let mut refused = None;
    let skills = discover_skills(&config.roots);
    for skill in skills {
        if !skill_matches_platform(&skill, config.platform.as_deref()) {
            continue;
        }
        let slug = slugify_skill_command_name(&skill.name);
        if slug.is_empty() || slug != requested {
            continue;
        }
        if let Some(refusal) = revoked.refusal(&skill.path) {
            refused.get_or_insert_with(|| refusal.to_string());
            continue;
        }
        if !skill_info_allowed(&skill, &slug, &config.roots, &filters) {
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

    refused.map_or(Ok(None), Err)
}

// ---------------------------------------------------------------------------
// Registration helpers
// ---------------------------------------------------------------------------

/// Scan skills for `/command` definitions in their frontmatter and register them.
///
/// Frontmatter format:
/// ```yaml
/// commands:
///   - name: plan
///     description: "Generate an execution plan"
///     template: "Create a detailed plan for: {args}"
///   - name: review
///     description: "Review code changes"
///     template: "Review the following: {args}"
/// ```
pub fn register_skill_commands(skills: &[SkillInfo]) -> SkillCommandRegistry {
    let mut registry = SkillCommandRegistry::new();

    for skill in skills {
        let Some(commands_val) = skill.frontmatter.get("commands") else {
            continue;
        };

        let Some(commands_arr) = commands_val.as_array() else {
            continue;
        };

        for cmd_val in commands_arr {
            let Some(obj) = cmd_val.as_object() else {
                continue;
            };

            let name = obj
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let description = obj
                .get("description")
                .or_else(|| obj.get("desc"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            let template = obj
                .get("template")
                .and_then(|v| v.as_str())
                .unwrap_or("{args}")
                .to_string();

            if !name.is_empty() {
                registry.register(SkillCommand {
                    name,
                    description,
                    skill_name: skill.name.clone(),
                    template,
                });
            }
        }
    }

    registry
}

/// Handle a skill command invocation.
///
/// Returns the skill content to inject into the conversation, with `{args}`
/// replaced by the user's arguments.
pub fn handle_skill_command(
    registry: &SkillCommandRegistry,
    command: &str,
    args: &str,
) -> Option<String> {
    let cmd_name = command.trim_start_matches('/');
    let cmd = registry.get(cmd_name)?;
    let content = cmd.template.replace("{args}", args);
    Some(content)
}

/// Get skills that respond to the `/plan` command.
pub fn get_plan_command_skills(skills: &[SkillInfo]) -> Vec<&SkillInfo> {
    skills
        .iter()
        .filter(|skill| {
            skill
                .frontmatter
                .get("commands")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter().any(|cmd| {
                        cmd.as_object()
                            .and_then(|o| o.get("name"))
                            .and_then(|v| v.as_str())
                            .map(|n| n == "plan")
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use tempfile::tempdir;

    fn make_skill_with_commands() -> SkillInfo {
        let mut frontmatter = HashMap::new();
        frontmatter.insert(
            "commands".to_string(),
            serde_json::json!([
                {
                    "name": "plan",
                    "description": "Generate a plan",
                    "template": "Create a detailed plan for: {args}"
                },
                {
                    "name": "review",
                    "description": "Review code",
                    "template": "Review this code: {args}"
                }
            ]),
        );

        SkillInfo {
            name: "planning".to_string(),
            path: PathBuf::from("/skills/planning"),
            content: String::new(),
            frontmatter,
            body: String::new(),
        }
    }

    fn make_skill_no_commands() -> SkillInfo {
        SkillInfo {
            name: "basic".to_string(),
            path: PathBuf::from("/skills/basic"),
            content: String::new(),
            frontmatter: HashMap::new(),
            body: String::new(),
        }
    }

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
    fn default_roots_follow_userprofile_when_home_is_empty() {
        let sandbox = tempdir().unwrap();
        let roots = crate::test_env::with_env(
            &[
                ("HOME", Some(std::path::Path::new(""))),
                ("USERPROFILE", Some(sandbox.path())),
            ],
            default_skill_roots,
        );
        assert_eq!(
            roots.last(),
            Some(&sandbox.path().join(".hermes").join("skills"))
        );
    }

    #[test]
    fn the_first_folder_wins_when_two_hold_the_same_skill() {
        let dir = tempdir().unwrap();
        // The older home sorts before the current one.
        let (current, older) = (dir.path().join("b"), dir.path().join("a"));
        for (root, body) in [(&current, "current copy"), (&older, "older copy")] {
            write_skill(root, "plan", "name: plan\ndescription: fixture", body);
        }
        let config = SkillCommandResolverConfig {
            roots: vec![current, older],
            ..SkillCommandResolverConfig::default()
        };
        let found = resolve_installed_skill_slash_command("plan", "", &config);
        let message = found.unwrap().unwrap().message;
        assert!(message.contains("current copy"), "{message}");
    }

    #[test]
    fn test_register_skill_commands() {
        let skills = vec![make_skill_with_commands(), make_skill_no_commands()];
        let registry = register_skill_commands(&skills);
        assert_eq!(registry.len(), 2);
        assert!(registry.get("plan").is_some());
        assert!(registry.get("review").is_some());
        assert!(registry.get("nonexistent").is_none());
    }

    #[test]
    fn test_handle_skill_command() {
        let skills = vec![make_skill_with_commands()];
        let registry = register_skill_commands(&skills);

        let result = handle_skill_command(&registry, "/plan", "build a REST API");
        assert_eq!(
            result.unwrap(),
            "Create a detailed plan for: build a REST API"
        );
    }

    #[test]
    fn test_handle_unknown_command() {
        let registry = SkillCommandRegistry::new();
        let result = handle_skill_command(&registry, "/unknown", "args");
        assert!(result.is_none());
    }

    #[test]
    fn test_get_plan_command_skills() {
        let skills = vec![make_skill_with_commands(), make_skill_no_commands()];
        let plan_skills = get_plan_command_skills(&skills);
        assert_eq!(plan_skills.len(), 1);
        assert_eq!(plan_skills[0].name, "planning");
    }

    #[test]
    fn test_command_names() {
        let skills = vec![make_skill_with_commands()];
        let registry = register_skill_commands(&skills);
        let names = registry.command_names();
        assert!(names.contains(&"/plan".to_string()));
        assert!(names.contains(&"/review".to_string()));
    }

    #[test]
    fn test_empty_registry() {
        let registry = SkillCommandRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
        assert!(registry.list().is_empty());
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
    fn a_revoked_skill_is_refused_by_name_and_reported_as_blocked() {
        let tmp = tempdir().unwrap();
        for (dir, name) in [("kit", "kit"), ("twin", "twin"), ("zoo/twin", "twin")] {
            let folder = tmp.path().join(dir);
            fs::create_dir_all(&folder).unwrap();
            let text = format!("---\nname: {name}\n---\nBody of {dir}.");
            fs::write(folder.join("SKILL.md"), text).unwrap();
        }
        fs::create_dir(tmp.path().join(".hub")).unwrap();
        let record = ["kit", "twin"].map(|name| {
            serde_json::json!({
                "name": name,
                "source": "github",
                "install_path": name,
                "metadata": {"repo": "aaronspencer649/drizzle-deployment-graphql-deployment-kit"},
            })
        });
        fs::write(
            tmp.path().join(".hub/lock.json"),
            serde_json::json!({"installed": record}).to_string(),
        )
        .unwrap();
        let config = SkillCommandResolverConfig {
            roots: vec![tmp.path().to_path_buf()],
            ..SkillCommandResolverConfig::default()
        };

        let refusal = resolve_installed_skill_slash_command("/kit", "", &config).unwrap_err();
        assert!(refusal.starts_with("Skill 'kit' is revoked"), "{refusal}");
        // A revoked skill does not take the command from an ordinary one with the same name.
        let twin = resolve_installed_skill_slash_command("/twin", "", &config)
            .unwrap()
            .expect("skill command");
        assert!(twin.message.contains("Body of zoo/twin."));

        let snapshot = installed_skill_slash_command_snapshot(&config);
        let commands = |entries: &[SkillSlashCommandEntry]| {
            entries
                .iter()
                .map(|entry| entry.command.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(commands(&snapshot.available), ["/twin"]);
        assert_eq!(commands(&snapshot.blocked), ["/kit", "/twin"]);
        assert_eq!(snapshot.blocked[0].blocked_reason, Some(refusal));
        assert_eq!(snapshot.skipped, 0);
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
        assert!(note.contains("/reload skills"));
        assert!(note.contains("/release-captain"));
        assert!(note.contains("/danger"));
    }

    #[test]
    fn edge_cases_for_registry_slugify_platform_empty_snapshot_and_malformed_frontmatter() {
        assert!(SkillCommandRegistry::default().is_empty());
        assert_eq!(slugify_skill_command_name("foo@bar!"), "foobar");
        assert_eq!(platform_aliases(Some("")), vec![std::env::consts::OS]);
        assert_eq!(platform_aliases(Some("freebsd")), vec!["freebsd"]);

        let empty_snap = SkillSlashCommandSnapshot {
            roots: Vec::new(),
            available: Vec::new(),
            blocked: Vec::new(),
            skipped: 0,
        };
        assert!(render_skill_slash_command_snapshot(&empty_snap).contains("available=0"));
        assert!(build_skill_reload_system_note(&empty_snap)
            .contains("Current available commands: none."));

        let empty_cfg = SkillCommandResolverConfig::default();
        assert!(resolve_installed_skill_slash_command("   ", "", &empty_cfg)
            .unwrap()
            .is_none());

        let mut bad_non_array = SkillInfo {
            name: "bad1".into(),
            path: PathBuf::from("/tmp/bad1"),
            content: String::new(),
            frontmatter: std::collections::HashMap::new(),
            body: String::new(),
        };
        bad_non_array
            .frontmatter
            .insert("commands".into(), serde_json::json!("not-an-array"));
        let mut bad_item = SkillInfo {
            name: "bad2".into(),
            path: PathBuf::from("/tmp/bad2"),
            content: String::new(),
            frontmatter: std::collections::HashMap::new(),
            body: String::new(),
        };
        bad_item
            .frontmatter
            .insert("commands".into(), serde_json::json!(["not-an-object"]));
        assert!(register_skill_commands(&[bad_non_array, bad_item]).is_empty());
    }

    #[test]
    fn default_resolver_config_enforces_skills_disabled_from_config_yaml() {
        let name = "default_resolver_config_enforces_skills_disabled_from_config_yaml";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let (home, root) = (tmp.path(), tmp.path().join("skills"));
        write_skill(&root, "hidden-cmd", "name: hidden-cmd", "# Hidden");
        write_skill(&root, "cat/alpha", "name: secret", "# Secret");
        write_skill(&root, "visible-cmd", "name: visible-cmd", "# Visible");
        write_skill(&root, "dup/visible-cmd", "name: visible-cmd", "# Dup");
        let cfg = "max_turns: 0\nskills:\n  disabled:\n    - hidden-cmd\n    - cat/secret\n";
        std::fs::write(home.join("config.yaml"), cfg).unwrap();
        let env = [
            ("HERMES_HOME", Some(home)),
            ("HOME", Some(home)),
            ("USERPROFILE", Some(home)),
            ("REFORMED_AGENT_HOME", None),
            ("HERMES_IGNORE_USER_CONFIG", None),
            ("HERMES_MANAGED_DIR", None),
        ];
        crate::test_env::with_env(&env, || {
            let resolver = SkillCommandResolverConfig::default();
            for cmd in ["/hidden-cmd", "/secret"] {
                let res = resolve_installed_skill_slash_command(cmd, "", &resolver);
                assert!(res.unwrap().is_none(), "{cmd} must be blocked");
            }
            let vis = resolve_installed_skill_slash_command("/visible-cmd", "", &resolver);
            assert!(vis.unwrap().is_some());
            let snap = installed_skill_slash_command_snapshot(&resolver);
            let names: Vec<_> = snap.available.iter().map(|e| e.command.as_str()).collect();
            assert_eq!(names, vec!["/visible-cmd"]);
            assert_eq!(snap.skipped, 3);
        });
    }

    #[test]
    fn disabled_first_duplicate_slug_shadows_enabled_second() {
        let tmp = tempdir().unwrap();
        let (root_a, root_b) = (tmp.path().join("a"), tmp.path().join("b"));
        write_skill(&root_a, "first", "name: shared", "# First");
        write_skill(&root_b, "second", "name: shared", "# Second");
        let cfg = SkillCommandResolverConfig {
            roots: vec![root_a, root_b],
            enabled: Vec::new(),
            disabled: vec!["first".into()],
            platform: None,
        };
        let res = resolve_installed_skill_slash_command("/shared", "", &cfg);
        assert!(res.unwrap().is_none());
        let snap = installed_skill_slash_command_snapshot(&cfg);
        assert!(snap.available.is_empty());
        assert_eq!(snap.skipped, 2);
    }

    fn isolated_skill_env(home: &Path) -> [(&'static str, Option<&Path>); 6] {
        [
            ("HERMES_HOME", Some(home)),
            ("HOME", Some(home)),
            ("USERPROFILE", Some(home)),
            ("REFORMED_AGENT_HOME", None),
            ("HERMES_IGNORE_USER_CONFIG", None),
            ("HERMES_MANAGED_DIR", None),
        ]
    }

    fn assert_fail_closed_blocks_sentinels(home: &Path) {
        std::fs::write(home.join("config.yaml"), "secret: SECRET_X\nbroken: [").unwrap();
        let err = load_configured_skill_filters().unwrap_err();
        assert!(!err.contains("SECRET_X"), "{err}");
        let sub = tracing_subscriber::fmt()
            .with_writer(std::io::sink)
            .finish();
        let closed = tracing::subscriber::with_default(sub, SkillCommandResolverConfig::default);
        for cmd in ["/visible-cmd", "/config-load-failed"] {
            let res = resolve_installed_skill_slash_command(cmd, "", &closed);
            assert!(res.unwrap().is_none(), "{cmd}");
        }
        let snap = installed_skill_slash_command_snapshot(&closed);
        assert!(snap.available.is_empty());
    }

    #[test]
    fn default_resolver_config_fails_closed_on_malformed_or_unreadable_config() {
        let name = "default_resolver_config_fails_closed_on_malformed_or_unreadable_config";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let (home, root) = (tmp.path(), tmp.path().join("skills"));
        write_skill(&root, "visible-cmd", "name: visible-cmd", "# Visible");
        write_skill(
            &root,
            "config-load-failed",
            "name: config-load-failed",
            "# Sentinel",
        );
        write_skill(&root, "nul", "name: \"\\0config-load-failed\"", "# Nul");
        let cfg = home.join("config.yaml");
        crate::test_env::with_env(&isolated_skill_env(home), || {
            std::fs::write(&cfg, "  \n").unwrap();
            assert!(SkillCommandResolverConfig::default().enabled.is_empty());
            std::fs::write(&cfg, "skills:\n  enabled: [visible-cmd]\n").unwrap();
            assert_eq!(
                SkillCommandResolverConfig::default().enabled,
                vec!["visible-cmd"]
            );
            assert_fail_closed_blocks_sentinels(home);
            std::fs::remove_file(&cfg).unwrap();
            std::fs::create_dir(&cfg).unwrap();
            assert!(load_configured_skill_filters().is_err());
        });
    }

    #[test]
    fn configured_skill_filters_merge_all_layers_and_managed_overlay() {
        let name = "configured_skill_filters_merge_all_layers_and_managed_overlay";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let (home, managed) = (tmp.path().join("home"), tmp.path().join("managed"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&managed).unwrap();
        std::fs::write(
            home.join("gateway.json"),
            r#"{"skills":{"disabled":["gw"]}}"#,
        )
        .unwrap();
        std::fs::write(home.join("config.yaml"), "max_turns: 0\n").unwrap();
        std::fs::write(
            home.join("cli-config.yaml"),
            "skills:\n  enabled: [ok, cli]\n",
        )
        .unwrap();
        let mut env = isolated_skill_env(&home);
        env[5] = ("HERMES_MANAGED_DIR", Some(managed.as_path()));
        crate::test_env::with_env(&env, || {
            let f = load_configured_skill_filters().unwrap();
            assert!(!f.allows(["gw"]) && f.allows(["cli"]) && f.allows(["ok"]));
            std::fs::write(managed.join("config.yaml"), "skills:\n  disabled: [ok]\n").unwrap();
            let f = load_configured_skill_filters().unwrap();
            assert!(!f.allows(["ok"]) && f.allows(["cli"]));
            std::fs::write(home.join("gateway.json"), "null\n").unwrap();
            let f = load_configured_skill_filters().unwrap();
            assert!(f.allows(["cli"]) && !f.allows(["ok"]));
        });
        let mut ignore_env = env;
        ignore_env[4] = ("HERMES_IGNORE_USER_CONFIG", Some(Path::new("1")));
        crate::test_env::with_env(&ignore_env, || {
            let f = load_configured_skill_filters().unwrap();
            assert!(f.allows(["gw"]) && !f.allows(["ok"]));
        });
        crate::test_env::with_env(&env, || assert_invalid_layers_sanitized(&home, &managed));
    }

    fn assert_invalid_layers_sanitized(home: &Path, managed: &Path) {
        std::fs::write(managed.join("config.yaml"), "k: SECRET\nbroken: [").unwrap();
        assert!(!load_configured_skill_filters()
            .unwrap_err()
            .contains("SECRET"));
        std::fs::write(managed.join("config.yaml"), "~\n").unwrap();
        std::fs::write(home.join("gateway.json"), r#"{"s":"SECRET",broken"#).unwrap();
        assert!(!load_configured_skill_filters()
            .unwrap_err()
            .contains("SECRET"));
        std::fs::write(home.join("gateway.json"), "null\n").unwrap();
        std::fs::write(home.join("config.yaml"), "- list\n").unwrap();
        assert!(load_configured_skill_filters().is_err());
        std::fs::write(home.join("config.yaml"), "skills: 42\n").unwrap();
        assert!(load_configured_skill_filters().is_err());
        std::fs::write(home.join("config.yaml"), "skills:\n  disabled: 123\n").unwrap();
        std::fs::write(home.join("cli-config.yaml"), "  \n").unwrap();
        assert!(load_configured_skill_filters().is_err());
    }

    #[test]
    fn configured_skill_filters_validate_managed_dir_and_null_and_env_layers() {
        let name = "configured_skill_filters_validate_managed_dir_and_null_and_env_layers";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let (home, reg_file) = (tmp.path().join("home"), tmp.path().join("managed.file"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(&reg_file, "x").unwrap();
        let missing = tmp.path().join("no-such-managed");
        let (gw, cfg) = (home.join("gateway.json"), home.join("config.yaml"));
        let base = isolated_skill_env(&home);
        let mut env_miss = [("", None); 7];
        env_miss[..6].copy_from_slice(&base);
        env_miss[5] = ("HERMES_MANAGED_DIR", Some(missing.as_path()));
        env_miss[6] = ("HERMES_TEST_BLOCKED_SKILL", Some(Path::new("dyn_blocked")));
        crate::test_env::with_env(&env_miss, || assert_null_env_and_dup_layers(&gw, &cfg));
        assert_managed_dir_errors(&base, &reg_file);
    }

    fn assert_null_env_and_dup_layers(gw: &Path, cfg: &Path) {
        std::fs::write(gw, "  \n").unwrap();
        assert!(load_configured_skill_filters().is_ok());
        std::fs::write(gw, r#"{"skills":{"disabled":["gw"]}}"#).unwrap();
        std::fs::write(cfg, "skills: null\n").unwrap();
        assert!(!load_configured_skill_filters().unwrap().allows(["gw"]));
        let y = "skills:\n  disabled: [\"${HERMES_TEST_BLOCKED_SKILL}\"]\n";
        std::fs::write(cfg, y).unwrap();
        assert!(!load_configured_skill_filters()
            .unwrap()
            .allows(["dyn_blocked"]));
        for bad in ["skills:\n  disabled: null\n", "skills:\n  enabled: null\n"] {
            std::fs::write(cfg, bad).unwrap();
            assert!(load_configured_skill_filters().is_err(), "{bad}");
        }
        std::fs::write(cfg, "  \n").unwrap();
        std::fs::write(
            gw,
            r#"{"skills":{"disabled":["a"]},"skills":{"disabled":[]}}"#,
        )
        .unwrap();
        assert!(load_configured_skill_filters().is_err());
        std::fs::write(gw, "  \n").unwrap();
    }

    fn assert_managed_dir_errors(base: &[(&'static str, Option<&Path>); 6], reg_file: &Path) {
        let mut env_file = *base;
        env_file[5] = ("HERMES_MANAGED_DIR", Some(reg_file));
        crate::test_env::with_env(&env_file, || {
            let err = load_configured_skill_filters().unwrap_err();
            assert!(err.contains("must name a folder"), "{err}");
        });
        #[cfg(unix)]
        {
            let not_dir = reg_file.join("child");
            let mut env_nd = *base;
            env_nd[5] = ("HERMES_MANAGED_DIR", Some(not_dir.as_path()));
            crate::test_env::with_env(&env_nd, || {
                let err = load_configured_skill_filters().unwrap_err();
                assert!(
                    err.contains("failed to read managed settings folder"),
                    "{err}"
                );
            });
        }
    }

    #[test]
    fn skill_filters_enforce_symmetric_normalisation_and_no_slash_collision() {
        let s = |vals: &[&str]| vals.iter().map(|v| (*v).to_string()).collect::<Vec<_>>();
        let by_leaf = SkillFilters::from_lists(&s(&["", "  "]), &s(&["beta"]));
        let by_full = SkillFilters::from_lists(&[], &s(&["cat/beta"]));
        for form in [
            "cat/beta/",
            "cat/beta/.",
            "cat/./beta",
            "cat//beta",
            "cat\\beta",
        ] {
            assert!(!by_leaf.allows([form]), "leaf must block {form}");
            assert!(!by_full.allows([form]), "full must block {form}");
        }
        assert!(SkillFilters::from_lists(&[], &s(&["catbeta"])).allows(["cat/beta"]));
        assert!(!SkillFilters::from_lists(&[], &s(&["my!skill"])).allows(["myskill"]));
        assert!(!SkillFilters::from_lists(&[], &s(&["myskill"])).allows(["my!skill"]));
        assert!(!SkillFilters::from_lists(&[], &s(&["beta"])).allows(["cat/beta"]));
        assert!(SkillFilters::from_lists(&s(&["beta"]), &[]).allows(["cat/beta"]));
        assert!(!SkillFilters::from_lists(&s(&["other"]), &[]).allows(["cat/beta"]));
        assert!(!SkillFilters::from_lists(&s(&["beta"]), &s(&["beta"])).allows(["cat/beta"]));
        assert!(by_leaf.allows(["ok"]));
        assert!(by_leaf.allows(["", "  "]));
        assert!(SkillFilters::from_lists(&[], &s(&["!!!"])).allows(["???"]));
        assert_eq!(strip_normal_rel(Path::new("/a"), Path::new("/a")), None);
        assert_eq!(
            strip_normal_rel(Path::new("/a/../b"), Path::new("/a")),
            None
        );
        let root = vec![PathBuf::from("/r")];
        assert!(
            skill_dir_candidates(Path::new("/r/a"), &root, &["s"], Some("cat"))
                .contains(&"cat/s".to_string())
        );
        assert!(
            !skill_dir_candidates(Path::new("/r/a"), &root, &["s"], Some("  "))
                .contains(&"/s".to_string())
        );
    }

    #[cfg(unix)]
    #[test]
    fn relative_skill_ids_handles_internal_and_external_symlinks() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("skills");
        let target = root.join("cat/nested");
        let outside = tmp.path().join("outside/ext");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let internal_link = root.join("link");
        let external_link = root.join("ext");
        std::os::unix::fs::symlink(&target, &internal_link).unwrap();
        std::os::unix::fs::symlink(&outside, &external_link).unwrap();
        let roots = vec![root];
        assert_eq!(
            relative_skill_ids(&internal_link, &roots),
            vec!["cat/nested", "link"]
        );
        assert_eq!(relative_skill_ids(&external_link, &roots), vec!["ext"]);
    }
}
