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

fn discover_skill_entries() -> Vec<SkillListEntry> {
    let mut roots = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd.join("skills"));
        roots.push(cwd.join("optional-skills"));
    }
    roots.push(hermes_config::paths::skills_dir());
    discover_skill_entries_in(&roots)
}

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

fn collect_skill_entries(
    root: &Path,
    dir: &Path,
    revoked: &RevokedInstalls,
    seen: &mut HashSet<String>,
    out: &mut Vec<SkillListEntry>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Hidden folders hold archived skills and half-copied imports, as in the skill store.
        if !path.is_dir() || entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let skill_md = path.join("SKILL.md");
        if skill_md.is_file() {
            if revoked.refusal(&path).is_some() {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("unknown")
                .to_string();
            if seen.insert(name.clone()) {
                let category = path
                    .parent()
                    .and_then(|parent| parent.strip_prefix(root).ok())
                    .and_then(|relative| relative.components().next())
                    .and_then(|component| component.as_os_str().to_str())
                    .filter(|value| !value.is_empty())
                    .unwrap_or("general")
                    .to_string();
                out.push(SkillListEntry {
                    name,
                    description: skill_description(&skill_md),
                    category,
                });
            }
        } else {
            collect_skill_entries(root, &path, revoked, seen, out);
        }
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

fn skills_response_body() -> serde_json::Value {
    serde_json::json!({
        "object": "list",
        "data": discover_skill_entries(),
    })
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

fn toolsets_response_body() -> serde_json::Value {
    let cfg = hermes_config::load_config(None).unwrap_or_default();
    toolsets_response_body_for_config(&cfg)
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

