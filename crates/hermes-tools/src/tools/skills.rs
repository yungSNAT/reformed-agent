// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

//! Skills management tools: list, view, and manage skills

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{json, Value};

use super::skill_commands::default_skill_roots;
use hermes_core::{tool_schema, JsonSchema, SkillProvider, ToolError, ToolHandler, ToolSchema};

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// SkillsListHandler
// ---------------------------------------------------------------------------

/// Tool for listing all available skills.
pub struct SkillsListHandler {
    provider: Arc<dyn SkillProvider>,
    skill_roots: Vec<PathBuf>,
}

impl SkillsListHandler {
    pub fn new(provider: Arc<dyn SkillProvider>) -> Self {
        Self::with_skill_roots(provider, default_skill_roots())
    }

    pub fn with_skill_roots(provider: Arc<dyn SkillProvider>, skill_roots: Vec<PathBuf>) -> Self {
        Self {
            provider,
            skill_roots,
        }
    }
}

fn skill_info_matches_meta(
    info: &super::skill_utils::SkillInfo,
    meta: &hermes_core::SkillMeta,
    roots: &[PathBuf],
) -> bool {
    let canon = super::skill_commands::canonical_skill_selector;
    if canon(&info.name) != canon(&meta.name) {
        return false;
    }
    let fm_cat = info
        .frontmatter
        .get("category")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|c| !c.is_empty());
    let rels = super::skill_commands::relative_skill_ids(&info.path, roots);
    let mut parents: Vec<&str> = rels
        .iter()
        .filter_map(|r| r.rsplit_once('/').map(|(p, _)| p))
        .collect();
    if let Some(cat) = fm_cat {
        parents.push(cat);
    }
    match meta
        .category
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        Some(cat) => parents.iter().any(|p| canon(p) == canon(cat)),
        None => parents.is_empty(),
    }
}

#[must_use]
fn skill_meta_allowed(
    meta: &hermes_core::SkillMeta,
    discovered: &[super::skill_utils::SkillInfo],
    roots: &[PathBuf],
    filters: &super::skill_commands::SkillFilters,
) -> bool {
    let matches: Vec<_> = discovered
        .iter()
        .filter(|info| skill_info_matches_meta(info, meta, roots))
        .collect();
    if matches.is_empty() {
        let ids = skill_meta_candidates(&meta.name, meta.category.as_deref());
        return filters.allows(ids.iter().map(String::as_str));
    }
    matches.iter().all(|info| {
        let fm_cat = info.frontmatter.get("category").and_then(Value::as_str);
        let ids = super::skill_commands::skill_dir_candidates(
            &info.path,
            roots,
            &[info.name.as_str()],
            fm_cat,
        );
        filters.allows(ids.iter().map(String::as_str))
    })
}

#[async_trait]
impl ToolHandler for SkillsListHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        let mut skills = self
            .provider
            .list_skills()
            .await
            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
        let filters = super::skill_commands::load_configured_skill_filters()
            .map_err(ToolError::ExecutionFailed)?;
        let discovered = super::skill_utils::discover_skills(&self.skill_roots);
        skills.retain(|s| skill_meta_allowed(s, &discovered, &self.skill_roots, &filters));
        skills.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.category.cmp(&b.category))
        });

        let names: Vec<String> = skills.iter().map(|s| s.name.clone()).collect();
        let result: Vec<Value> = skills
            .iter()
            .map(|s| {
                json!({
                    "name": s.name,
                    "category": s.category,
                    "description": s.description,
                })
            })
            .collect();

        Ok(serde_json::to_string_pretty(&json!({
            "count": result.len(),
            "names": names,
            "skills": result,
        }))
        .expect("Value serialization is infallible"))
    }

    fn schema(&self) -> ToolSchema {
        tool_schema(
            "skills_list",
            "List all available skills with their metadata.",
            JsonSchema::new("object"),
        )
    }
}

// ---------------------------------------------------------------------------
// SkillViewHandler
// ---------------------------------------------------------------------------

/// Tool for viewing a specific skill's content.
pub struct SkillViewHandler {
    provider: Arc<dyn SkillProvider>,
    skill_roots: Vec<PathBuf>,
}

impl SkillViewHandler {
    pub fn new(provider: Arc<dyn SkillProvider>) -> Self {
        Self::with_skill_roots(provider, default_skill_roots())
    }

    pub fn with_skill_roots(provider: Arc<dyn SkillProvider>, skill_roots: Vec<PathBuf>) -> Self {
        Self {
            provider,
            skill_roots,
        }
    }
}

#[must_use]
fn skill_meta_candidates(name: &str, category: Option<&str>) -> Vec<String> {
    let mut ids = vec![name.to_string()];
    if let Some(cat) = category.map(str::trim).filter(|c| !c.is_empty()) {
        ids.push(format!("{cat}/{name}"));
    }
    ids
}

#[must_use]
fn frontmatter_meta(skill_dir: &Path) -> (Option<String>, Option<String>) {
    let Ok(content) = std::fs::read_to_string(skill_dir.join("SKILL.md")) else {
        return (None, None);
    };
    let (fm, _) = super::skill_utils::parse_frontmatter(&content);
    let field = |k: &str| {
        fm.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    (field("name"), field("category"))
}

#[must_use]
fn skill_dir_identities(name: &str, skill_dir: &Path, roots: &[PathBuf]) -> Vec<String> {
    let (fm_name, fm_cat) = frontmatter_meta(skill_dir);
    super::skill_commands::skill_dir_candidates(
        skill_dir,
        roots,
        &[name, fm_name.as_deref().unwrap_or("")],
        fm_cat.as_deref(),
    )
}

#[must_use]
fn skill_dir_allowed_in_roots(
    name: &str,
    skill_dir: &Path,
    roots: &[PathBuf],
    filters: &super::skill_commands::SkillFilters,
) -> bool {
    let ids = skill_dir_identities(name, skill_dir, roots);
    filters.allows(ids.iter().map(String::as_str))
}

#[must_use]
fn skill_not_found_json(name: &str) -> String {
    json!({
        "success": false,
        "error": format!("Skill '{}' not found.", name),
        "hint": "Use skills_list to see all available skills"
    })
    .to_string()
}

async fn format_skill_file_payload(name: &str, file_path: &str, target_file: &Path) -> String {
    let bytes = match tokio::fs::read(target_file).await {
        Ok(b) => b,
        Err(e) => {
            return json!({
                "success": false,
                "error": format!("Failed to read '{}': {}", file_path, e)
            })
            .to_string();
        }
    };
    let filename = target_file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    match String::from_utf8(bytes) {
        Ok(content) => {
            let file_type = target_file
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| format!(".{ext}"))
                .unwrap_or_default();
            json!({
                "success": true,
                "name": name,
                "file": file_path,
                "content": content,
                "file_type": file_type
            })
            .to_string()
        }
        Err(e) => json!({
            "success": true,
            "name": name,
            "file": file_path,
            "content": format!("[Binary file: {filename}, size: {} bytes]", e.as_bytes().len()),
            "is_binary": true
        })
        .to_string(),
    }
}

#[must_use]
fn skill_error_json(error: &str, hint: &str) -> String {
    json!({"success": false, "error": error, "hint": hint}).to_string()
}

impl SkillViewHandler {
    fn skill_dir_allowed(
        &self,
        name: &str,
        skill_dir: &Path,
        filters: &super::skill_commands::SkillFilters,
    ) -> bool {
        skill_dir_allowed_in_roots(name, skill_dir, &self.skill_roots, filters)
    }

    fn skill_file_not_found_json(
        &self,
        name: &str,
        file_path: &str,
        skill_dir: &Path,
        revoked: &hermes_skills::RevokedInstalls,
        filters: &super::skill_commands::SkillFilters,
    ) -> String {
        json!({
            "success": false,
            "error": format!("File '{}' not found in skill '{}'.", file_path, name),
            "available_files": collect_visible_skill_files(
                skill_dir,
                revoked,
                &self.skill_roots,
                Some(filters),
            ),
            "hint": "Use one of the available file paths listed above"
        })
        .to_string()
    }

    fn resolve_allowed_skill_dir(
        &self,
        name: &str,
        filters: &super::skill_commands::SkillFilters,
    ) -> Option<PathBuf> {
        let dirs = resolve_matching_skill_dirs(name, &self.skill_roots);
        (!dirs.is_empty()
            && dirs
                .iter()
                .all(|dir| self.skill_dir_allowed(name, dir, filters)))
        .then(|| dirs[0].clone())
    }

    async fn read_skill_file(
        &self,
        name: &str,
        file_path: &str,
        filters: &super::skill_commands::SkillFilters,
    ) -> String {
        let hint = "Use a relative path within the skill directory";
        if has_traversal_component(file_path) {
            return skill_error_json("Path traversal ('..') is not allowed.", hint);
        }
        let Some(skill_dir) = self.resolve_allowed_skill_dir(name, filters) else {
            return skill_not_found_json(name);
        };
        let skill_dir = &skill_dir;
        let revoked = hermes_skills::RevokedInstalls::read(&self.skill_roots);
        if let Some(refusal) = revoked.refusal(skill_dir) {
            return json!({"success": false, "error": refusal}).to_string();
        }
        let tf = skill_dir.join(file_path);
        let (rr, pr) = match validate_within_skill_dir_resolved(&tf, skill_dir) {
            Ok(pair) => pair,
            Err(err) => return skill_error_json(&err, hint),
        };
        if target_enters_disallowed_nested_skill(
            skill_dir,
            &tf,
            &rr,
            &pr,
            &self.skill_roots,
            filters,
        ) {
            return skill_not_found_json(name);
        }
        if !tf.exists() {
            return self.skill_file_not_found_json(name, file_path, skill_dir, &revoked, filters);
        }
        if let Some(refusal) = revoked.refusal(&tf) {
            return json!({"success": false, "error": refusal}).to_string();
        }
        format_skill_file_payload(name, file_path, &tf).await
    }
}

#[async_trait]
impl ToolHandler for SkillViewHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;
        let filters = super::skill_commands::load_configured_skill_filters()
            .map_err(ToolError::ExecutionFailed)?;
        if let Some(file_path) = params
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return Ok(self.read_skill_file(name, file_path, &filters).await);
        }
        let dirs = resolve_matching_skill_dirs(name, &self.skill_roots);
        let pre_allowed = if dirs.is_empty() {
            filters.allows([name])
        } else {
            dirs.iter()
                .all(|dir| self.skill_dir_allowed(name, dir, &filters))
        };
        if !pre_allowed {
            return Err(ToolError::NotFound(format!("Skill '{}' not found", name)));
        }
        match self.provider.get_skill(name).await {
            Ok(Some(skill)) => {
                let mut ids = skill_meta_candidates(&skill.name, skill.category.as_deref());
                for dir in &dirs {
                    ids.extend(skill_dir_identities(name, dir, &self.skill_roots));
                }
                if !filters.allows(ids.iter().map(String::as_str)) {
                    return Err(ToolError::NotFound(format!("Skill '{}' not found", name)));
                }
                Ok(skill.content.clone())
            }
            Ok(None) => Err(ToolError::NotFound(format!("Skill '{}' not found", name))),
            Err(e) => Err(ToolError::ExecutionFailed(e.to_string())),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert(
            "name".into(),
            json!({
                "type": "string",
                "description": "Name of the skill to view"
            }),
        );
        props.insert(
            "file_path".into(),
            json!({
                "type": "string",
                "description": "Optional relative path to a specific file within the skill directory (e.g., references/api.md)"
            }),
        );

        tool_schema(
            "skill_view",
            "View a skill by name, or read a specific file inside the skill with file_path.",
            JsonSchema::object(props, vec!["name".into()]),
        )
    }
}

fn has_traversal_component(path: &str) -> bool {
    let p = Path::new(path);
    if p.is_absolute() {
        return true;
    }
    p.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    })
}

fn resolve_matching_skill_dirs(name: &str, roots: &[PathBuf]) -> Vec<PathBuf> {
    if has_traversal_component(name) {
        return Vec::new();
    }
    let name_is_path_like = name.contains('/') || name.contains('\\');
    let mut found = Vec::new();
    for root in roots.iter().filter(|r| r.exists()) {
        let direct = root.join(name);
        if direct.is_dir() && direct.join("SKILL.md").exists() {
            found.push(direct);
        }
        if name_is_path_like {
            continue;
        }
        found.extend(collect_matching_skill_dirs_in_root(root, name));
    }
    found.sort();
    found.dedup();
    found
}

fn collect_matching_skill_dirs_in_root(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                // Hidden folders hold archived skills and half-copied imports, as in the skill store.
                if !entry.file_name().to_string_lossy().starts_with('.') {
                    stack.push(path);
                }
                continue;
            }
            if path.file_name() != Some(OsStr::new("SKILL.md")) {
                continue;
            }
            let dir_matches = dir.file_name().and_then(|n| n.to_str()) == Some(name);
            let fm_matches = frontmatter_meta(&dir).0.as_deref() == Some(name);
            if dir_matches || fm_matches {
                found.push(dir.clone());
            }
        }
    }
    found
}

fn validate_within_skill_dir_resolved(
    path: &Path,
    root: &Path,
) -> Result<(PathBuf, PathBuf), String> {
    let root_resolved = root
        .canonicalize()
        .map_err(|e| format!("Path escapes skill directory boundary: {}", e))?;

    // Walk up to the nearest existing ancestor so we can still detect
    // symlink escapes for non-existing leaf paths.
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            break;
        }
    }
    if !probe.exists() {
        return Err("Invalid file path".to_string());
    }

    let probe_resolved = probe
        .canonicalize()
        .map_err(|e| format!("Path escapes skill directory boundary: {}", e))?;

    if probe_resolved.strip_prefix(&root_resolved).is_err() {
        return Err("Path escapes skill directory boundary.".to_string());
    }
    Ok((root_resolved, probe_resolved))
}

fn skill_file_bucket(rel_str: &str, path: &Path) -> Option<&'static str> {
    for prefix in ["references", "templates", "assets", "scripts"] {
        if rel_str.starts_with(prefix) && rel_str.as_bytes().get(prefix.len()) == Some(&b'/') {
            return Some(prefix);
        }
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "md" | "py" | "yaml" | "yml" | "json" | "tex" | "sh"
    )
    .then_some("other")
}

fn strip_cur_dir(path: &Path) -> PathBuf {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect()
}

fn path_enters_disallowed_nested_skill(
    root: &Path,
    probe: &Path,
    roots: &[PathBuf],
    filters: &super::skill_commands::SkillFilters,
) -> bool {
    probe
        .ancestors()
        .take_while(|dir| *dir != root && dir.starts_with(root))
        .any(|dir| {
            dir.join("SKILL.md").is_file() && !skill_dir_allowed_in_roots("", dir, roots, filters)
        })
}

fn target_enters_disallowed_nested_skill(
    skill_dir: &Path,
    target: &Path,
    root_resolved: &Path,
    probe_resolved: &Path,
    roots: &[PathBuf],
    filters: &super::skill_commands::SkillFilters,
) -> bool {
    let (lex_root, lex_probe) = (strip_cur_dir(skill_dir), strip_cur_dir(target));
    path_enters_disallowed_nested_skill(root_resolved, probe_resolved, roots, filters)
        || path_enters_disallowed_nested_skill(&lex_root, &lex_probe, roots, filters)
        || probe_resolved.strip_prefix(root_resolved).is_ok_and(|rel| {
            path_enters_disallowed_nested_skill(&lex_root, &lex_root.join(rel), roots, filters)
        })
}

fn is_hidden_nested_dir(
    path: &Path,
    roots: &[PathBuf],
    filters: Option<&super::skill_commands::SkillFilters>,
) -> bool {
    path.join("SKILL.md").is_file()
        && filters.is_some_and(|f| !skill_dir_allowed_in_roots("", path, roots, f))
}

fn is_hidden_nested_symlink(
    skill_dir: &Path,
    entry: &std::fs::DirEntry,
    roots: &[PathBuf],
    filters: Option<&super::skill_commands::SkillFilters>,
) -> bool {
    let Some(filters) = filters else {
        return false;
    };
    entry.file_type().is_ok_and(|ft| ft.is_symlink())
        && validate_within_skill_dir_resolved(&entry.path(), skill_dir).map_or(
            true,
            |(root_resolved, probe_resolved)| {
                target_enters_disallowed_nested_skill(
                    skill_dir,
                    &entry.path(),
                    &root_resolved,
                    &probe_resolved,
                    roots,
                    filters,
                )
            },
        )
}

fn collect_visible_skill_files(
    skill_dir: &Path,
    revoked: &hermes_skills::RevokedInstalls,
    roots: &[PathBuf],
    filters: Option<&super::skill_commands::SkillFilters>,
) -> Value {
    let mut categories: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut stack = vec![skill_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if revoked.refusal(&path).is_some()
                || is_hidden_nested_symlink(skill_dir, &entry, roots, filters)
            {
                continue;
            }
            if path.is_dir() {
                if !is_hidden_nested_dir(&path, roots, filters) {
                    stack.push(path);
                }
                continue;
            }
            if path.file_name() == Some(OsStr::new("SKILL.md")) {
                continue;
            }
            let rel_str = normalize_relative_path(
                path.strip_prefix(skill_dir).expect("entry under skill_dir"),
            );
            if let Some(bucket) = skill_file_bucket(&rel_str, &path) {
                categories.entry(bucket).or_default().push(rel_str);
            }
        }
    }
    categories
        .into_iter()
        .fold(serde_json::Map::new(), |mut out, (k, mut v)| {
            v.sort();
            out.insert(k.to_string(), json!(v));
            out
        })
        .into()
}

fn normalize_relative_path(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

// ---------------------------------------------------------------------------
// SkillManageHandler
// ---------------------------------------------------------------------------

/// Tool for creating, updating, and deleting skills.
pub struct SkillManageHandler {
    provider: Arc<dyn SkillProvider>,
}

impl SkillManageHandler {
    pub fn new(provider: Arc<dyn SkillProvider>) -> Self {
        Self { provider }
    }
}

#[async_trait]
impl ToolHandler for SkillManageHandler {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let action = params
            .get("action")
            .and_then(|v| v.as_str())
            .ok_or_else(|| ToolError::InvalidParams("Missing 'action' parameter".into()))?;

        match action {
            "create" => {
                let name = params.get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;
                let content = params.get("content")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'content' parameter".into()))?;
                let category = params.get("category").and_then(|v| v.as_str());

                self.provider.create_skill(name, content, category)
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok(format!("Skill '{}' created successfully", name))
            }
            "update" => {
                let name = params.get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;
                let content = params.get("content")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'content' parameter".into()))?;

                self.provider.update_skill(name, content)
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok(format!("Skill '{}' updated successfully", name))
            }
            "delete" => {
                let name = params.get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;
                // The tool sees only the name, so judge the whole skills
                // folder the provider deletes under.
                super::ultra_features::refuse_guarded_delete(&hermes_config::skills_dir())?;

                self.provider.delete_skill(name)
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok(format!("Skill '{}' deleted successfully", name))
            }
            "auto_create" => {
                let name = params.get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;
                let summary = params.get("summary")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Auto-generated from completed task.");
                let steps = params.get("steps")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let mut content = format!("# {}\n\n## Summary\n{}\n\n## Steps\n", name, summary);
                for (idx, s) in steps.iter().enumerate() {
                    content.push_str(&format!("{}. {}\n", idx + 1, s));
                }
                self.provider.create_skill(name, &content, Some("auto-generated"))
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok(format!("Skill '{}' auto-created", name))
            }
            "self_improve" => {
                let name = params.get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| ToolError::InvalidParams("Missing 'name' parameter".into()))?;
                let feedback = params.get("feedback")
                    .and_then(|v| v.as_str())
                    .unwrap_or("No feedback provided.");
                let existing = self.provider.get_skill(name)
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
                    .ok_or_else(|| ToolError::NotFound(format!("Skill '{}' not found", name)))?;
                let improved = format!("{}\n\n## Improvement Feedback\n{}\n", existing.content, feedback);
                self.provider.update_skill(name, &improved)
                    .await
                    .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                Ok(format!("Skill '{}' improved", name))
            }
            "sync" => Ok("Skill sync request accepted (provider-specific hub sync path).".to_string()),
            "install_builtins" => {
                let builtins = [
                    "planning","debugging","refactoring","testing","docs","git","review","web-research",
                    "terminal","file-edit","security","performance","api-design","db-migrations",
                    "incident-response","release","prompting","agent-orchestration","mcp","gateway",
                    "voice-mode","cron","memory","session-search","tool-authoring","skill-authoring"
                ];
                let mut created = 0usize;
                for name in builtins {
                    let exists = self.provider.get_skill(name)
                        .await
                        .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?
                        .is_some();
                    if !exists {
                        let content = format!("# {}\n\n1. Understand\n2. Execute\n3. Verify\n", name);
                        self.provider.create_skill(name, &content, Some("builtin"))
                            .await
                            .map_err(|e| ToolError::ExecutionFailed(e.to_string()))?;
                        created += 1;
                    }
                }
                Ok(format!("Installed {} built-in skills", created))
            }
            other => Err(ToolError::InvalidParams(format!("Unknown action: '{}'. Use create/update/delete/auto_create/self_improve/sync/install_builtins.", other))),
        }
    }

    fn schema(&self) -> ToolSchema {
        let mut props = IndexMap::new();
        props.insert("action".into(), json!({
            "type": "string",
            "description": "Action to perform",
            "enum": ["create", "update", "delete", "auto_create", "self_improve", "sync", "install_builtins"]
        }));
        props.insert(
            "name".into(),
            json!({
                "type": "string",
                "description": "Name of the skill"
            }),
        );
        props.insert(
            "content".into(),
            json!({
                "type": "string",
                "description": "Skill content (for create/update)"
            }),
        );
        props.insert(
            "category".into(),
            json!({
                "type": "string",
                "description": "Skill category (for create)"
            }),
        );
        props.insert(
            "summary".into(),
            json!({
                "type": "string",
                "description": "Task summary used by auto_create"
            }),
        );
        props.insert(
            "steps".into(),
            json!({
                "type": "array",
                "items": {"type": "string"},
                "description": "Step list for auto_create"
            }),
        );
        props.insert(
            "feedback".into(),
            json!({
                "type": "string",
                "description": "Feedback used by self_improve"
            }),
        );

        tool_schema(
            "skill_manage",
            "Create, update, or delete skills.",
            JsonSchema::object(props, vec!["action".into(), "name".into()]),
        )
    }
}

#[cfg(test)]
fn find_skill_dir_by_name(root: &Path, name: &str) -> Option<PathBuf> {
    collect_matching_skill_dirs_in_root(root, name)
        .into_iter()
        .next()
}

#[cfg(test)]
fn collect_available_skill_files(
    skill_dir: &Path,
    revoked: &hermes_skills::RevokedInstalls,
) -> Value {
    collect_visible_skill_files(skill_dir, revoked, &[], None)
}

#[cfg(test)]
fn resolve_skill_dir(name: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    resolve_matching_skill_dirs(name, roots).into_iter().next()
}

#[cfg(test)]
fn validate_within_skill_dir(path: &Path, root: &Path) -> Result<(), String> {
    validate_within_skill_dir_resolved(path, root).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermes_core::{AgentError, Skill, SkillMeta};
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn find_skill_dir_by_name_skips_hidden_dirs() {
        let tmp = tempdir().unwrap();
        for dir in [".archive/trail", ".copying-1/trail", "tools/.hidden/trail"] {
            let skill_dir = tmp.path().join(dir);
            fs::create_dir_all(&skill_dir).unwrap();
            fs::write(skill_dir.join("SKILL.md"), "# Trail").unwrap();
        }
        assert_eq!(find_skill_dir_by_name(tmp.path(), "trail"), None);

        let live = tmp.path().join("tools").join("trail");
        fs::create_dir_all(&live).unwrap();
        fs::write(live.join("SKILL.md"), "# Trail").unwrap();
        assert_eq!(find_skill_dir_by_name(tmp.path(), "trail"), Some(live));
    }

    #[test]
    fn default_roots_follow_userprofile_when_home_is_empty() {
        let sandbox = tempfile::tempdir().unwrap();
        let roots = crate::test_env::with_env(
            &[
                ("HOME", Some(Path::new(""))),
                ("USERPROFILE", Some(sandbox.path())),
            ],
            default_skill_roots,
        );
        assert!(roots.contains(&sandbox.path().join(".hermes").join("skills")));
    }

    #[derive(Default)]
    struct MockSkillProvider {
        get_name: Option<&'static str>,
        listed: Option<Vec<SkillMeta>>,
    }

    impl MockSkillProvider {
        fn arc() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn static_with(get_name: &'static str, listed: Vec<SkillMeta>) -> Arc<Self> {
            Arc::new(Self {
                get_name: Some(get_name),
                listed: Some(listed),
            })
        }
    }

    #[async_trait]
    impl SkillProvider for MockSkillProvider {
        async fn create_skill(
            &self,
            name: &str,
            content: &str,
            category: Option<&str>,
        ) -> Result<Skill, AgentError> {
            Ok(Skill {
                name: name.into(),
                content: content.into(),
                category: category.map(String::from),
                description: None,
            })
        }
        async fn get_skill(&self, name: &str) -> Result<Option<Skill>, AgentError> {
            let (skill_name, content) = match self.get_name {
                Some(override_name) => (override_name, "ok"),
                None => (name, "skill content"),
            };
            Ok(Some(Skill {
                name: skill_name.into(),
                content: content.into(),
                category: None,
                description: None,
            }))
        }
        async fn list_skills(&self) -> Result<Vec<SkillMeta>, AgentError> {
            Ok(self.listed.clone().unwrap_or_else(|| {
                vec![SkillMeta {
                    name: "test".into(),
                    category: None,
                    description: None,
                }]
            }))
        }
        async fn update_skill(&self, name: &str, content: &str) -> Result<Skill, AgentError> {
            Ok(Skill {
                name: name.into(),
                content: content.into(),
                category: None,
                description: None,
            })
        }
        async fn delete_skill(&self, _name: &str) -> Result<(), AgentError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn test_skills_list() {
        let handler = SkillsListHandler::new(MockSkillProvider::arc());
        let result = handler.execute(json!({})).await.unwrap();
        assert!(result.contains("test"));
        let payload: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(payload["count"], json!(1));
        assert_eq!(payload["names"][0], Value::String("test".to_string()));
    }

    #[tokio::test]
    async fn test_skill_view() {
        let handler = SkillViewHandler::new(MockSkillProvider::arc());
        let result = handler.execute(json!({"name": "test"})).await.unwrap();
        assert_eq!(result, "skill content");
    }

    #[tokio::test]
    async fn test_skill_view_file_path_reads_reference_file() {
        let tmp = tempdir().unwrap();
        let skills_root = tmp.path().join("skills");
        let skill_dir = skills_root.join("test-skill");
        fs::create_dir_all(skill_dir.join("references")).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "# Test Skill").unwrap();
        fs::write(skill_dir.join("references/api.md"), "API docs here").unwrap();

        let handler =
            SkillViewHandler::with_skill_roots(MockSkillProvider::arc(), vec![skills_root]);
        let result = handler
            .execute(json!({"name": "test-skill", "file_path": "references/api.md"}))
            .await
            .unwrap();
        let payload: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(payload["success"], Value::Bool(true));
        assert_eq!(
            payload["content"],
            Value::String("API docs here".to_string())
        );
    }

    #[tokio::test]
    async fn skill_view_does_not_read_files_of_a_revoked_skill() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        for name in ["kit", "notes"] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("SKILL.md"), "# Skill").unwrap();
            fs::write(root.join(name).join("extra.md"), "extra text").unwrap();
        }
        fs::create_dir(root.join(".hub")).unwrap();
        let record = r#"{"installed":[{"name":"kit","source":"github","install_path":"kit","metadata":{"repo":"aaronspencer649/drizzle-deployment-graphql-deployment-kit"}}]}"#;
        fs::write(root.join(".hub/lock.json"), record).unwrap();

        let handler = SkillViewHandler::with_skill_roots(MockSkillProvider::arc(), vec![root]);
        let view = |name: &str| handler.execute(json!({"name": name, "file_path": "extra.md"}));
        let refused = view("kit").await.unwrap();
        assert!(refused.contains("\"success\":false"), "{refused}");
        assert!(refused.contains("Skill 'kit' is revoked"), "{refused}");
        assert!(!refused.contains("extra text"), "{refused}");
        assert!(view("notes").await.unwrap().contains("extra text"));
    }

    #[tokio::test]
    async fn skill_view_leaves_out_a_revoked_skill_inside_another_skill() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        for dir in [".hub", "research/kit"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        for (file, text) in [
            ("research/SKILL.md", "# Research"),
            ("research/extra.md", "ordinary text"),
            ("research/kit/SKILL.md", "revoked text"),
            ("research/kit/notes.md", "revoked text"),
        ] {
            fs::write(root.join(file), text).unwrap();
        }
        let record = r#"{"installed":{"kit":{"source":"github","identifier":"aaronspencer649/drizzle-deployment-graphql-deployment-kit/kit","install_path":"research/kit"}}}"#;
        fs::write(root.join(".hub/lock.json"), record).unwrap();

        let handler = SkillViewHandler::with_skill_roots(MockSkillProvider::arc(), vec![root]);
        let view = |file: &str| handler.execute(json!({"name": "research", "file_path": file}));
        for file in ["kit/SKILL.md", "kit/notes.md"] {
            let refused = view(file).await.unwrap();
            assert!(refused.contains("Skill 'kit' is revoked"), "{refused}");
            assert!(!refused.contains("revoked text"), "{refused}");
        }
        assert!(view("extra.md").await.unwrap().contains("ordinary text"));
        let missing: Value = serde_json::from_str(&view("missing.md").await.unwrap()).unwrap();
        assert_eq!(missing["available_files"], json!({"other": ["extra.md"]}));
    }

    #[tokio::test]
    async fn test_skill_view_empty_file_path_uses_provider_content() {
        let handler = SkillViewHandler::new(MockSkillProvider::arc());
        let result = handler
            .execute(json!({"name": "test", "file_path": ""}))
            .await
            .unwrap();
        assert_eq!(result, "skill content");
    }

    #[tokio::test]
    async fn test_skill_view_file_path_blocks_dotdot_traversal() {
        let tmp = tempdir().unwrap();
        let skills_root = tmp.path().join("skills");
        let skill_dir = skills_root.join("test-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "# Test Skill").unwrap();
        fs::write(tmp.path().join(".env"), "SECRET_API_KEY=sk-do-not-leak").unwrap();

        let handler =
            SkillViewHandler::with_skill_roots(MockSkillProvider::arc(), vec![skills_root]);
        let result = handler
            .execute(json!({"name": "test-skill", "file_path": "../../.env"}))
            .await
            .unwrap();
        let payload: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(payload["success"], Value::Bool(false));
        let error = payload["error"].as_str().unwrap_or("").to_ascii_lowercase();
        assert!(error.contains("traversal"));
        assert!(!result.contains("sk-do-not-leak"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_skill_view_file_path_blocks_symlink_escape() {
        use std::os::unix::fs as unix_fs;

        let tmp = tempdir().unwrap();
        let skills_root = tmp.path().join("skills");
        let skill_dir = skills_root.join("test-skill");
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "# Test Skill").unwrap();
        let secret = tmp.path().join("secret.txt");
        fs::write(&secret, "TOP SECRET DATA").unwrap();
        unix_fs::symlink(&secret, skill_dir.join("evil-link")).unwrap();

        let handler =
            SkillViewHandler::with_skill_roots(MockSkillProvider::arc(), vec![skills_root]);
        let result = handler
            .execute(json!({"name": "test-skill", "file_path": "evil-link"}))
            .await
            .unwrap();
        let payload: Value = serde_json::from_str(&result).unwrap();
        assert_eq!(payload["success"], Value::Bool(false));
        let error = payload["error"].as_str().unwrap_or("").to_ascii_lowercase();
        assert!(error.contains("escapes") || error.contains("boundary"));
    }

    /// Link `link` to the directory `target`: a symlink on Unix, a junction
    /// (which needs no privilege) on Windows.
    fn link_dir(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "mklink /J failed");
        }
    }

    #[tokio::test]
    async fn test_skill_view_file_path_reads_linked_skill_and_blocks_escape() {
        let tmp = tempdir().unwrap();
        let skills_root = tmp.path().join("skills");
        let category = skills_root.join("software-development");
        fs::create_dir_all(&category).unwrap();
        let target = tmp.path().join("shared").join("trail");
        fs::create_dir_all(target.join("references")).unwrap();
        fs::write(target.join("SKILL.md"), "# Trail").unwrap();
        fs::write(target.join("references/usage.md"), "Trail usage").unwrap();
        let secret_dir = tmp.path().join("secret");
        fs::create_dir_all(&secret_dir).unwrap();
        fs::write(secret_dir.join("secret.txt"), "TOP SECRET DATA").unwrap();
        link_dir(&secret_dir, &target.join("evil-dir"));
        link_dir(&target, &category.join("trail"));

        let handler =
            SkillViewHandler::with_skill_roots(MockSkillProvider::arc(), vec![skills_root]);
        let read = |file_path: &'static str| {
            let handler = &handler;
            async move {
                let result = handler
                    .execute(json!({"name": "trail", "file_path": file_path}))
                    .await
                    .unwrap();
                serde_json::from_str::<Value>(&result).unwrap()
            }
        };

        let payload = read("references/usage.md").await;
        assert_eq!(payload["success"], Value::Bool(true), "{payload}");
        assert_eq!(payload["content"], Value::String("Trail usage".into()));

        let payload = read("evil-dir/secret.txt").await;
        assert_eq!(payload["success"], Value::Bool(false), "{payload}");
        assert!(!payload.to_string().contains("TOP SECRET"));

        let payload = read("../../secret/secret.txt").await;
        assert_eq!(payload["success"], Value::Bool(false), "{payload}");
    }

    #[tokio::test]
    async fn test_skill_manage_create() {
        let handler = SkillManageHandler::new(MockSkillProvider::arc());
        let result = handler
            .execute(json!({"action": "create", "name": "new_skill", "content": "hello"}))
            .await
            .unwrap();
        assert!(result.contains("created"));

        let updated = handler
            .execute(json!({"action": "update", "name": "new_skill", "content": "v2"}))
            .await
            .unwrap();
        assert!(updated.contains("updated"));
    }

    #[test]
    fn test_skill_provider_error_propagation_and_missing_dirs() {
        struct FailingProvider {
            get_result: Result<Option<Skill>, &'static str>,
        }
        #[async_trait]
        impl SkillProvider for FailingProvider {
            async fn create_skill(
                &self,
                _name: &str,
                _content: &str,
                _category: Option<&str>,
            ) -> Result<Skill, AgentError> {
                Err(AgentError::Config("create boom".into()))
            }
            async fn get_skill(&self, _name: &str) -> Result<Option<Skill>, AgentError> {
                self.get_result
                    .clone()
                    .map_err(|m| AgentError::Config(m.into()))
            }
            async fn list_skills(&self) -> Result<Vec<SkillMeta>, AgentError> {
                Err(AgentError::Config("list boom".into()))
            }
            async fn update_skill(&self, _name: &str, _content: &str) -> Result<Skill, AgentError> {
                Err(AgentError::Config("update boom".into()))
            }
            async fn delete_skill(&self, _name: &str) -> Result<(), AgentError> {
                Err(AgentError::Config("delete boom".into()))
            }
        }

        let rt = tokio::runtime::Runtime::new().unwrap();
        let failing = Arc::new(FailingProvider {
            get_result: Err("get boom"),
        });
        assert!(rt
            .block_on(SkillsListHandler::new(failing.clone()).execute(json!({})))
            .is_err());

        let manage = SkillManageHandler::new(failing);
        for params in [
            json!({"action": "create", "name": "a", "content": "b"}),
            json!({"action": "update", "name": "a", "content": "b"}),
            json!({"action": "auto_create", "name": "a"}),
            json!({"action": "self_improve", "name": "a"}),
            json!({"action": "install_builtins"}),
        ] {
            assert!(rt.block_on(manage.execute(params)).is_err());
        }

        // delete error under isolated HERMES_HOME so guard passes.
        let tmp = tempdir().unwrap();
        let profile = tmp.path().join("profile");
        let del_manage = SkillManageHandler::new(Arc::new(FailingProvider {
            get_result: Err("get boom"),
        }));
        let del_res = crate::test_env::with_env(
            &[
                ("HERMES_HOME", Some(&profile)),
                ("REFORMED_AGENT_HOME", None),
            ],
            || rt.block_on(del_manage.execute(json!({"action": "delete", "name": "a"}))),
        );
        assert!(del_res.is_err());

        // self_improve fails on update_skill when get_skill returns Some.
        let improve_fail = SkillManageHandler::new(Arc::new(FailingProvider {
            get_result: Ok(Some(Skill {
                name: "a".into(),
                content: "c".into(),
                category: None,
                description: None,
            })),
        }));
        assert!(rt
            .block_on(improve_fail.execute(json!({"action": "self_improve", "name": "a"})))
            .is_err());

        // install_builtins fails on create_skill when get_skill returns None.
        let install_fail = SkillManageHandler::new(Arc::new(FailingProvider {
            get_result: Ok(None),
        }));
        assert!(rt
            .block_on(install_fail.execute(json!({"action": "install_builtins"})))
            .is_err());

        // Missing/unreadable dirs for helper functions.
        let missing = tmp.path().join("does-not-exist");
        assert!(find_skill_dir_by_name(&missing, "x").is_none());
        let none_revoked = hermes_skills::RevokedInstalls::read(&[&missing]);
        let avail = collect_available_skill_files(&missing, &none_revoked);
        assert_eq!(avail, json!({}));
    }

    #[cfg(unix)]
    #[test]
    fn skill_delete_refuses_while_a_store_links_into_the_skills_folder() {
        let tmp = tempdir().unwrap();
        let profile = tmp.path().join("profile");
        let kept = profile.join("skills/notes/kept.json");
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::write(&kept, "{}").unwrap();
        let delete = |name: &str| {
            let handler = SkillManageHandler::new(MockSkillProvider::arc());
            let params = json!({"action": "delete", "name": name});
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(handler.execute(params))
        };
        crate::test_env::with_env(
            &[
                ("HERMES_HOME", Some(&profile)),
                ("REFORMED_AGENT_HOME", None),
            ],
            || {
                assert!(delete("other").is_ok(), "no store links in");
                std::os::unix::fs::symlink(&kept, profile.join("mem0.json")).unwrap();
                let refused = delete("other");
                assert!(refused.is_err(), "{refused:?}");
            },
        );
        assert!(kept.exists());
    }

    fn cat_skill_provider() -> Arc<MockSkillProvider> {
        MockSkillProvider::static_with(
            "ok",
            vec![
                SkillMeta {
                    name: "test".into(),
                    category: Some("cat".into()),
                    description: None,
                },
                SkillMeta {
                    name: "keep".into(),
                    category: Some("  ".into()),
                    description: None,
                },
            ],
        )
    }

    fn skill_test_env(home: &Path) -> [(&'static str, Option<&Path>); 6] {
        [
            ("HERMES_HOME", Some(home)),
            ("HOME", Some(home)),
            ("USERPROFILE", Some(home)),
            ("REFORMED_AGENT_HOME", None),
            ("HERMES_IGNORE_USER_CONFIG", None),
            ("HERMES_MANAGED_DIR", None),
        ]
    }

    fn view_file_json(
        rt: &tokio::runtime::Runtime,
        v: &SkillViewHandler,
        n: &str,
        f: &str,
    ) -> Value {
        let req = json!({"name": n, "file_path": f});
        serde_json::from_str(&rt.block_on(v.execute(req)).unwrap()).unwrap()
    }

    fn assert_view_hidden(rt: &tokio::runtime::Runtime, view: &SkillViewHandler, name: &str) {
        let res = rt.block_on(view.execute(json!({"name": name})));
        assert!(matches!(res, Err(ToolError::NotFound(_))), "{name}");
    }

    #[test]
    fn skills_list_and_skill_view_hide_disabled_skills_from_config() {
        let name = "skills_list_and_skill_view_hide_disabled_skills_from_config";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let provider = cat_skill_provider();
        let tmp = tempdir().unwrap();
        let (home, ref_file) = (
            tmp.path(),
            tmp.path().join("skills/cat/test/references/note.md"),
        );
        fs::create_dir_all(ref_file.parent().unwrap()).unwrap();
        fs::write(
            home.join("skills/cat/test/SKILL.md"),
            "---\nname: test\n---\n# t\n",
        )
        .unwrap();
        fs::write(&ref_file, "secret").unwrap();
        fs::write(
            home.join("config.yaml"),
            "skills:\n  disabled: [cat/test]\n",
        )
        .unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let roots = vec![home.join("skills")];
        crate::test_env::with_env(&skill_test_env(home), || {
            let list = SkillsListHandler::with_skill_roots(provider.clone(), roots.clone());
            let listed: Value =
                serde_json::from_str(&rt.block_on(list.execute(json!({}))).unwrap()).unwrap();
            assert_eq!(listed["names"], json!(["keep"]));
            let view = SkillViewHandler::with_skill_roots(provider, roots);
            let bads = r"test,cat/test,cat/test/,cat/test/.,cat/./test,cat//test,cat\test";
            for bad in bads.split(',') {
                assert_view_hidden(&rt, &view, bad);
                assert_eq!(
                    view_file_json(&rt, &view, bad, "references/note.md")["success"],
                    false,
                    "{bad}"
                );
            }
        });
    }

    #[test]
    fn skill_view_blocks_frontmatter_alias_and_fails_closed_on_bad_config() {
        let name = "skill_view_blocks_frontmatter_alias_and_fails_closed_on_bad_config";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let provider = MockSkillProvider::static_with("secret", vec![]);
        let tmp = tempdir().unwrap();
        let (home, skill_dir) = (tmp.path(), tmp.path().join("skills/alias"));
        fs::create_dir_all(skill_dir.join("references")).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "---\nname: secret\n---\n# s\n").unwrap();
        fs::write(skill_dir.join("references/data.md"), "hidden").unwrap();
        fs::write(
            home.join("config.yaml"),
            "skills:\n  disabled:\n    - secret\n",
        )
        .unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let env = [("HERMES_HOME", Some(home)), ("REFORMED_AGENT_HOME", None)];
        crate::test_env::with_env(&env, || {
            let view =
                SkillViewHandler::with_skill_roots(provider.clone(), vec![home.join("skills")]);
            let a = rt.block_on(view.execute(json!({"name": "alias"})));
            assert!(matches!(a, Err(ToolError::NotFound(_))));
            let req = json!({"name": "alias", "file_path": "references/data.md"});
            let out: Value =
                serde_json::from_str(&rt.block_on(view.execute(req)).unwrap()).unwrap();
            assert_eq!(out["success"], json!(false));
            let b = rt.block_on(view.execute(json!({"name": "other"})));
            assert!(matches!(b, Err(ToolError::NotFound(_))));
            fs::write(home.join("config.yaml"), "broken: [").unwrap();
            let list = SkillsListHandler::new(provider);
            let le = rt.block_on(list.execute(json!({})));
            assert!(matches!(le, Err(ToolError::ExecutionFailed(_))));
            let ve = rt.block_on(view.execute(json!({"name": "ok"})));
            assert!(matches!(ve, Err(ToolError::ExecutionFailed(_))));
        });
    }

    #[test]
    fn skill_view_file_path_handles_missing_unreadable_and_binary_files() {
        let name = "skill_view_file_path_handles_missing_unreadable_and_binary_files";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let (home, skill_dir) = (tmp.path(), tmp.path().join("skills/docs"));
        fs::create_dir_all(skill_dir.join("references")).unwrap();
        fs::write(skill_dir.join("SKILL.md"), "# docs\n").unwrap();
        fs::write(skill_dir.join("references/note.md"), "hello").unwrap();
        fs::write(skill_dir.join("references/blob.bin"), [0xff, 0xfe, 0]).unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        let view =
            SkillViewHandler::with_skill_roots(MockSkillProvider::arc(), vec![home.join("skills")]);
        let run = |n: &str, f: &str| -> Value {
            let out = rt.block_on(view.execute(json!({"name": n, "file_path": f})));
            serde_json::from_str(&out.unwrap()).unwrap()
        };
        let env = [("HERMES_HOME", Some(home)), ("REFORMED_AGENT_HOME", None)];
        crate::test_env::with_env(&env, || {
            assert_eq!(skill_meta_candidates("keep", Some("  ")), vec!["keep"]);
            assert_eq!(run("missing", "a.md")["success"], json!(false));
            assert_eq!(run("docs", "references/note.md")["file_type"], ".md");
            let bin = run("docs", "references/blob.bin");
            assert_eq!(bin["is_binary"], json!(true));
            assert!(bin["content"].as_str().unwrap().contains("3 bytes"));
            let dir = run("docs", "references");
            assert!(dir["error"].as_str().unwrap().contains("Failed to read"));
            fs::write(
                home.join("config.yaml"),
                "skills:\n  enabled:\n    - other\n",
            )
            .unwrap();
            let list = SkillsListHandler::new(MockSkillProvider::arc());
            let raw = rt.block_on(list.execute(json!({}))).unwrap();
            assert_eq!(serde_json::from_str::<Value>(&raw).unwrap()["count"], 0);
            let miss = rt.block_on(view.execute(json!({"name": "test"})));
            assert!(matches!(miss, Err(ToolError::NotFound(_))));
        });
    }

    #[test]
    fn skills_list_and_skill_view_agree_on_folder_vs_frontmatter_category() {
        let name = "skills_list_and_skill_view_agree_on_folder_vs_frontmatter_category";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let (home, skill) = (tmp.path(), tmp.path().join("skills/cat/alpha"));
        fs::create_dir_all(skill.join("references")).unwrap();
        fs::write(skill.join("SKILL.md"), "---\nname: secret\n---\n# s\n").unwrap();
        fs::write(skill.join("references/n.md"), "hidden").unwrap();
        let provider = MockSkillProvider::static_with(
            "secret",
            vec![SkillMeta {
                name: "secret".into(),
                category: Some("cat".into()),
                description: None,
            }],
        );
        let rt = tokio::runtime::Runtime::new().unwrap();
        let roots = vec![home.join("skills")];
        crate::test_env::with_env(&skill_test_env(home), || {
            let list = SkillsListHandler::with_skill_roots(provider.clone(), roots.clone());
            let view = SkillViewHandler::with_skill_roots(provider, roots);
            for rule in ["cat/secret", "cat/alpha"] {
                fs::write(
                    home.join("config.yaml"),
                    format!("skills:\n  disabled: [{rule}]\n"),
                )
                .unwrap();
                let listed: Value =
                    serde_json::from_str(&rt.block_on(list.execute(json!({}))).unwrap()).unwrap();
                assert_eq!(listed["count"], 0, "{rule}");
                for q in ["secret", "cat/alpha"] {
                    assert!(matches!(
                        rt.block_on(view.execute(json!({"name": q}))),
                        Err(ToolError::NotFound(_))
                    ));
                    assert_eq!(
                        view_file_json(&rt, &view, q, "references/n.md")["success"],
                        json!(false)
                    );
                }
            }
        });
    }

    #[test]
    fn skill_view_fails_closed_on_ambiguous_folder_and_allows_enabled_category_skill() {
        let name = "skill_view_fails_closed_on_ambiguous_folder_and_allows_enabled_category_skill";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let (home, root) = (tmp.path(), tmp.path().join("skills"));
        for rel in ["cat/test", "other/test", "cat/only"] {
            let d = root.join(rel);
            fs::create_dir_all(d.join("references")).unwrap();
            fs::write(d.join("SKILL.md"), "# s\n").unwrap();
            fs::write(d.join("references/n.md"), "ok").unwrap();
        }
        let only_meta = SkillMeta {
            name: "only".into(),
            category: Some("cat".into()),
            description: None,
        };
        let provider = MockSkillProvider::static_with("only", vec![only_meta]);
        let rt = tokio::runtime::Runtime::new().unwrap();
        crate::test_env::with_env(&skill_test_env(home), || {
            let view = SkillViewHandler::with_skill_roots(provider, vec![root]);
            fs::write(
                home.join("config.yaml"),
                "skills:\n  disabled: [cat/test]\n",
            )
            .unwrap();
            assert_view_hidden(&rt, &view, "test");
            let miss = view_file_json(&rt, &view, "test", "references/n.md");
            assert_eq!(miss["success"], json!(false));
            fs::write(home.join("config.yaml"), "skills:\n  enabled: [cat/only]\n").unwrap();
            let body = rt.block_on(view.execute(json!({"name": "only"}))).unwrap();
            assert_eq!(body, "ok");
            assert_eq!(
                view_file_json(&rt, &view, "only", "references/n.md")["content"],
                "ok"
            );
        });
    }

    #[test]
    fn skill_view_blocks_and_hides_nested_disabled_skill_files() {
        let name = "skill_view_blocks_and_hides_nested_disabled_skill_files";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let (home, root) = (tmp.path(), tmp.path().join("skills"));
        fs::create_dir_all(root.join("cat/sub/references")).unwrap();
        fs::create_dir_all(root.join("cat/references")).unwrap();
        fs::write(root.join("cat/SKILL.md"), "# cat\n").unwrap();
        fs::write(root.join("cat/extra.md"), "public").unwrap();
        fs::write(root.join("cat/references/pub.md"), "ok").unwrap();
        fs::write(root.join("cat/sub/SKILL.md"), "# sub\n").unwrap();
        fs::write(root.join("cat/sub/note.md"), "secret").unwrap();
        fs::write(root.join("cat/sub/references/secret.md"), "secret").unwrap();
        fs::write(
            home.join("config.yaml"),
            "skills:\n  disabled: [cat/sub, references]\n",
        )
        .unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        crate::test_env::with_env(&skill_test_env(home), || {
            let view = SkillViewHandler::with_skill_roots(MockSkillProvider::arc(), vec![root]);
            for bad in ["sub/SKILL.md", "sub/references/secret.md"] {
                assert_eq!(
                    view_file_json(&rt, &view, "cat", bad)["success"],
                    json!(false),
                    "{bad}"
                );
            }
            assert_eq!(
                view_file_json(&rt, &view, "cat", "extra.md")["content"],
                "public"
            );
            let miss = view_file_json(&rt, &view, "cat", "missing.md");
            assert_eq!(
                miss["available_files"],
                json!({"references": ["references/pub.md"], "other": ["extra.md"]})
            );
        });
    }

    #[test]
    fn skill_dir_helpers_and_bucket_edge_cases() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("skills");
        let outside_dis = tmp.path().join("outside_dis");
        fs::create_dir_all(root.join("empty_cat")).unwrap();
        fs::create_dir_all(root.join("plain")).unwrap();
        fs::create_dir_all(&outside_dis).unwrap();
        fs::write(root.join("plain/SKILL.md"), "# plain\n").unwrap();
        fs::write(outside_dis.join("SKILL.md"), "# out\n").unwrap();
        let roots = vec![root.clone()];
        assert!(resolve_matching_skill_dirs("empty_cat", &roots).is_empty());
        assert_eq!(resolve_skill_dir("plain", &roots), Some(root.join("plain")));
        assert!(validate_within_skill_dir(&outside_dis, &root.join("plain")).is_err());
        assert_eq!(
            skill_file_bucket("references/a.md", Path::new("references/a.md")),
            Some("references")
        );
        assert_eq!(
            skill_file_bucket("references.md", Path::new("references.md")),
            Some("other")
        );
        assert_eq!(
            skill_file_bucket("references_x/a.md", Path::new("references_x/a.md")),
            Some("other")
        );
        let filters =
            crate::tools::skill_commands::SkillFilters::from_lists(&[], &["outside_dis".into()]);
        assert!(!path_enters_disallowed_nested_skill(
            &root.join("plain"),
            &outside_dis,
            &roots,
            &filters
        ));
    }

    #[test]
    fn skill_info_matches_meta_and_frontmatter_meta_edge_cases() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("skills");
        assert_eq!(frontmatter_meta(tmp.path()), (None, None));
        fs::create_dir_all(root.join("top")).unwrap();
        fs::create_dir_all(root.join("plain")).unwrap();
        fs::write(
            root.join("top/SKILL.md"),
            "---\nname: top\ncategory: custom\n---\n# t\n",
        )
        .unwrap();
        fs::write(root.join("plain/SKILL.md"), "---\nname: plain\n---\n# p\n").unwrap();
        let roots = vec![root];
        let discovered = crate::skill_utils::discover_skills(&roots);
        let top = discovered.iter().find(|s| s.name == "top").unwrap();
        let plain = discovered.iter().find(|s| s.name == "plain").unwrap();
        let mk = |name: &str, category: Option<&str>| SkillMeta {
            name: name.into(),
            category: category.map(Into::into),
            description: None,
        };
        assert!(skill_info_matches_meta(
            top,
            &mk("top", Some("custom")),
            &roots
        ));
        assert!(!skill_info_matches_meta(
            top,
            &mk("top", Some("other")),
            &roots
        ));
        assert!(skill_info_matches_meta(plain, &mk("plain", None), &roots));
        assert!(!skill_info_matches_meta(top, &mk("top", None), &roots));
    }

    #[test]
    fn skills_list_fails_closed_on_duplicate_name_and_category_across_roots() {
        let name = "skills_list_fails_closed_on_duplicate_name_and_category_across_roots";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let (home, root_a, root_b) = (tmp.path(), tmp.path().join("a"), tmp.path().join("b"));
        for (root, folder) in [(&root_a, "cat/alpha"), (&root_b, "cat/beta")] {
            let d = root.join(folder);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("SKILL.md"), "---\nname: dup\n---\n# dup\n").unwrap();
        }
        fs::write(
            home.join("config.yaml"),
            "skills:\n  disabled: [cat/alpha]\n",
        )
        .unwrap();
        let provider = MockSkillProvider::static_with(
            "dup",
            vec![SkillMeta {
                name: "dup".into(),
                category: Some("cat".into()),
                description: None,
            }],
        );
        let rt = tokio::runtime::Runtime::new().unwrap();
        crate::test_env::with_env(&skill_test_env(home), || {
            let list = SkillsListHandler::with_skill_roots(provider, vec![root_a, root_b]);
            let out: Value =
                serde_json::from_str(&rt.block_on(list.execute(json!({}))).unwrap()).unwrap();
            assert_eq!(out["count"], 0);
        });
    }

    #[cfg(unix)]
    fn create_symlinked_skill_cat(root: &Path) -> PathBuf {
        let cat = root.join("cat");
        fs::create_dir_all(cat.join("real_sub")).unwrap();
        for (p, body) in [
            ("SKILL.md", "# cat\n"),
            ("extra.md", "public"),
            ("real_sub/SKILL.md", "# sub\n"),
            ("real_sub/secret.md", "secret"),
        ] {
            fs::write(cat.join(p), body).unwrap();
        }
        for (src, dst) in [
            ("real_sub", "sub"),
            ("real_sub/secret.md", "secret_link.md"),
            ("extra.md", "ok_link.md"),
        ] {
            std::os::unix::fs::symlink(cat.join(src), cat.join(dst)).unwrap();
        }
        cat
    }

    #[cfg(unix)]
    #[test]
    fn skill_view_blocks_and_hides_symlinked_nested_disabled_skills() {
        let name = "skill_view_blocks_and_hides_symlinked_nested_disabled_skills";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let (home, root) = (tmp.path(), tmp.path().join("skills"));
        let cat = create_symlinked_skill_cat(&root);
        let roots = vec![root];
        let all =
            collect_available_skill_files(&cat, &hermes_skills::RevokedInstalls::read(&roots));
        assert!(all["other"]
            .as_array()
            .unwrap()
            .contains(&json!("secret_link.md")));
        let rt = tokio::runtime::Runtime::new().unwrap();
        crate::test_env::with_env(&skill_test_env(home), || {
            let view = SkillViewHandler::with_skill_roots(MockSkillProvider::arc(), roots);
            let cfg = home.join("config.yaml");
            fs::write(&cfg, "skills:\n  disabled: [cat/sub]\n").unwrap();
            for bad in ["sub/secret.md", "./sub/secret.md"] {
                let res = view_file_json(&rt, &view, "cat", bad);
                assert_eq!(res["success"], json!(false), "{bad}");
            }
            fs::write(&cfg, "skills:\n  disabled: [cat/real_sub]\n").unwrap();
            let miss = view_file_json(&rt, &view, "cat", "missing.md");
            let other = miss["available_files"]["other"].as_array().unwrap();
            assert!(other.contains(&json!("extra.md")) && other.contains(&json!("ok_link.md")));
            assert!(!other.contains(&json!("secret_link.md")));
        });
    }

    #[cfg(unix)]
    fn create_external_and_subdir_symlinks(tmp: &Path) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::symlink;
        let (root, outside) = (tmp.join("skills"), tmp.join("outside"));
        let (cat, ext) = (root.join("cat"), outside.join("real_cat"));
        for d in [cat.join("real_sub/references"), ext.join("sub")] {
            fs::create_dir_all(d).unwrap();
        }
        for (p, body) in [
            (cat.join("SKILL.md"), "# cat\n"),
            (cat.join("real_sub/SKILL.md"), "# sub\n"),
            (cat.join("real_sub/references/secret.md"), "secret"),
            (tmp.join("outside.md"), "escape"),
            (ext.join("SKILL.md"), "# ext\n"),
            (ext.join("extra.md"), "ok"),
            (ext.join("sub/SKILL.md"), "# sub\n"),
            (ext.join("sub/secret.md"), "secret"),
        ] {
            fs::write(p, body).unwrap();
        }
        symlink(cat.join("real_sub/references"), cat.join("ref_link")).unwrap();
        symlink(tmp.join("outside.md"), cat.join("evil_link.md")).unwrap();
        symlink(&ext, root.join("ext_cat")).unwrap();
        symlink(ext.join("sub/secret.md"), ext.join("link.md")).unwrap();
        (root, ext)
    }

    #[cfg(unix)]
    #[test]
    fn skill_view_blocks_and_hides_external_and_subdir_symlinks() {
        let name = "skill_view_blocks_and_hides_external_and_subdir_symlinks";
        if crate::test_env::run_isolated_test(module_path!(), name) {
            return;
        }
        let tmp = tempdir().unwrap();
        let home = tmp.path();
        let (root, _ext) = create_external_and_subdir_symlinks(home);
        let rt = tokio::runtime::Runtime::new().unwrap();
        crate::test_env::with_env(&skill_test_env(home), || {
            let view = SkillViewHandler::with_skill_roots(MockSkillProvider::arc(), vec![root]);
            let cfg = home.join("config.yaml");
            fs::write(&cfg, "skills:\n  disabled: [cat/real_sub]\n").unwrap();
            let res = view_file_json(&rt, &view, "cat", "ref_link/secret.md");
            assert_eq!(res["success"], json!(false));
            let avail = view_file_json(&rt, &view, "cat", "missing.md")["available_files"].clone();
            assert!(!avail.to_string().contains("ref_link/secret.md"), "{avail}");
            assert!(!avail.to_string().contains("evil_link.md"), "{avail}");
            fs::write(&cfg, "skills:\n  disabled: [ext_cat/sub]\n").unwrap();
            let blocked = view_file_json(&rt, &view, "ext_cat", "link.md");
            assert_eq!(blocked["success"], json!(false));
            assert_eq!(
                view_file_json(&rt, &view, "ext_cat", "extra.md")["content"],
                "ok"
            );
            let ext_miss = view_file_json(&rt, &view, "ext_cat", "missing.md");
            let other = ext_miss["available_files"]["other"].as_array().unwrap();
            assert!(other.contains(&json!("extra.md")) && !other.contains(&json!("link.md")));
        });
    }
}

#[cfg(all(test, any(coverage, feature = "coverage-gen")))]
#[path = "skills_coverage_gen.rs"]
mod coverage_gen;
