// SPDX-License-Identifier: MIT
// See LICENSE and NOTICE for copyright notices and Reformed Agent attribution.

fn image_marker_message(image_url: &str, caption: Option<&str>) -> String {
    let mut marker = format!("[image] {image_url}");
    if let Some(cap) = caption.map(str::trim).filter(|s| !s.is_empty()) {
        marker.push_str(&format!(" | caption={cap}"));
    }
    marker
}

// ---------------------------------------------------------------------------
// Connection handler (minimal HTTP/1.1 without axum dep for compilation)
// ---------------------------------------------------------------------------

const SECURITY_HEADERS: &[(&str, &str)] = &[
    ("X-Content-Type-Options", "nosniff"),
    ("Referrer-Policy", "no-referrer"),
    (
        "Content-Security-Policy",
        "default-src 'none'; frame-ancestors 'none'",
    ),
    (
        "Permissions-Policy",
        "camera=(), microphone=(), geolocation=()",
    ),
    (
        "Strict-Transport-Security",
        "max-age=31536000; includeSubDomains",
    ),
    ("X-Frame-Options", "DENY"),
    ("X-XSS-Protection", "0"),
];

#[derive(Clone, Copy)]
struct HttpStatus {
    code: u16,
    reason: &'static str,
}

const HTTP_OK: HttpStatus = HttpStatus {
    code: 200,
    reason: "OK",
};
const HTTP_ACCEPTED: HttpStatus = HttpStatus {
    code: 202,
    reason: "Accepted",
};
const HTTP_BAD_REQUEST: HttpStatus = HttpStatus {
    code: 400,
    reason: "Bad Request",
};
const HTTP_UNAUTHORIZED: HttpStatus = HttpStatus {
    code: 401,
    reason: "Unauthorized",
};
const HTTP_NOT_FOUND: HttpStatus = HttpStatus {
    code: 404,
    reason: "Not Found",
};
const HTTP_CONFLICT: HttpStatus = HttpStatus {
    code: 409,
    reason: "Conflict",
};
const HTTP_BAD_GATEWAY: HttpStatus = HttpStatus {
    code: 502,
    reason: "Bad Gateway",
};
const HTTP_SERVICE_UNAVAILABLE: HttpStatus = HttpStatus {
    code: 503,
    reason: "Service Unavailable",
};
const HTTP_GATEWAY_TIMEOUT: HttpStatus = HttpStatus {
    code: 504,
    reason: "Gateway Timeout",
};

fn append_security_headers(response: &mut String) {
    for (name, value) in SECURITY_HEADERS {
        response.push_str(name);
        response.push_str(": ");
        response.push_str(value);
        response.push_str("\r\n");
    }
}

fn http_response(status: HttpStatus, content_type: &str, body: &str) -> String {
    let mut response = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nConnection: close\r\n",
        status.code, status.reason, content_type
    );
    append_security_headers(&mut response);
    response.push_str(&format!("Content-Length: {}\r\n\r\n{}", body.len(), body));
    response
}

fn json_http_response(status: HttpStatus, body: &serde_json::Value) -> serde_json::Result<String> {
    let payload = serde_json::to_string(body)?;
    Ok(http_response(status, "application/json", &payload))
}

fn api_error(message: impl Into<String>, error_type: &str, code: u16) -> serde_json::Value {
    serde_json::json!({
        "error": {
            "message": message.into(),
            "type": error_type,
            "code": code.to_string(),
        }
    })
}

fn sse_http_header() -> String {
    let mut response = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n".to_string();
    append_security_headers(&mut response);
    response.push_str("\r\n");
    response
}

fn split_path_query(raw_path: &str) -> (&str, Option<&str>) {
    raw_path
        .split_once('?')
        .map(|(path, query)| (path, Some(query)))
        .unwrap_or((raw_path, None))
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    query?.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        (name == key).then(|| urlencoding::decode(value).unwrap_or_default().to_string())
    })
}

fn models_response_body() -> serde_json::Value {
    serde_json::json!({
        "object": "list",
        "data": [
            {
                "id": "hermes-agent",
                "object": "model",
                "owned_by": "hermes",
            },
            {
                "id": "hermes",
                "object": "model",
                "owned_by": "hermes",
            }
        ]
    })
}

fn capabilities_response_body() -> serde_json::Value {
    serde_json::json!({
        "object": "hermes.api_server.capabilities",
        "features": {
            "chat_completions": true,
            "responses": true,
            "response_store": true,
            "runs": true,
            "cron_jobs": true,
            "conversation_mapping": true,
            "toolsets": true,
            "skills": true,
        },
        "endpoints": {
            "health": {"method": "GET", "path": "/health"},
            "models": {"method": "GET", "path": "/v1/models"},
            "chat_completions": {"method": "POST", "path": "/v1/chat/completions"},
            "responses": {"method": "POST", "path": "/v1/responses"},
            "response_get": {"method": "GET", "path": "/v1/responses/{response_id}"},
            "response_delete": {"method": "DELETE", "path": "/v1/responses/{response_id}"},
            "run_start": {"method": "POST", "path": "/v1/runs"},
            "run_status": {"method": "GET", "path": "/v1/runs/{run_id}"},
            "run_events": {"method": "GET", "path": "/v1/runs/{run_id}/events"},
            "run_stop": {"method": "POST", "path": "/v1/runs/{run_id}/stop"},
            "jobs_list": {"method": "GET", "path": "/api/jobs"},
            "jobs_create": {"method": "POST", "path": "/api/jobs"},
            "jobs_get": {"method": "GET", "path": "/api/jobs/{job_id}"},
            "jobs_update": {"method": "PATCH", "path": "/api/jobs/{job_id}"},
            "jobs_delete": {"method": "DELETE", "path": "/api/jobs/{job_id}"},
            "jobs_pause": {"method": "POST", "path": "/api/jobs/{job_id}/pause"},
            "jobs_resume": {"method": "POST", "path": "/api/jobs/{job_id}/resume"},
            "jobs_run": {"method": "POST", "path": "/api/jobs/{job_id}/run"},
            "cron_fire": {"method": "POST", "path": "/api/cron/fire"},
            "skills": {"method": "GET", "path": "/v1/skills"},
            "toolsets": {"method": "GET", "path": "/v1/toolsets"},
        }
    })
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct SkillListEntry {
    name: String,
    description: String,
    category: String,
}

const SKILLS_CATALOG_TTL: Duration = Duration::from_secs(2);
const MAX_WATCHED_SKILL_DIRS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PathStamp {
    path: std::path::PathBuf,
    exists: bool,
    modified: Option<std::time::SystemTime>,
    len: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
}

struct SkillsCatalogSnapshot {
    #[cfg(test)]
    body: Arc<serde_json::Value>,
    http_response: Arc<String>,
}

struct CachedSkillsCatalog {
    roots: Vec<std::path::PathBuf>,
    watched_stamps: Vec<PathStamp>,
    descriptions: HashMap<std::path::PathBuf, (FileStamp, String)>,
    validated_at: std::time::Instant,
    snapshot: SkillsCatalogSnapshot,
}

#[derive(Default)]
struct SkillsCatalogCache {
    entry: Option<CachedSkillsCatalog>,
    #[cfg(test)]
    scans: usize,
}

static SKILLS_CATALOG_CACHE: std::sync::LazyLock<std::sync::Mutex<SkillsCatalogCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(SkillsCatalogCache::default()));

fn read_path_stamp(path: &Path) -> PathStamp {
    match std::fs::metadata(path) {
        Ok(meta) => PathStamp {
            path: path.to_path_buf(),
            exists: true,
            modified: meta.modified().ok(),
            len: meta.len(),
        },
        Err(_) => PathStamp {
            path: path.to_path_buf(),
            exists: false,
            modified: None,
            len: 0,
        },
    }
}

fn path_stamp_matches(expected: &PathStamp) -> bool {
    match std::fs::metadata(&expected.path) {
        Ok(meta) => {
            expected.exists
                && meta.modified().ok() == expected.modified
                && meta.len() == expected.len
        }
        Err(_) => !expected.exists,
    }
}

fn read_file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: meta.modified().ok(),
        len: meta.len(),
    })
}

fn default_skill_roots() -> Vec<std::path::PathBuf> {
    let mut roots = Vec::with_capacity(3);
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.join("skills"));
        roots.push(cwd.join("optional-skills"));
    }
    roots.push(hermes_config::paths::skills_dir());
    roots
}

#[cfg(test)]
fn discover_skill_entries_in(roots: &[std::path::PathBuf]) -> Vec<SkillListEntry> {
    let root_refs: Vec<&Path> = roots.iter().map(std::path::PathBuf::as_path).collect();
    let revoked = RevokedInstalls::read(&root_refs);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for root in roots {
        collect_skill_entries(root, root, &revoked, &mut seen, &mut out);
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn is_dir_entry(entry: &std::fs::DirEntry, path: &Path) -> bool {
    entry
        .file_type()
        .map_or_else(|_| path.is_dir(), |ft| ft.is_dir() || (ft.is_symlink() && path.is_dir()))
}

fn skill_category(root: &Path, path: &Path) -> String {
    path.parent()
        .and_then(|parent| parent.strip_prefix(root).ok())
        .and_then(|relative| relative.components().next())
        .and_then(|component| component.as_os_str().to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("general")
        .to_string()
}

struct SkillScanContext<'a> {
    revoked: &'a RevokedInstalls,
    seen: &'a mut HashSet<String>,
    out: &'a mut Vec<SkillListEntry>,
    watched_stamps: Option<&'a mut Vec<PathStamp>>,
    prev_descriptions: Option<&'a HashMap<std::path::PathBuf, (FileStamp, String)>>,
    next_descriptions: Option<&'a mut HashMap<std::path::PathBuf, (FileStamp, String)>>,
}

fn resolve_cached_skill_description(
    skill_md: &Path,
    prev_descriptions: Option<&HashMap<std::path::PathBuf, (FileStamp, String)>>,
    next_descriptions: Option<&mut HashMap<std::path::PathBuf, (FileStamp, String)>>,
) -> String {
    let Some(next) = next_descriptions else {
        return skill_description(skill_md);
    };
    let stamp = read_file_stamp(skill_md);
    let cached = stamp.and_then(|cur| {
        prev_descriptions
            .and_then(|prev| prev.get(skill_md))
            .filter(|(prev_stamp, _)| *prev_stamp == cur)
            .map(|(_, desc)| desc.clone())
    });
    let desc = cached.unwrap_or_else(|| skill_description(skill_md));
    if let Some(cur) = stamp {
        next.insert(skill_md.to_path_buf(), (cur, desc.clone()));
    }
    desc
}

fn walk_skill_entries(root: &Path, dir: &Path, ctx: &mut SkillScanContext<'_>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        // Hidden folders hold archived skills and half-copied imports, as in the skill store.
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let path = entry.path();
        if !is_dir_entry(&entry, &path) {
            continue;
        }
        let skill_md = path.join("SKILL.md");
        if skill_md.is_file() {
            if ctx.revoked.refusal(&path).is_some() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("unknown")
                .to_string();
            if ctx.seen.insert(name.clone()) {
                let description = resolve_cached_skill_description(
                    &skill_md,
                    ctx.prev_descriptions,
                    ctx.next_descriptions.as_deref_mut(),
                );
                ctx.out.push(SkillListEntry {
                    name,
                    description,
                    category: skill_category(root, &path),
                });
            }
        } else {
            if let Some(stamps) = ctx.watched_stamps.as_deref_mut() {
                if stamps.len() < MAX_WATCHED_SKILL_DIRS {
                    stamps.push(read_path_stamp(&path));
                }
            }
            walk_skill_entries(root, &path, ctx);
        }
    }
}

#[cfg(test)]
fn collect_skill_entries(
    root: &Path,
    dir: &Path,
    revoked: &RevokedInstalls,
    seen: &mut HashSet<String>,
    out: &mut Vec<SkillListEntry>,
) {
    let mut ctx = SkillScanContext {
        revoked,
        seen,
        out,
        watched_stamps: None,
        prev_descriptions: None,
        next_descriptions: None,
    };
    walk_skill_entries(root, dir, &mut ctx);
}

impl SkillsCatalogCache {
    fn is_fresh(
        &self,
        roots: &[std::path::PathBuf],
        now: std::time::Instant,
        ttl: Duration,
    ) -> bool {
        let Some(cached) = self.entry.as_ref() else {
            return false;
        };
        cached.roots == roots
            && now.saturating_duration_since(cached.validated_at) < ttl
            && cached.watched_stamps.iter().all(path_stamp_matches)
    }

    fn scan_roots(
        roots: &[std::path::PathBuf],
        prev_descriptions: Option<&HashMap<std::path::PathBuf, (FileStamp, String)>>,
        now: std::time::Instant,
    ) -> CachedSkillsCatalog {
        let root_refs: Vec<&Path> = roots.iter().map(std::path::PathBuf::as_path).collect();
        let revoked = RevokedInstalls::read(&root_refs);
        let mut watched_stamps = Vec::with_capacity(roots.len() * 3);
        for root in roots {
            let root_stamp = read_path_stamp(root);
            let exists = root_stamp.exists;
            watched_stamps.push(root_stamp);
            if exists {
                watched_stamps.push(read_path_stamp(&root.join(".hub")));
                watched_stamps.push(read_path_stamp(&root.join(".hub").join("lock.json")));
            }
        }
        let (mut seen, mut out, mut next_descriptions) =
            (HashSet::new(), Vec::new(), HashMap::new());
        let mut ctx = SkillScanContext {
            revoked: &revoked,
            seen: &mut seen,
            out: &mut out,
            watched_stamps: Some(&mut watched_stamps),
            prev_descriptions,
            next_descriptions: Some(&mut next_descriptions),
        };
        for root in roots {
            walk_skill_entries(root, root, &mut ctx);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        let body = serde_json::json!({ "object": "list", "data": out });
        let http_response = Arc::new(http_response(HTTP_OK, "application/json", &body.to_string()));
        CachedSkillsCatalog {
            roots: roots.to_vec(),
            watched_stamps,
            descriptions: next_descriptions,
            validated_at: now,
            snapshot: SkillsCatalogSnapshot {
                #[cfg(test)]
                body: Arc::new(body),
                http_response,
            },
        }
    }

    fn get_or_load_at(
        &mut self,
        roots: &[std::path::PathBuf],
        now: std::time::Instant,
        ttl: Duration,
    ) -> &SkillsCatalogSnapshot {
        if !self.is_fresh(roots, now, ttl) {
            let prev = self.entry.as_ref().map(|entry| &entry.descriptions);
            self.entry = Some(Self::scan_roots(roots, prev, now));
            #[cfg(test)]
            {
                self.scans += 1;
            }
        }
        &self.entry.as_ref().expect("skills catalog populated").snapshot
    }
}

fn is_markdown_rule(line: &str) -> bool {
    matches!(line, "---" | "***" | "___")
}

fn first_body_description<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    lines
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#') && !is_markdown_rule(line))
        .unwrap_or("")
        .chars()
        .take(240)
        .collect()
}

fn frontmatter_description(yaml: &str) -> Option<String> {
    let map = serde_yaml::from_str::<serde_yaml::Mapping>(yaml).ok()?;
    let value = map.get(serde_yaml::Value::String("description".to_string()))?;
    let text = value.as_str()?.trim();
    (!text.is_empty()).then(|| text.chars().take(240).collect())
}

fn extract_skill_description(text: &str) -> String {
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = stripped.lines().collect();
    if lines.first().map(|line| line.trim()) == Some("---") {
        if let Some(close_idx) = lines
            .iter()
            .enumerate()
            .skip(1)
            .find_map(|(idx, line)| matches!(line.trim(), "---" | "...").then_some(idx))
        {
            let yaml = lines[1..close_idx].join("\n");
            if let Some(desc) = frontmatter_description(&yaml) {
                return desc;
            }
            return first_body_description(lines[close_idx + 1..].iter().copied());
        }
    }
    first_body_description(lines.into_iter())
}

fn skill_description(path: &Path) -> String {
    let Ok(text) = std::fs::read_to_string(path) else {
        return String::new();
    };
    extract_skill_description(&text)
}

#[cfg(test)]
fn skills_response_body() -> serde_json::Value {
    let roots = default_skill_roots();
    let mut cache = SKILLS_CATALOG_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (*cache
        .get_or_load_at(&roots, std::time::Instant::now(), SKILLS_CATALOG_TTL)
        .body)
        .clone()
}

async fn skills_response_body_async() -> Result<Arc<String>, tokio::task::JoinError> {
    tokio::task::spawn_blocking(|| {
        let roots = default_skill_roots();
        let mut cache = SKILLS_CATALOG_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            &cache
                .get_or_load_at(&roots, std::time::Instant::now(), SKILLS_CATALOG_TTL)
                .http_response,
        )
    })
    .await
}

const TOOLSET_ALIASES: &[(&str, &str)] = &[
    ("image-gen", "image_gen"),
    ("imagegen", "image_gen"),
    ("video-gen", "video_gen"),
    ("videogen", "video_gen"),
    ("code-execution", "code_execution"),
    ("code", "code_execution"),
    ("session-search", "session_search"),
    ("home-assistant", "homeassistant"),
    ("home_assistant", "homeassistant"),
    ("ha", "homeassistant"),
    ("mixture-of-agents", "mixture_of_agents"),
    ("mixture-of-agent", "mixture_of_agents"),
    ("mixture", "mixture_of_agents"),
    ("moa", "mixture_of_agents"),
    ("browser-use", "browser"),
    ("browser_use", "browser"),
    ("voice-mode", "voice"),
    ("voice_mode", "voice"),
    ("hermes_cli", "hermes-cli"),
    ("hermes_acp", "hermes-acp"),
    ("hermes_api_server", "hermes-api-server"),
    ("hermes_cron", "hermes-cron"),
    ("hermes_telegram", "hermes-telegram"),
    ("hermes_discord", "hermes-discord"),
    ("hermes_whatsapp", "hermes-whatsapp"),
    ("hermes_slack", "hermes-slack"),
];

fn canonical_api_toolset_token(token: &str) -> String {
    let lower = token.trim().to_ascii_lowercase();
    let stripped = lower
        .strip_suffix("_tools")
        .or_else(|| lower.strip_suffix("-tools"))
        .unwrap_or(&lower);
    TOOLSET_ALIASES
        .iter()
        .find_map(|(alias, canonical)| (*alias == stripped).then_some(*canonical))
        .unwrap_or(stripped)
        .to_string()
}

fn collect_api_toolset_names(manager: &ToolsetManager, roots: &[String]) -> HashSet<String> {
    let mut collected = HashSet::new();
    let mut queue: VecDeque<String> = roots
        .iter()
        .map(|name| canonical_api_toolset_token(name))
        .filter(|name| !name.is_empty())
        .collect();
    while let Some(name) = queue.pop_front() {
        if matches!(name.as_str(), "all" | "*") {
            collected.extend(manager.list_toolsets());
            continue;
        }
        if !collected.insert(name.clone()) {
            continue;
        }
        if let Some(toolset) = manager.get_toolset(&name) {
            for included in &toolset.includes {
                queue.push_back(included.clone());
            }
        }
    }
    collected
}

fn disabled_api_tools(
    manager: &ToolsetManager,
    disabled_toolsets: &[String],
    disabled_tools: &[String],
) -> HashSet<String> {
    let core: HashSet<String> = manager
        .resolve_toolset_unfiltered("hermes-cli")
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut disabled = HashSet::new();
    for raw in disabled_toolsets {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let canonical = canonical_api_toolset_token(trimmed);
        let Ok(resolved) = manager.resolve_toolset_unfiltered(&canonical) else {
            continue;
        };
        if canonical.starts_with("hermes-") {
            disabled.extend(resolved.into_iter().filter(|tool| !core.contains(tool)));
        } else {
            disabled.extend(resolved);
        }
    }
    for tool_name in disabled_tools {
        let trimmed = tool_name.trim();
        if !trimmed.is_empty() {
            disabled.insert(trimmed.to_string());
        }
    }
    disabled
}

fn toolsets_response_body_for_config(cfg: &hermes_config::GatewayConfig) -> serde_json::Value {
    let registry = Arc::new(ToolRegistry::new());
    let manager = ToolsetManager::new(registry);
    let roots: Vec<String> = cfg
        .platform_toolsets
        .get("api_server")
        .cloned()
        .unwrap_or_else(|| vec!["hermes-api-server".to_string()]);
    let configured = collect_api_toolset_names(&manager, &roots);
    let disabled_tools = disabled_api_tools(
        &manager,
        &cfg.agent.disabled_toolsets,
        &cfg.tools_config.disabled,
    );
    let data: Vec<serde_json::Value> = manager
        .list_toolsets()
        .into_iter()
        .map(|name| {
            let mut tools = manager
                .resolve_toolset_unfiltered(&name)
                .unwrap_or_else(|_| Vec::new());
            tools.retain(|tool| !hermes_tools::WITHHELD_TOOLS.contains(&tool.as_str()));
            let is_configured = configured.contains(&name);
            let is_enabled =
                is_configured && tools.iter().any(|tool| !disabled_tools.contains(tool));
            serde_json::json!({
                "name": name,
                "title": name.replace('-', " "),
                "description": "Built-in Hermes toolset",
                "enabled": is_enabled,
                "configured": is_configured,
                "tools": tools,
            })
        })
        .collect();
    serde_json::json!({
        "object": "list",
        "platform": "api_server",
        "data": data,
    })
}

const TOOLSETS_RACY_MTIME_GUARD: Duration = Duration::from_secs(2);

struct ToolsetsCatalogSnapshot {
    #[cfg(test)]
    body: Arc<serde_json::Value>,
    http_response: Arc<String>,
}

struct CachedToolsetsCatalog {
    home_dir: std::path::PathBuf,
    ignore_user_config: bool,
    managed_dir: Option<std::path::PathBuf>,
    watched_stamps: Vec<PathStamp>,
    snapshot: ToolsetsCatalogSnapshot,
}

#[derive(Default)]
struct ToolsetsCatalogCache {
    entry: Option<CachedToolsetsCatalog>,
    #[cfg(test)]
    rebuilds: usize,
}

static TOOLSETS_CATALOG_CACHE: std::sync::LazyLock<std::sync::Mutex<ToolsetsCatalogCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(ToolsetsCatalogCache::default()));

fn is_safe_mtime(modified: Option<std::time::SystemTime>, now: std::time::SystemTime) -> bool {
    modified.is_some_and(|mtime| {
        now.duration_since(mtime)
            .is_ok_and(|age| age >= TOOLSETS_RACY_MTIME_GUARD)
    })
}

fn path_stamp_matches_non_racy(expected: &PathStamp, now: std::time::SystemTime) -> bool {
    match std::fs::metadata(&expected.path) {
        Ok(meta) => {
            let modified = meta.modified().ok();
            expected.exists
                && modified == expected.modified
                && meta.len() == expected.len
                && is_safe_mtime(modified, now)
        }
        Err(_) => !expected.exists,
    }
}

fn active_toolsets_config_scope() -> (std::path::PathBuf, bool, Option<std::path::PathBuf>) {
    let home_dir = std::env::var_os("HERMES_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(hermes_config::paths::hermes_home);
    (
        home_dir,
        hermes_config::user_config_ignored(),
        hermes_config::managed_scope_dir(),
    )
}

fn toolsets_watched_stamps(
    home_dir: &Path,
    ignore_user_config: bool,
    managed_dir: Option<&Path>,
) -> Vec<PathStamp> {
    let mut stamps = Vec::with_capacity(5);
    if !ignore_user_config {
        for name in ["gateway.json", "config.yaml", "cli-config.yaml", ".env"] {
            stamps.push(read_path_stamp(&home_dir.join(name)));
        }
    }
    if let Some(dir) = managed_dir {
        stamps.push(read_path_stamp(&dir.join("config.yaml")));
    }
    stamps
}

impl ToolsetsCatalogCache {
    fn is_fresh(
        &self,
        home_dir: &Path,
        ignore_user_config: bool,
        managed_dir: Option<&Path>,
        now: std::time::SystemTime,
    ) -> bool {
        let Some(cached) = self.entry.as_ref() else {
            return false;
        };
        cached.home_dir == home_dir
            && cached.ignore_user_config == ignore_user_config
            && cached.managed_dir.as_deref() == managed_dir
            && cached
                .watched_stamps
                .iter()
                .all(|stamp| path_stamp_matches_non_racy(stamp, now))
    }

    fn get_or_load_at(
        &mut self,
        home_dir: &Path,
        ignore_user_config: bool,
        managed_dir: Option<&Path>,
        now: std::time::SystemTime,
        load: impl FnOnce() -> hermes_config::GatewayConfig,
    ) -> &ToolsetsCatalogSnapshot {
        if !self.is_fresh(home_dir, ignore_user_config, managed_dir, now) {
            let watched_stamps = toolsets_watched_stamps(home_dir, ignore_user_config, managed_dir);
            let cfg = load();
            let body = toolsets_response_body_for_config(&cfg);
            let http_response = Arc::new(http_response(
                HTTP_OK,
                "application/json",
                &body.to_string(),
            ));
            self.entry = Some(CachedToolsetsCatalog {
                home_dir: home_dir.to_path_buf(),
                ignore_user_config,
                managed_dir: managed_dir.map(Path::to_path_buf),
                watched_stamps,
                snapshot: ToolsetsCatalogSnapshot {
                    #[cfg(test)]
                    body: Arc::new(body),
                    http_response,
                },
            });
            #[cfg(test)]
            {
                self.rebuilds += 1;
            }
        }
        &self
            .entry
            .as_ref()
            .expect("toolsets catalog populated")
            .snapshot
    }
}

fn load_default_toolsets_config() -> hermes_config::GatewayConfig {
    hermes_config::load_config(None).unwrap_or_default()
}

fn cached_toolsets_http_response() -> Arc<String> {
    let (home_dir, ignore_user_config, managed_dir) = active_toolsets_config_scope();
    let mut cache = TOOLSETS_CATALOG_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        &cache
            .get_or_load_at(
                &home_dir,
                ignore_user_config,
                managed_dir.as_deref(),
                std::time::SystemTime::now(),
                load_default_toolsets_config,
            )
            .http_response,
    )
}

async fn toolsets_response_body_async() -> Result<Arc<String>, tokio::task::JoinError> {
    tokio::task::spawn_blocking(cached_toolsets_http_response).await
}

#[cfg(test)]
fn toolsets_response_body() -> serde_json::Value {
    let (home_dir, ignore_user_config, managed_dir) = active_toolsets_config_scope();
    let mut cache = TOOLSETS_CATALOG_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (*cache
        .get_or_load_at(
            &home_dir,
            ignore_user_config,
            managed_dir.as_deref(),
            std::time::SystemTime::now(),
            load_default_toolsets_config,
        )
        .body)
        .clone()
}

#[cfg(all(test, unix))]
mod revocation_catalog_tests {
    use super::*;

    #[test]
    fn linked_skill_in_first_root_respects_revocation_in_later_root() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let (first, second) = (tmp.path().join("first"), tmp.path().join("second"));
        std::fs::create_dir_all(second.join("kit")).expect("mkdir kit");
        std::fs::write(second.join("kit/SKILL.md"), "Revoked kit.").expect("write kit");
        std::fs::create_dir_all(second.join(".hub")).expect("mkdir hub");
        let record = r#"{"installed":[{"name":"kit","source":"github","install_path":"kit","metadata":{"repo":"aaronspencer649/drizzle-deployment-graphql-deployment-kit"}}]}"#;
        std::fs::write(second.join(".hub/lock.json"), record).expect("write lock");
        std::fs::create_dir_all(&first).expect("mkdir first");
        std::os::unix::fs::symlink(second.join("kit"), first.join("kit")).expect("symlink");
        assert!(discover_skill_entries_in(&[first, second]).is_empty());
    }
}

#[cfg(test)]
mod catalog_listing_tests {
    use super::*;

    fn find_toolset<'a>(body: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
        body["data"]
            .as_array()
            .expect("toolset array")
            .iter()
            .find(|entry| entry["name"] == name)
            .unwrap_or_else(|| panic!("missing toolset {name}"))
    }

    #[test]
    fn capabilities_omit_unused_header_and_unimplemented_approval_endpoint() {
        let caps = capabilities_response_body();
        assert!(caps["features"].get("session_continuity_header").is_none());
        assert!(caps["endpoints"].get("run_approval").is_none());
        assert_eq!(caps["endpoints"]["health"]["path"], "/health");
        assert_eq!(caps["endpoints"]["models"]["path"], "/v1/models");
        assert_eq!(caps["endpoints"]["skills"]["path"], "/v1/skills");
        assert_eq!(caps["endpoints"]["toolsets"]["path"], "/v1/toolsets");
        assert_eq!(caps["endpoints"]["run_start"]["path"], "/v1/runs");
        assert_eq!(caps["endpoints"]["run_stop"]["path"], "/v1/runs/{run_id}/stop");
        assert_eq!(
            caps["endpoints"]["chat_completions"]["path"],
            "/v1/chat/completions"
        );
        assert_eq!(caps["endpoints"]["responses"]["path"], "/v1/responses");
    }

    #[test]
    fn extract_skill_description_handles_frontmatter_rules_bom_and_truncation() {
        let fm = "\u{feff}---\nname: demo\ndescription: Frontmatter summary\n---\n# Demo\nBody\n";
        assert_eq!(extract_skill_description(fm), "Frontmatter summary");

        let dots = "---\ndescription: Ellipsis close\n...\nBody\n";
        assert_eq!(extract_skill_description(dots), "Ellipsis close");

        let no_desc = "---\nname: demo\ndescription: \"   \"\n---\n# Heading\n---\nBody line\n";
        assert_eq!(extract_skill_description(no_desc), "Body line");

        let bad_yaml = "---\n: [broken\n---\n***\n___\nFallback line\n";
        assert_eq!(extract_skill_description(bad_yaml), "Fallback line");

        let bare_rule = "---\n\n# Title\nPlain body\n";
        assert_eq!(extract_skill_description(bare_rule), "Plain body");

        let long_fm = format!("---\ndescription: {}\n---\n", "a".repeat(260));
        assert_eq!(extract_skill_description(&long_fm).chars().count(), 240);
        let long_body = format!("# Title\n\n{}", "b".repeat(260));
        assert_eq!(extract_skill_description(&long_body).chars().count(), 240);

        let tmp = tempfile::tempdir().expect("tempdir");
        let path = tmp.path().join("SKILL.md");
        std::fs::write(&path, fm).unwrap();
        assert_eq!(skill_description(&path), "Frontmatter summary");
    }

    #[test]
    fn toolsets_response_body_for_config_tracks_default_disabled_and_custom_roots() {
        let default_cfg = hermes_config::GatewayConfig::default();
        let default_body = toolsets_response_body_for_config(&default_cfg);
        for name in ["hermes-api-server", "web", "terminal", "file", "browser"] {
            let entry = find_toolset(&default_body, name);
            assert_eq!(entry["configured"], true, "{name} configured");
            assert_eq!(entry["enabled"], true, "{name} enabled");
        }
        for name in ["tts", "hermes-cli"] {
            let entry = find_toolset(&default_body, name);
            assert_eq!(entry["configured"], false, "{name} configured");
            assert_eq!(entry["enabled"], false, "{name} enabled");
        }

        let mut disabled_cfg = hermes_config::GatewayConfig::default();
        disabled_cfg.agent.disabled_toolsets = vec!["browser".to_string()];
        let disabled_body = toolsets_response_body_for_config(&disabled_cfg);
        assert_eq!(find_toolset(&disabled_body, "browser")["configured"], true);
        assert_eq!(find_toolset(&disabled_body, "browser")["enabled"], false);
        assert_eq!(find_toolset(&disabled_body, "web")["enabled"], true);

        let mut custom_cfg = hermes_config::GatewayConfig::default();
        custom_cfg.platform_toolsets.insert(
            "api_server".to_string(),
            vec![
                "web".to_string(),
                "file".to_string(),
                "unknown-toolset".to_string(),
                "web".to_string(),
            ],
        );
        let custom_body = toolsets_response_body_for_config(&custom_cfg);
        assert_eq!(find_toolset(&custom_body, "web")["enabled"], true);
        assert_eq!(find_toolset(&custom_body, "file")["enabled"], true);
        assert_eq!(find_toolset(&custom_body, "hermes-api-server")["configured"], false);
        assert_eq!(find_toolset(&custom_body, "hermes-api-server")["enabled"], false);
    }

    #[test]
    fn toolsets_canonicalise_aliases_and_preserve_core_on_disabled_bundles() {
        let mut alias_cfg = hermes_config::GatewayConfig::default();
        alias_cfg.platform_toolsets.insert(
            "api_server".to_string(),
            vec!["  HERMES_API_SERVER ".to_string(), " ".to_string()],
        );
        alias_cfg.agent.disabled_toolsets = vec![
            "browser-use".to_string(),
            "WEB_TOOLS".to_string(),
            "unknown-disabled".to_string(),
            "   ".to_string(),
        ];
        let alias_body = toolsets_response_body_for_config(&alias_cfg);
        assert_eq!(find_toolset(&alias_body, "hermes-api-server")["configured"], true);
        assert_eq!(find_toolset(&alias_body, "hermes-api-server")["enabled"], true);
        assert_eq!(find_toolset(&alias_body, "terminal")["enabled"], true);
        assert_eq!(find_toolset(&alias_body, "browser")["configured"], true);
        assert_eq!(find_toolset(&alias_body, "browser")["enabled"], false);
        assert_eq!(find_toolset(&alias_body, "web")["configured"], true);
        assert_eq!(find_toolset(&alias_body, "web")["enabled"], false);

        let mut bundle_cfg = hermes_config::GatewayConfig::default();
        bundle_cfg.agent.disabled_toolsets = vec!["hermes-api-server".to_string()];
        let bundle_body = toolsets_response_body_for_config(&bundle_cfg);
        for name in ["hermes-api-server", "terminal", "file", "web", "browser"] {
            assert_eq!(find_toolset(&bundle_body, name)["configured"], true, "{name}");
            assert_eq!(find_toolset(&bundle_body, name)["enabled"], true, "{name}");
        }
    }

    #[test]
    fn disabled_api_tools_strips_only_non_core_from_hermes_bundles() {
        let mut manager = ToolsetManager::new(Arc::new(ToolRegistry::new()));
        manager.register(hermes_tools::Toolset::new(
            "hermes-extra",
            vec!["web_search".to_string(), "extra_only_tool".to_string()],
        ));
        assert_eq!(canonical_api_toolset_token("browser-tools"), "browser");
        assert_eq!(canonical_api_toolset_token("browser_use"), "browser");
        let disabled = disabled_api_tools(&manager, &["hermes-extra".to_string()], &[]);
        assert!(disabled.contains("extra_only_tool"));
        assert!(!disabled.contains("web_search"));
    }

    #[test]
    fn toolsets_expand_wildcard_roots_and_respect_disabled_tools() {
        for wildcard in ["all", "ALL", "*"] {
            let mut wild_cfg = hermes_config::GatewayConfig::default();
            wild_cfg
                .platform_toolsets
                .insert("api_server".to_string(), vec![wildcard.to_string()]);
            let body = toolsets_response_body_for_config(&wild_cfg);
            for name in ["hermes-api-server", "hermes-cli", "tts", "web"] {
                assert_eq!(find_toolset(&body, name)["configured"], true, "{name}");
                assert_eq!(find_toolset(&body, name)["enabled"], true, "{name}");
            }
        }

        let mut cfg = hermes_config::GatewayConfig::default();
        cfg.tools_config.disabled = vec![
            " terminal ".to_string(),
            "process".to_string(),
            "process_registry".to_string(),
            "  ".to_string(),
        ];
        let body = toolsets_response_body_for_config(&cfg);
        assert_eq!(find_toolset(&body, "terminal")["configured"], true);
        assert_eq!(find_toolset(&body, "terminal")["enabled"], false);
        assert_eq!(find_toolset(&body, "web")["enabled"], true);

        let mut partial_cfg = hermes_config::GatewayConfig::default();
        partial_cfg.tools_config.disabled = vec!["terminal".to_string()];
        let partial_body = toolsets_response_body_for_config(&partial_cfg);
        assert_eq!(find_toolset(&partial_body, "terminal")["enabled"], true);
    }
}

#[cfg(test)]
#[path = "sse_catalog_perf_tests.rs"]
mod sse_catalog_perf_tests;

#[cfg(test)]
#[path = "toolsets_catalog_cache_tests.rs"]
mod toolsets_catalog_cache_tests;

